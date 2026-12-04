//! Platform abstraction for embedding `crabios-core` in external firmware
//! (such as `fstart`) or standalone payloads (`crabios-coreboot`).

pub use crabefi_drivers::drivers::block::{BlockDevice, BlockDeviceInfo, BlockError};
pub use crabefi_drivers::drivers::serial::SerialConfig;
pub use crabefi_drivers::platform::{
    ConsoleInput, DebugOutput, Key, KeyState, PciEcamRegion, Timer,
};
pub use crabefi_memmap::{MemoryRegion, RegionType as MemoryType};
pub use crabefi_ui::FramebufferConfig;

/// Platform reset handler, used when no bootable device is found.
pub trait ResetHandler: Sync {
    fn reset(&self) -> !;
}

/// Chipset control for the legacy BIOS region at `0xF0000..0x100000`.
///
/// `crabios` copies its 16-bit shim and table entry points there. Without a
/// `LegacyRegion`, `crabios` handles the Intel Q35 and i440FX host bridges
/// itself and otherwise assumes the F-segment is already writable RAM. The
/// copy is always verified by reading it back.
pub trait LegacyRegion {
    /// Route `0xF0000..0x100000` reads and writes to DRAM.
    fn make_fseg_writable(&self);
    /// Route reads to DRAM and drop writes (lock the BIOS image).
    fn make_fseg_read_only(&self);
}

/// Serial console used for `INT 10h` output mirroring, `INT 16h` input and
/// `crabios` diagnostics.
pub enum Console {
    /// No serial console.
    None,
    /// A 16550-compatible UART (I/O port or MMIO) driven by `crabefi-drivers`.
    /// An I/O-port UART is also advertised to DOS in the BIOS Data Area.
    Uart(SerialConfig),
    /// A platform-provided console driver.
    Platform(&'static mut dyn DebugOutput),
}

/// Optional direct Linux boot policy (when `native-boot` is enabled).
///
/// Uses the shared `crabefi-boot` crate (`fs`, `bls`, `grub`, `linux_boot`) to
/// scan GPT/MBR partitions for BLS (`loader/entries/*.conf`) or `grub.cfg` Linux
/// entries and boot them directly before falling back to legacy `INT 19h`.
#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeBootConfig {
    /// Scan discovered storage disks for BLS / GRUB Linux entries before MBR boot.
    pub try_before_mbr: bool,
}

/// Configuration supplied by the embedding firmware to [`crate::init_platform`].
pub struct PlatformConfig<'a> {
    /// Physical memory map describing RAM, MMIO, and reserved regions.
    pub memory_map: &'a [MemoryRegion],
    /// Monotonic timer for driver delays and timeouts. `None` calibrates the
    /// TSC with `crabefi-drivers` (using the ACPI PM timer when
    /// [`Self::acpi_rsdp`] is given).
    pub timer: Option<&'a dyn Timer>,
    /// Serial console configuration (initialized by `init_platform`).
    pub console: Console,
    /// Physical address range `[start, end)` occupied by the running firmware
    /// image (reserved in E820 so bootloaders/OSes never overwrite `crabios`).
    pub firmware_region: (u64, u64),
    /// Physical address of the 64-bit identity-mapped PML4 (< 4 GiB) used by
    /// the 16-bit <-> 64-bit BIOS trampoline.
    #[cfg(target_arch = "x86_64")]
    pub pml4_phys: u64,
    /// Optional linear framebuffer (e.g. from coreboot `LB_TAG_FRAMEBUFFER` or `fstart`).
    pub framebuffer: Option<FramebufferConfig>,
    /// Optional PCIe ECAM regions (falls back to legacy 0xCF8/0xCFC if empty).
    pub pci_ecam_regions: &'a [PciEcamRegion],
    /// Optional platform-provided block devices registered alongside PCI/USB storage.
    pub block_devices: &'a mut [&'a mut dyn BlockDevice],
    /// ACPI RSDP. Copied to the F-segment so legacy-booted operating systems
    /// can find the ACPI tables, and passed to directly-booted Linux kernels.
    pub acpi_rsdp: Option<u64>,
    /// SMBIOS 2.x/3.x entry point, copied to the F-segment.
    pub smbios_entry: Option<u64>,
    /// Chipset control for the F-segment (see [`LegacyRegion`]).
    pub legacy_region: Option<&'a dyn LegacyRegion>,
    /// Reset handler used when no bootable device is found. Without one,
    /// `crabios` halts instead.
    pub reset: Option<&'static dyn ResetHandler>,
    /// Optional direct Linux boot configuration (shared `crabefi-boot` BLS/GRUB/bzImage).
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    pub native_boot: Option<NativeBootConfig>,
}
