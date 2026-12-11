//! Direct Linux boot powered by the shared `crabefi-boot` crate
//! (`fs`, `bls`, `grub`, `linux_boot`).
//!
//! Implements [`crabefi_boot::linux_boot::LinuxMemoryBackend`] over `crabios`'s
//! E820 memory map so `crabios` and `CrabEFI` share identical GPT/FAT/ext4,
//! BLS, `grub.cfg`, and `bzImage` loading code.

use core::ops::RangeInclusive;

use crabefi_boot::bls;
use crabefi_boot::fs::boot::{self as boot_fs, BootFilesystem, Kind as FsKind};
use crabefi_boot::fs::gpt;
use crabefi_boot::grub;
use crabefi_boot::linux_boot::{
    self, BootParams, E820MapError, LinuxMemoryBackend, LoadedLinux, Placement,
};
use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::storage;
use crabefi_memmap::{MemoryRegion, RegionType};
use crabefi_ui::FramebufferConfig;
use heapless::{String, Vec};
use spin::Mutex;

use crate::bios::e820;

/// Tracks physical ranges claimed during a direct Linux load so kernel, initrd,
/// boot_params, and cmdline never overlap each other.
static CLAIMED_RANGES: Mutex<Vec<(u64, u64), 16>> = Mutex::new(Vec::new());

struct BiosLinuxMemoryBackend;

fn overlaps_claimed(claimed: &[(u64, u64)], start: u64, end: u64) -> bool {
    claimed.iter().any(|&(cs, ce)| start < ce && end > cs)
}

fn fits_e820_ram(start: u64, end: u64) -> bool {
    let mut idx = 0usize;
    loop {
        let Some((entry, next)) = e820::get(idx) else {
            return false;
        };
        if entry.kind.get() == e820::E820_RAM {
            let e_start = entry.base.get();
            let e_end = e_start.saturating_add(entry.length.get());
            if start >= e_start && end <= e_end {
                return true;
            }
        }
        if next == 0 {
            return false;
        }
        idx = next;
    }
}

// SAFETY: every claim or allocation lies inside an `E820_RAM` entry (crabios's
// own image and pool are E820-reserved, so never returned) and is recorded in
// `CLAIMED_RANGES`, which rejects overlapping ranges until they are freed.
unsafe impl LinuxMemoryBackend for BiosLinuxMemoryBackend {
    fn populate_e820(&self, params: &mut BootParams) -> Result<usize, E820MapError> {
        let mut regions: Vec<MemoryRegion, 64> = Vec::new();
        let mut idx = 0usize;
        while let Some((entry, next)) = e820::get(idx) {
            let region_type = match entry.kind.get() {
                e820::E820_RAM => RegionType::Ram,
                e820::E820_ACPI => RegionType::AcpiReclaimable,
                e820::E820_NVS => RegionType::AcpiNvs,
                _ => RegionType::Reserved,
            };
            let _ = regions.push(MemoryRegion {
                base: entry.base.get(),
                size: entry.length.get(),
                region_type,
            });
            if next == 0 {
                break;
            }
            idx = next;
        }
        params.set_memory_map(&regions);
        Ok(params.num_e820_entries())
    }

    fn claim_address(&self, address: u64, pages: u64) -> bool {
        let Some(bytes) = pages.checked_mul(PAGE_SIZE) else {
            return false;
        };
        let Some(end) = address.checked_add(bytes) else {
            return false;
        };
        if !fits_e820_ram(address, end) {
            return false;
        }
        let mut claimed = CLAIMED_RANGES.lock();
        if overlaps_claimed(&claimed, address, end) {
            return false;
        }
        claimed.push((address, end)).is_ok()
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
        let mut claimed = CLAIMED_RANGES.lock();

        let mut best: Option<u64> = None;
        let mut idx = 0usize;
        while let Some((entry, next)) = e820::get(idx) {
            if entry.kind.get() == e820::E820_RAM {
                let r_start = entry.base.get().max(*range.start());
                let r_end = entry
                    .base
                    .get()
                    .saturating_add(entry.length.get())
                    .min(range.end().saturating_add(1));

                if r_end > r_start && r_end - r_start >= bytes {
                    match placement {
                        Placement::Lowest => {
                            let mut cand = (r_start.checked_add(align - 1)?) & !(align - 1);
                            while cand.checked_add(bytes).is_some_and(|e| e <= r_end) {
                                if !overlaps_claimed(&claimed, cand, cand + bytes) {
                                    if best.is_none_or(|b| cand < b) {
                                        best = Some(cand);
                                    }
                                    break;
                                }
                                cand = cand.checked_add(align)?;
                            }
                        }
                        Placement::Highest => {
                            let mut cand = (r_end - bytes) & !(align - 1);
                            while cand >= r_start {
                                if !overlaps_claimed(&claimed, cand, cand + bytes) {
                                    if best.is_none_or(|b| cand > b) {
                                        best = Some(cand);
                                    }
                                    break;
                                }
                                match cand.checked_sub(align) {
                                    Some(prev) => cand = prev,
                                    None => break,
                                }
                            }
                        }
                    }
                }
            }
            if next == 0 {
                break;
            }
            idx = next;
        }

        if let Some(addr) = best {
            claimed.push((addr, addr + bytes)).ok()?;
        }
        best
    }

    unsafe fn free_pages(&self, address: u64, pages: u64) -> bool {
        let end = address.saturating_add(pages.saturating_mul(PAGE_SIZE));
        let mut claimed = CLAIMED_RANGES.lock();
        if let Some(pos) = claimed.iter().position(|&(s, e)| s == address && e == end) {
            claimed.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

static BIOS_LINUX_MEMORY: BiosLinuxMemoryBackend = BiosLinuxMemoryBackend;

#[cfg(test)]
#[test]
fn native_map_preserves_splits_or_rejects_the_whole_map() {
    use crate::platform::PhysRange;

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
    let map = e820::build(&platform, &[]).unwrap();
    e820::install(map, &[]);
    assert_eq!(BIOS_LINUX_MEMORY.populate_e820(&mut params).unwrap(), 127);
    let extra = PhysRange::new(129 * PAGE_SIZE, 130 * PAGE_SIZE).unwrap();
    let map = e820::build(&platform, &[extra]).unwrap();
    e820::install(map, &[]);
    assert!(matches!(
        BIOS_LINUX_MEMORY.populate_e820(&mut params),
        Err(E820MapError::TooManyEntries)
    ));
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

/// Where entries are looked up and what the kernel is handed.
#[derive(Clone, Copy)]
struct LoadContext<'a> {
    /// Prefix of BLS paths on this filesystem (e.g. `boot/`).
    prefix: &'a str,
    acpi_rsdp: Option<u64>,
    framebuffer: Option<&'a FramebufferConfig>,
}

/// Load one boot entry's kernel and initrds; returns the loaded kernel.
fn load_entry(
    fs: &mut dyn BootFilesystem,
    ctx: LoadContext<'_>,
    source: &str,
    title: &str,
    linux: &str,
    initrds: &[impl AsRef<str>],
    options: &str,
) -> Option<LoadedLinux<'static>> {
    let prefix = ctx.prefix;
    let kernel = boot_path(prefix, linux)?;
    let mut initrd_paths: Vec<String<128>, { bls::MAX_INITRDS }> = Vec::new();
    for initrd in initrds {
        initrd_paths
            .push(boot_path(prefix, initrd.as_ref())?)
            .ok()?;
    }
    let initrd_refs: Vec<&str, { bls::MAX_INITRDS }> =
        initrd_paths.iter().map(|s| s.as_str()).collect();
    log::info!("Direct Linux boot ({}): '{}' -> {}", source, title, kernel);
    linux_boot::load_linux_from_fs::<true>(
        fs,
        &BIOS_LINUX_MEMORY,
        kernel.as_str(),
        &initrd_refs,
        options,
        ctx.acpi_rsdp,
        ctx.framebuffer,
        false,
    )
    .inspect_err(|e| log::warn!("{} entry '{}' failed: {:?}", source, title, e))
    .ok()
}

/// Load the first working BLS (`<prefix>loader/entries`) or `grub.cfg`
/// entry on `fs`.
fn load_from_fs(fs: &mut dyn BootFilesystem, ctx: LoadContext<'_>) -> Option<LoadedLinux<'static>> {
    if let Ok(discovery) = bls::discover_entries_at(fs, ctx.prefix) {
        for entry in &discovery.entries {
            let loaded = load_entry(
                fs,
                ctx,
                "BLS",
                entry.title.as_str(),
                entry.linux.as_str(),
                &entry.initrds,
                entry.options.as_str(),
            );
            if loaded.is_some() {
                return loaded;
            }
        }
    }

    if ctx.prefix.is_empty()
        && let Ok(grub_cfg) = grub::parse_config(fs)
    {
        for entry in grub_cfg.entries.iter().filter(|e| e.is_valid()) {
            let loaded = load_entry(
                fs,
                ctx,
                "GRUB",
                entry.title.as_str(),
                entry.linux.as_str(),
                &entry.initrds,
                entry.options.as_str(),
            );
            if loaded.is_some() {
                return loaded;
            }
        }
    }
    None
}

/// Scan all discovered storage devices for partitions containing BLS or
/// `grub.cfg` Linux entries (FAT, plus ext4 with the `ext4` feature) and boot
/// the first valid kernel directly. Returns if nothing could be booted.
pub fn try_discover_and_boot(acpi_rsdp: Option<u64>, framebuffer: Option<&FramebufferConfig>) {
    let root = LoadContext {
        prefix: "",
        acpi_rsdp,
        framebuffer,
    };
    for dev in storage::devices() {
        let Ok(Ok(partitions)) = storage::with_disk(dev.id, gpt::read_partitions_auto) else {
            continue;
        };
        for part in &partitions {
            // The kernel is booted only after `with_filesystem` returns:
            // booting shuts the storage drivers down, which must not happen
            // while the disk is still borrowed.
            let mut loaded =
                boot_fs::with_filesystem(dev.id, part, FsKind::Fat, |fs| load_from_fs(fs, root))
                    .flatten();

            #[cfg(feature = "ext4")]
            if loaded.is_none() && !part.is_esp {
                let kind = FsKind::Ext {
                    media: dev.info,
                    discovery: false,
                };
                loaded = boot_fs::with_filesystem(dev.id, part, kind, |fs| {
                    // A separate /boot volume, then a root volume with /boot.
                    load_from_fs(fs, root).or_else(|| {
                        let boot = LoadContext {
                            prefix: "boot/",
                            ..root
                        };
                        load_from_fs(fs, boot)
                    })
                })
                .flatten();
            }

            if let Some(mut kernel) = loaded.take() {
                // SAFETY: the kernel, initrds and boot_params were placed in
                // RAM claimed through `BiosLinuxMemoryBackend`, and no driver
                // state is borrowed; control never returns.
                unsafe { kernel.boot_direct() }
            }
        }
    }
}
