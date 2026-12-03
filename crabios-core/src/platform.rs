//! Platform abstraction traits for embedding `crabios-core` in external
//! firmware (such as `fstart`) or standalone payloads (`crabios-coreboot`).

pub use crabefi_drivers::drivers::block::{BlockDevice, BlockDeviceInfo, BlockError};
pub use crabefi_drivers::platform::{ConsoleInput, DebugOutput, Key, KeyState, PciEcamRegion, Timer};
pub use crabefi_memmap::{MemoryRegion, RegionType as MemoryType};
pub use crabefi_ui::FramebufferConfig;

/// Platform reset handler.
pub trait ResetHandler {
    fn reset(&self) -> !;
}

/// Optional direct Linux `bzImage` boot configuration (when `native-boot` is enabled).
#[cfg(feature = "native-boot")]
pub struct DirectLinuxConfig<'a> {
    /// Raw Linux x86_64 `bzImage` bytes.
    pub kernel: &'a [u8],
    /// Optional initramfs / initrd bytes.
    pub initrd: Option<&'a [u8]>,
    /// Kernel command line (NUL termination added automatically).
    pub cmdline: &'a str,
}

/// Configuration supplied by the embedding firmware to [`crate::init_platform`].
pub struct PlatformConfig<'a> {
    /// Physical memory map describing RAM, MMIO, and reserved regions.
    pub memory_map: &'a [MemoryRegion],
    /// Monotonic timer for driver delays and timeouts.
    pub timer: &'a dyn Timer,
    /// Physical address range `[start, end)` occupied by the running firmware
    /// image (reserved in E820 so bootloaders/OSes never overwrite `crabios`).
    pub firmware_region: (u64, u64),
    /// Physical address of the 64-bit identity-mapped PML4 (< 4 GiB) used by
    /// the 16-bit <-> 64-bit BIOS trampoline.
    pub pml4_phys: u64,
    /// Optional linear framebuffer (e.g. from coreboot `LB_TAG_FRAMEBUFFER` or `fstart`).
    pub framebuffer: Option<FramebufferConfig>,
    /// Optional debug output sink (e.g., serial + CBMEM console).
    pub debug_output: Option<&'static mut dyn DebugOutput>,
    /// Optional PCIe ECAM regions (falls back to legacy 0xCF8/0xCFC if empty).
    pub pci_ecam_regions: &'a [PciEcamRegion],
    /// Optional platform-provided block devices registered alongside PCI/USB storage.
    pub block_devices: &'a mut [&'a mut dyn BlockDevice],
    /// Optional reset handler.
    pub reset: Option<&'a dyn ResetHandler>,
    /// Optional direct Linux `bzImage` to boot immediately (bypassing MBR/INT 19h).
    #[cfg(feature = "native-boot")]
    pub direct_linux: Option<DirectLinuxConfig<'a>>,
}
