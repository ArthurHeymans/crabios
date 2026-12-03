//! `crabios-core` — a platform-agnostic legacy x86 BIOS library in Rust.
//!
//! Designed to be either linked directly into host firmware (e.g. `fstart`)
//! or wrapped in a standalone coreboot payload (`crabios-coreboot`), sharing
//! `crabefi-drivers` via its pluggable [`crabefi_drivers::dma::PageAllocator`].

#![cfg_attr(not(test), no_std)]
#![cfg_attr(target_arch = "x86_64", feature(abi_x86_interrupt))]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod allocator;
pub mod bios;
pub mod bregs;
#[cfg_attr(target_arch = "x86", path = "cpu32.rs")]
pub mod cpu;
pub mod dispatch;
#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
pub mod linux_boot;
pub mod platform;
pub mod shim16;

use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::{keyboard, pci, serial, storage};
use crabefi_drivers::time;
use crabefi_memmap::{MemoryRegion, RegionType};

#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
pub use platform::NativeBootConfig;
pub use platform::{
    BlockDevice, BlockDeviceInfo, BlockError, Console, ConsoleInput, DebugOutput,
    FramebufferConfig, Key, KeyState, LegacyRegion, MemoryRegion as BiosMemoryRegion, MemoryType,
    PciEcamRegion, PlatformConfig, ResetHandler, SerialConfig, Timer,
};

/// Legacy BIOS area reserved in E820: EBDA through the end of the F-segment.
const LOW_RESERVED: (u64, u64) = (bios::EBDA_PHYS, 0x10_0000);

/// Select a 4 KiB-aligned `size`-byte RAM range below 4 GiB that avoids
/// low memory (< 16 MiB) and `firmware_region`, preferring the highest.
fn find_reserved_pool(
    memory_map: &[MemoryRegion],
    firmware_region: (u64, u64),
    size: u64,
) -> Option<u64> {
    const MIN_BASE: u64 = 0x0100_0000; // Keep first 16 MiB free for bootloaders/kernels.
    const MAX_END: u64 = 0x1_0000_0000; // Stay below 4 GiB for 32-bit DMA & trampoline.

    let (fw_start, fw_end) = firmware_region;
    let mut best: Option<u64> = None;
    for r in memory_map
        .iter()
        .filter(|r| r.region_type == RegionType::Ram)
    {
        let r_start = r.base.max(MIN_BASE);
        let r_end = r.base.saturating_add(r.size).min(MAX_END);
        // Sub-ranges of this region outside `firmware_region`.
        let candidates = [(r_start, r_end.min(fw_start)), (r_start.max(fw_end), r_end)];
        for (c_start, c_end) in candidates {
            if c_end <= c_start || c_end - c_start < size {
                continue;
            }
            let base = (c_end - size) & !(PAGE_SIZE - 1);
            if base >= c_start && best.is_none_or(|b| base > b) {
                best = Some(base);
            }
        }
    }
    best
}

/// Report an initialization failure and stop.
fn fatal(what: core::fmt::Arguments<'_>) -> ! {
    log::error!("crabios: {}", what);
    cpu::halt_forever()
}

/// Check whether `[addr, addr + len)` is non-null and fits in `0..=max_addr`.
pub(crate) fn phys_range_fits_within(addr: u64, len: u64, max_addr: u64) -> bool {
    addr != 0
        && len != 0
        && addr
            .checked_add(len - 1)
            .is_some_and(|last| last <= max_addr)
}

/// Check whether `[addr, addr + len)` is non-null and addressable by this CPU.
pub fn phys_range_fits(addr: u64, len: u64) -> bool {
    phys_range_fits_within(addr, len, usize::MAX as u64)
}

/// Convert a physical address range to a raw pointer if it fits in the
/// current architecture's address space.
pub fn phys_range_to_ptr(addr: u64, len: usize) -> Option<*const u8> {
    phys_range_fits(addr, len as u64).then_some(addr as *const u8)
}

fn init_console(console: Console) -> Option<u16> {
    match console {
        Console::None => None,
        Console::Uart(cfg) => {
            if cfg.mmio && !phys_range_fits(cfg.baseaddr, 8 * u64::from(cfg.regwidth.max(1))) {
                return None;
            }
            serial::init_from_config(&cfg);
            (!cfg.mmio).then_some(cfg.baseaddr as u16)
        }
        Console::Platform(out) => {
            // SAFETY: `out` is `'static` and lives for the firmware lifetime.
            unsafe { serial::init_from_platform_raw(out) };
            None
        }
    }
}

/// Initialize `crabios` from the platform configuration, enumerate hardware
/// using `crabefi-drivers`, install the 16-bit BIOS shim in `0xF0000`, and
/// boot the first bootable MBR disk via `INT 19h`.
///
/// Replaces the CPU's GDT and IDT with `crabios`'s own (see [`cpu`]).
/// On 32-bit x86, enter in flat protected mode at CPL0 with paging disabled
/// and A20 enabled. The 32-bit runtime can only dereference physical
/// addresses below 4 GiB. On x86-64, use identity-mapped long mode.
pub fn init_platform(config: PlatformConfig<'_>) -> ! {
    // 1. Console first so everything below can log; then descriptor tables
    //    so CPU exceptions are reported rather than triple-faulting.
    let com_port = init_console(config.console);
    cpu::init();
    match config.timer {
        Some(timer) => time::init_from_platform(timer),
        None => time::init(config.acpi_rsdp),
    }
    log::info!(
        "=== crabios starting ({}-bit Rust BIOS + 16-bit real-mode shim) ===",
        usize::BITS
    );

    // 2. BIOS Data Area before anything stores state in it.
    bios::init_bda(com_port);

    // 3. Reserved pool for heap + DMA pages, registered with `crabefi-drivers`.
    let Some(pool_base) = find_reserved_pool(
        config.memory_map,
        config.firmware_region,
        allocator::TOTAL_POOL_SIZE,
    ) else {
        fatal(format_args!(
            "no {} MiB RAM region below 4 GiB for the BIOS pool (memory map has {} entries)",
            allocator::TOTAL_POOL_SIZE >> 20,
            config.memory_map.len()
        ));
    };
    let pool_end = pool_base + allocator::TOTAL_POOL_SIZE;
    log::info!(
        "Reserved BIOS pool: {:#010x}..{:#010x} ({} MiB)",
        pool_base,
        pool_end,
        allocator::TOTAL_POOL_SIZE >> 20
    );
    allocator::init(pool_base);

    // 4. E820 map and display.
    if let Err(e) = bios::e820::init(
        config.memory_map,
        LOW_RESERVED,
        config.firmware_region,
        (pool_base, pool_end),
    ) {
        fatal(format_args!("cannot build the E820 map: {:?}", e));
    }
    bios::display::init(config.framebuffer);
    if let Some(reset) = config.reset {
        bios::int19::set_reset_handler(reset);
    }

    // 5. PCI and the shared `crabefi-drivers` (NVMe, AHCI, SDHCI, USB).
    if !config.pci_ecam_regions.is_empty()
        && pci::set_ecam_regions(config.pci_ecam_regions).is_err()
    {
        log::warn!("Invalid PCIe ECAM regions; using legacy configuration access");
    }
    pci::init();
    pci::bind_drivers(|_| true);
    // Let USB enumeration finish so USB disks exist before INT 13h drives
    // are snapshotted below.
    crabefi_drivers::drivers::usb::settle_buses();
    if !config.block_devices.is_empty() {
        // SAFETY: `init_platform` never returns (`-> !`), so the devices live
        // for the remaining firmware lifetime.
        unsafe {
            storage::register_platform_block_devices(config.block_devices);
        }
    }
    keyboard::init();

    // 6. Optional direct Linux boot via `crabefi-boot` (GPT/FAT/ext4 + BLS/GRUB).
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    if config.native_boot.is_some_and(|nb| nb.try_before_mbr) {
        linux_boot::try_discover_and_boot(config.acpi_rsdp, config.framebuffer.as_ref());
    }

    // 7. Storage devices become INT 13h drives 0x80..
    bios::set_hard_disk_count(bios::int13::init_drives());

    // 8. Install the 16-bit shim and ACPI/SMBIOS entry points in the
    //    F-segment, point the IVT at it and set up the PIC/PIT for real mode.
    let tables = shim16::LegacyTables {
        acpi_rsdp: config.acpi_rsdp,
        smbios_entry: config.smbios_entry,
    };
    let (hdr, fseg_data) = match shim16::install(
        #[cfg(target_arch = "x86_64")]
        config.pml4_phys,
        dispatch::crabios_dispatch,
        config.legacy_region,
        &tables,
    ) {
        Ok(v) => v,
        Err(e) => fatal(format_args!("cannot install the 16-bit shim: {:?}", e)),
    };
    bios::int10::set_fseg_data(fseg_data);
    bios::install_ivt(&hdr);
    bios::pic::init();
    log::info!("Installed 16-bit BIOS shim at 0xF0000 and initialized IVT/BDA/PIC");

    // 9. Boot the first bootable MBR disk.
    bios::int19::boot_first_disk()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ram(base: u64, size: u64) -> MemoryRegion {
        MemoryRegion {
            base,
            size,
            region_type: RegionType::Ram,
        }
    }

    #[test]
    fn pool_avoids_firmware_and_low_memory() {
        let map = [ram(0x10_0000, 0x7FF0_0000)];
        let fw = (0x7000_0000, 0x7100_0000);
        let base = find_reserved_pool(&map, fw, 16 << 20).unwrap();
        assert_eq!(base, 0x8000_0000 - (16 << 20));

        let fw_top = (0x7F00_0000, 0x8000_0000);
        let base = find_reserved_pool(&map, fw_top, 16 << 20).unwrap();
        assert_eq!(base + (16 << 20), 0x7F00_0000);

        assert_eq!(
            find_reserved_pool(&[ram(0, 0x100_0000)], fw, 16 << 20),
            None
        );
    }
}
