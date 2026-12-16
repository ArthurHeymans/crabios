//! Direct Linux boot powered by the shared `crabefi-boot` crate
//! (`fs`, `bls`, `grub`, `linux_boot`).
//!
//! Implements [`crabefi_boot::linux_boot::LinuxMemoryBackend`] over `crabios`'s
//! E820 memory map so `crabios` and `CrabEFI` share identical GPT/FAT/ext4,
//! BLS, `grub.cfg`, and `bzImage` loading code.

use core::ops::RangeInclusive;

use crate::PhysRange;
use crabefi_boot::bls;
use crabefi_boot::fs::boot::{self as boot_fs, BootFilesystem, Kind as FsKind};
use crabefi_boot::fs::gpt;
use crabefi_boot::grub;
use crabefi_boot::linux_boot::{
    self, BootParams, E820MapError, LinuxBootError, LinuxMemoryBackend, Placement,
};
use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::storage::{self, StorageDevice, StorageId};
use heapless::{String, Vec};
use spin::Mutex;

use crate::bios::{display, e820};

/// Tracks physical ranges claimed during a direct Linux load so kernel, initrd,
/// boot_params, and cmdline never overlap each other.
struct BiosLinuxMemoryBackend<'a> {
    map: &'a e820::E820Map,
    claimed: Mutex<Vec<PhysRange, 16>>,
}

impl<'a> BiosLinuxMemoryBackend<'a> {
    fn new(map: &'a e820::E820Map) -> Self {
        Self {
            map,
            claimed: Mutex::new(Vec::new()),
        }
    }
}

// SAFETY: every claim or allocation lies inside an `E820_RAM` entry (crabios's
// own image and pool are E820-reserved, so never returned) and is recorded in
// the sole boot session's claim set until freed.
unsafe impl LinuxMemoryBackend for BiosLinuxMemoryBackend<'_> {
    fn populate_e820(&self, params: &mut BootParams) -> Result<usize, E820MapError> {
        // CrabEFI truncates at the Linux zeropage limit. Never publish a prefix.
        if self.map.len() > 128 {
            return Err(E820MapError::TooManyEntries);
        }
        params.set_memory_map(self.map);
        Ok(params.num_e820_entries())
    }

    fn claim_address(&self, address: u64, pages: u64) -> bool {
        let Some(bytes) = pages.checked_mul(PAGE_SIZE) else {
            return false;
        };
        let Some(span) = PhysRange::from_size(address, bytes) else {
            return false;
        };
        if !e820::ram(self.map).any(|ram| ram.contains(span)) {
            return false;
        }
        let mut claimed = self.claimed.lock();
        !claimed.iter().any(|r| r.overlaps(span)) && claimed.push(span).is_ok()
    }

    fn allocate_in_range(
        &self,
        pages: u64,
        range: RangeInclusive<u64>,
        alignment: u64,
        placement: Placement,
    ) -> Option<u64> {
        let bytes = pages.checked_mul(PAGE_SIZE)?;
        let align = alignment.max(PAGE_SIZE);
        let mut claimed = self.claimed.lock();

        if bytes == 0 || !align.is_power_of_two() {
            return None;
        }
        let mut ram = e820::ram(self.map);
        let find = |r: PhysRange| {
            let low = r.start().max(*range.start());
            let end = r.end().min(range.end().saturating_add(1));
            let high = end.checked_sub(bytes)?;
            let mut addr = match placement {
                Placement::Lowest => low.checked_next_multiple_of(align)?,
                Placement::Highest => high & !(align - 1),
            };
            while (low..=high).contains(&addr) {
                let span = PhysRange::from_size(addr, bytes)?;
                let Some(hit) = claimed.iter().find(|r| r.overlaps(span)) else {
                    return Some(span);
                };
                addr = match placement {
                    Placement::Lowest => hit.end().checked_next_multiple_of(align)?,
                    Placement::Highest => hit.start().checked_sub(bytes)? & !(align - 1),
                };
            }
            None
        };
        // The map is sorted, so the first fit in this direction is optimal.
        let span = match placement {
            Placement::Lowest => ram.find_map(find),
            Placement::Highest => ram.rev().find_map(find),
        }?;
        claimed.push(span).ok()?;
        Some(span.start())
    }

    unsafe fn free_pages(&self, address: u64, pages: u64) -> bool {
        let Some(span) = pages
            .checked_mul(PAGE_SIZE)
            .and_then(|size| PhysRange::from_size(address, size))
        else {
            return false;
        };
        let mut claimed = self.claimed.lock();
        if let Some(pos) = claimed.iter().position(|&r| r == span) {
            claimed.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

/// `path` from a boot entry made relative to the filesystem root and
/// prefixed with `prefix` (e.g. `boot/` when scanning an ext4 root volume).
fn boot_path(prefix: &str, path: &str) -> Option<String<128>> {
    let relative = path.trim_start_matches(['/', '\\']);
    if relative.is_empty() {
        return None;
    }
    let mut out = String::new();
    out.push_str(prefix).ok()?;
    for c in relative.chars() {
        out.push(if c == '\\' { '/' } else { c }).ok()?;
    }
    Some(out)
}

/// Which configuration file named a Linux entry.
#[derive(Clone, Copy, Debug)]
pub enum Source {
    Bls,
    Grub,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Bls => "BLS",
            Source::Grub => "GRUB",
        }
    }
}

/// A kernel named by a BLS or `grub.cfg` entry. Discovery only keeps entries
/// whose kernel and initrds all exist.
pub struct LinuxEntry {
    pub title: alloc::string::String,
    pub source: Source,
    /// Short name of the disk, e.g. `NVMe ns1`.
    pub disk: alloc::string::String,
    device: StorageId,
    partition: gpt::Partition,
    filesystem: FsKind,
    kernel: String<128>,
    initrds: Vec<String<128>, { bls::MAX_INITRDS }>,
    options: alloc::string::String,
    acpi_rsdp: Option<u64>,
}

/// Why a [`LinuxEntry`] did not boot.
#[derive(Debug)]
pub enum LinuxBootFailure {
    /// The filesystem could not be mounted again.
    Mount,
    Load(LinuxBootError),
}

impl core::fmt::Display for LinuxBootFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Mount => f.write_str("filesystem unavailable"),
            Self::Load(e) => write!(f, "kernel load failed ({e:?})"),
        }
    }
}

/// The filesystem being scanned and what its entries are handed at boot.
struct Volume<'a> {
    device: &'a StorageDevice,
    partition: &'a gpt::Partition,
    /// How [`LinuxEntry::boot`] mounts it again.
    filesystem: FsKind,
    acpi_rsdp: Option<u64>,
}

impl Volume<'_> {
    /// The entry for `linux` and `initrds` under `prefix`; `None` unless
    /// every file exists and is non-empty.
    fn entry(
        &self,
        fs: &mut dyn BootFilesystem,
        prefix: &str,
        (title, source): (&str, Source),
        linux: &str,
        initrds: &[impl AsRef<str>],
        options: &str,
    ) -> Option<LinuxEntry> {
        let kernel = boot_path(prefix, linux)?;
        let mut paths = Vec::new();
        for initrd in initrds {
            paths.push(boot_path(prefix, initrd.as_ref())?).ok()?;
        }
        let present = core::iter::once(&kernel)
            .chain(&paths)
            .all(|path| matches!(fs.file_size(path), Ok(1..)));
        present.then(|| LinuxEntry {
            title: title.into(),
            source,
            disk: self.device.label.as_str().into(),
            device: self.device.id,
            partition: self.partition.clone(),
            filesystem: self.filesystem,
            kernel,
            initrds: paths,
            options: options.into(),
            acpi_rsdp: self.acpi_rsdp,
        })
    }
}

/// Add each usable BLS (`<prefix>loader/entries`) and, at the root,
/// `grub.cfg` entry on `fs` to `out` while it is shorter than `limit`.
/// Returns whether any was added.
fn scan(
    fs: &mut dyn BootFilesystem,
    volume: &Volume<'_>,
    prefix: &str,
    out: &mut alloc::vec::Vec<LinuxEntry>,
    limit: usize,
) -> bool {
    let before = out.len();
    if let Ok(discovery) = bls::discover_entries_at(fs, prefix) {
        let room = limit.saturating_sub(out.len());
        out.extend(
            discovery
                .entries
                .iter()
                .filter_map(|e| {
                    let name = (e.display_title(), Source::Bls);
                    volume.entry(fs, prefix, name, &e.linux, &e.initrds, &e.options)
                })
                .take(room),
        );
    }
    if prefix.is_empty()
        && let Ok(grub_cfg) = grub::parse_config(fs)
    {
        let room = limit.saturating_sub(out.len());
        out.extend(
            grub_cfg
                .entries
                .iter()
                .filter(|e| e.is_valid())
                .filter_map(|e| {
                    let name = (e.title.as_str(), Source::Grub);
                    volume.entry(fs, prefix, name, &e.linux, &e.initrds, &e.options)
                })
                .take(room),
        );
    }
    out.len() > before
}

/// Up to `limit` usable BLS or `grub.cfg` Linux entries from the storage
/// devices (FAT, plus ext4 with the `ext4` feature). Booted kernels get
/// `acpi_rsdp`.
pub fn discover(acpi_rsdp: Option<u64>, limit: usize) -> alloc::vec::Vec<LinuxEntry> {
    let mut out = alloc::vec::Vec::new();
    for device in &storage::devices() {
        let Ok(Ok(partitions)) = storage::with_disk(device.id, gpt::read_partitions_auto) else {
            continue;
        };
        for partition in &partitions {
            if out.len() >= limit {
                return out;
            }
            let fat = Volume {
                device,
                partition,
                filesystem: FsKind::Fat,
                acpi_rsdp,
            };
            let on_fat = boot_fs::with_filesystem(device.id, partition, FsKind::Fat, |fs| {
                scan(fs, &fat, "", &mut out, limit)
            })
            .unwrap_or(false);

            #[cfg(feature = "ext4")]
            if !on_fat && !partition.is_esp {
                let kind = FsKind::Ext {
                    media: device.info,
                    discovery: true,
                };
                let ext = Volume {
                    filesystem: kind.for_boot(),
                    ..fat
                };
                boot_fs::with_filesystem(device.id, partition, kind, |fs| {
                    // A separate /boot volume, and a root volume with /boot.
                    scan(fs, &ext, "", &mut out, limit);
                    scan(fs, &ext, "boot/", &mut out, limit);
                });
            }
            #[cfg(not(feature = "ext4"))]
            let _ = on_fat;
        }
    }
    out
}

impl LinuxEntry {
    /// Load and start the kernel. Returns only if it could not be loaded.
    pub fn boot(&self) -> LinuxBootFailure {
        let memory = BiosLinuxMemoryBackend::new(e820::regions());
        let framebuffer = display::framebuffer();
        let initrds: Vec<&str, { bls::MAX_INITRDS }> =
            self.initrds.iter().map(|s| s.as_str()).collect();
        log::info!(
            "Direct Linux boot ({}): {}",
            self.source.name(),
            self.kernel
        );
        // The kernel is started only after `with_filesystem` returns:
        // booting shuts the storage drivers down, which must not happen
        // while the disk is still borrowed.
        let loaded =
            boot_fs::with_filesystem(self.device, &self.partition, self.filesystem, |fs| {
                linux_boot::load_linux_from_fs::<true>(
                    fs,
                    &memory,
                    &self.kernel,
                    &initrds,
                    &self.options,
                    self.acpi_rsdp,
                    framebuffer.as_ref(),
                    false,
                )
            });
        match loaded {
            None => LinuxBootFailure::Mount,
            Some(Err(e)) => LinuxBootFailure::Load(e),
            // SAFETY: the kernel, initrds and boot_params were placed in RAM
            // claimed through `BiosLinuxMemoryBackend`, and no driver state
            // is borrowed; control never returns.
            Some(Ok(mut kernel)) => unsafe { kernel.boot_direct() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crabefi_memmap::{MemoryRegion, RegionType};

    #[test]
    fn aligned_allocations_skip_claims_and_reserved_holes_in_both_directions() {
        let p = PAGE_SIZE;
        let map = e820::build(
            &[MemoryRegion {
                base: p,
                size: 15 * p,
                region_type: RegionType::Ram,
            }],
            &[PhysRange::new(6 * p, 10 * p).unwrap()],
        )
        .unwrap();
        let memory = BiosLinuxMemoryBackend::new(&map);
        assert!(memory.claim_address(2 * p, 2));
        assert!(memory.claim_address(14 * p, 2));
        let alloc = |placement| memory.allocate_in_range(2, p..=16 * p - 1, 2 * p, placement);
        assert_eq!(alloc(Placement::Lowest), Some(4 * p));
        assert_eq!(alloc(Placement::Highest), Some(12 * p));
        assert_eq!(alloc(Placement::Lowest), Some(10 * p));
        assert_eq!(alloc(Placement::Highest), None);
    }

    #[test]
    fn native_map_preserves_splits_or_rejects_the_whole_map() {
        // Each island of reserved memory splits the surrounding RAM in two.
        let mut platform = [MemoryRegion {
            base: 0,
            size: 256 * PAGE_SIZE,
            region_type: RegionType::Ram,
        }; e820::MAX_PLATFORM_REGIONS];
        for (i, region) in platform.iter_mut().skip(1).enumerate() {
            region.base = (2 * i as u64 + 1) * PAGE_SIZE;
            region.size = PAGE_SIZE;
            region.region_type = RegionType::Reserved;
        }
        let mut params = BootParams::new();
        let tail = PhysRange::new(255 * PAGE_SIZE, 256 * PAGE_SIZE).unwrap();
        let map = e820::build(&platform, &[tail]).unwrap();
        let backend = BiosLinuxMemoryBackend::new(&map);
        assert_eq!(backend.populate_e820(&mut params).unwrap(), 128);
        let last = |params: &BootParams| {
            let e = params.e820_entry(127).unwrap();
            (e.addr, e.size, e.entry_type)
        };
        assert_eq!(last(&params), (tail.start(), PAGE_SIZE, 2));
        let extra = PhysRange::new(129 * PAGE_SIZE, 130 * PAGE_SIZE).unwrap();
        let map = e820::build(&platform, &[extra]).unwrap();
        assert!(matches!(
            BiosLinuxMemoryBackend::new(&map).populate_e820(&mut params),
            Err(E820MapError::TooManyEntries)
        ));
        assert_eq!(params.num_e820_entries(), 128);
        assert_eq!(last(&params), (tail.start(), PAGE_SIZE, 2));
    }
}
