//! `crabios-core` — a platform-agnostic legacy x86 BIOS library in Rust.
//!
//! Designed to be either linked directly into host firmware (e.g. `fstart`)
//! or wrapped in a standalone coreboot payload (`crabios-coreboot`), sharing
//! `crabefi-drivers` via its pluggable [`crabefi_drivers::dma::PageAllocator`].

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod allocator;
pub mod bios;
pub mod bregs;
pub mod dispatch;
#[cfg(feature = "native-boot")]
pub mod linux_boot;
pub mod platform;
pub mod shim16;

use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::{keyboard, pci, serial, storage};
use crabefi_drivers::time;
use crabefi_memmap::{MemoryRegion, RegionType};

#[cfg(feature = "native-boot")]
pub use platform::DirectLinuxConfig;
pub use platform::{
    BlockDevice, BlockDeviceInfo, BlockError, ConsoleInput, DebugOutput, FramebufferConfig, Key,
    KeyState, MemoryRegion as BiosMemoryRegion, MemoryType, PciEcamRegion, PlatformConfig,
    ResetHandler, Timer,
};

/// Select a 4 KiB-aligned `size`-byte reserved pool below 4 GiB that avoids
/// low memory (< 16 MiB) and `firmware_region`.
fn find_reserved_pool(
    memory_map: &[MemoryRegion],
    firmware_region: (u64, u64),
    size: u64,
) -> u64 {
    const MIN_BASE: u64 = 0x0100_0000; // Keep first 16 MiB free for bootloaders/kernels.
    const MAX_END: u64 = 0x1_0000_0000; // Stay below 4 GiB for 32-bit DMA & trampoline.

    let fw_start = firmware_region.0;
    let fw_end = firmware_region.1;

    // Prefer the highest fitting slice below 4 GiB.
    let mut best: Option<u64> = None;
    for r in memory_map {
        if r.region_type != RegionType::Ram {
            continue;
        }
        let r_start = r.base.max(MIN_BASE);
        let r_end = r.base.saturating_add(r.size).min(MAX_END);
        if r_end <= r_start {
            continue;
        }
        // Check sub-ranges outside `firmware_region`.
        let candidates = [
            (r_start, r_end.min(fw_start)),
            (r_start.max(fw_end), r_end),
        ];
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

    best.expect("no suitable <4 GiB RAM region for crabios reserved pool")
}

/// Initialize `crabios` from the platform configuration, enumerate hardware
/// using `crabefi-drivers`, install the 16-bit BIOS shim in `0xF0000`, and
/// boot the first bootable MBR disk via `INT 19h`.
pub fn init_platform(config: PlatformConfig<'_>) -> ! {
    // 1. Initialize COM1 serial console & timing first so logging works immediately.
    serial::init_from_config(&serial::SerialConfig {
        mmio: false,
        baseaddr: serial::COM1 as u64,
        baud: 115_200,
        regwidth: 1,
        input_hertz: 0,
    });
    time::init_from_platform(config.timer);

    log::info!("=== crabios starting (64-bit Rust BIOS + 16-bit real-mode shim) ===");

    // 2. Carve out an E820-reserved pool for heap + DMA pages and register
    //    `BiosPageAllocator` with `crabefi-drivers`.
    let pool_base = find_reserved_pool(
        config.memory_map,
        config.firmware_region,
        allocator::TOTAL_POOL_SIZE,
    );
    let pool_end = pool_base + allocator::TOTAL_POOL_SIZE;
    log::info!(
        "Reserved BIOS pool: {:#010x}..{:#010x} ({} MiB)",
        pool_base,
        pool_end,
        allocator::TOTAL_POOL_SIZE / (1024 * 1024)
    );
    allocator::init(pool_base);

    // 3. Initialize display (linear framebuffer + legacy VGA text 0xB8000) and E820 map.
    bios::display::init(config.framebuffer);
    bios::e820::init(
        config.memory_map,
        config.firmware_region,
        (pool_base, pool_end),
    );

    // Optional direct Linux bzImage boot (bypassing MBR/INT 19h).
    #[cfg(feature = "native-boot")]
    if let Some(ref linux_cfg) = config.direct_linux {
        match linux_boot::boot_bzimage(linux_cfg, config.framebuffer) {
            Ok(never) => never,
            Err(err) => log::error!("Direct Linux boot failed: {:?}, falling back to BIOS", err),
        }
    }

    // 4. Initialize PCI & bind shared `crabefi-drivers` (NVMe, AHCI, SDHCI, USB).
    if !config.pci_ecam_regions.is_empty() {
        let _ = pci::set_ecam_regions(config.pci_ecam_regions);
    }
    pci::init();
    pci::bind_drivers(|_| true);

    // Register any platform-provided block devices.
    if !config.block_devices.is_empty() {
        // SAFETY: `init_platform` never returns (`-> !`), so the devices live
        // for the remaining firmware lifetime.
        unsafe {
            storage::register_platform_block_devices(config.block_devices);
        }
    }

    // Initialize PS/2 keyboard if present.
    keyboard::init();

    // 5. Snapshot discovered storage devices as BIOS INT 13h drives (0x80..).
    let num_drives = bios::int13::init_drives();

    // 6. Install 16-bit real-mode shim in 0xF0000 and populate IVT + BDA.
    let hdr = shim16::install(config.pml4_phys, dispatch::crabios_dispatch);
    bios::init_ivt_and_bda(&hdr, num_drives);
    log::info!("Installed 16-bit BIOS shim at 0xF0000 and initialized IVT/BDA");

    // 7. Boot first bootable MBR disk!
    bios::int19::boot_first_disk()
}
