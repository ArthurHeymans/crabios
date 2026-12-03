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
use crabefi_boot::linux_boot::{self, BootParams, E820MapError, LinuxMemoryBackend, Placement};
use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::storage;
use crabefi_memmap::{MemoryRegion, RegionType};
use crabefi_ui::FramebufferConfig;
use heapless::Vec;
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

impl LinuxMemoryBackend for BiosLinuxMemoryBackend {
    fn populate_e820(&self, params: &mut BootParams) -> Result<usize, E820MapError> {
        let mut regions: Vec<MemoryRegion, 64> = Vec::new();
        let mut idx = 0usize;
        loop {
            let Some((entry, next)) = e820::get(idx) else {
                break;
            };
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
        loop {
            let Some((entry, next)) = e820::get(idx) else {
                break;
            };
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

    fn free_pages(&self, address: u64, pages: u64) -> bool {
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

/// Register `crabios`'s E820 memory backend with `crabefi-boot`.
pub fn init() {
    linux_boot::set_memory_backend(&BIOS_LINUX_MEMORY);
}

fn try_boot_on_fs(
    fs: &mut dyn BootFilesystem,
    acpi_rsdp: Option<u64>,
    framebuffer: Option<&FramebufferConfig>,
) {
    // 1. Try Boot Loader Specification (BLS) entries first.
    if let Ok(discovery) = bls::discover_entries(fs)
        && !discovery.is_empty()
    {
        for entry in &discovery.entries {
            let initrds: Vec<&str, { bls::MAX_INITRDS }> =
                entry.initrds.iter().map(|s| s.as_str()).collect();
            log::info!(
                "Direct Linux boot (BLS): '{}' -> {}",
                entry.title,
                entry.linux
            );
            match linux_boot::load_linux_from_fs::<true>(
                fs,
                entry.linux.as_str(),
                &initrds,
                entry.options.as_str(),
                acpi_rsdp,
                framebuffer,
                false,
            ) {
                Ok(mut loaded) => unsafe { loaded.boot_direct() },
                Err(e) => log::warn!("BLS entry '{}' failed: {:?}", entry.title, e),
            }
        }
    }

    // 2. Try GRUB configuration (`grub.cfg`) entries next.
    if let Ok(grub_cfg) = grub::parse_config(fs)
        && !grub_cfg.is_empty()
    {
        for entry in &grub_cfg.entries {
            if !entry.is_valid() {
                continue;
            }
            let initrds: Vec<&str, { bls::MAX_INITRDS }> =
                entry.initrds.iter().map(|s| s.as_str()).collect();
            log::info!(
                "Direct Linux boot (GRUB): '{}' -> {}",
                entry.title,
                entry.linux
            );
            match linux_boot::load_linux_from_fs::<true>(
                fs,
                entry.linux.as_str(),
                &initrds,
                entry.options.as_str(),
                acpi_rsdp,
                framebuffer,
                false,
            ) {
                Ok(mut loaded) => unsafe { loaded.boot_direct() },
                Err(e) => log::warn!("GRUB entry '{}' failed: {:?}", entry.title, e),
            }
        }
    }
}

/// Scan all discovered storage devices for GPT partitions containing BLS or
/// `grub.cfg` Linux entries and boot the first valid kernel directly.
/// Returns normally if no direct-bootable Linux entry is found.
pub fn try_discover_and_boot(acpi_rsdp: Option<u64>, framebuffer: Option<&FramebufferConfig>) {
    let devices = storage::devices();
    for dev in devices {
        let Ok(Ok(partitions)) = storage::with_disk(dev.id, gpt::read_partitions_auto) else {
            continue;
        };
        for part in &partitions {
            let kind = FsKind::Fat.for_boot();
            let _ = boot_fs::with_filesystem(dev.id, part, kind, |fs| {
                try_boot_on_fs(fs, acpi_rsdp, framebuffer);
            });
        }
    }
}
