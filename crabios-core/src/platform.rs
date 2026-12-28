//! Platform abstraction for embedding `crabios-core` in external firmware
//! (such as `fstart`) or standalone payloads (`crabios-coreboot`).
//!
//! Initialization is staged (see [`crate::init`]); this module only holds
//! the boundary types embedders construct.

pub use crabefi_drivers::drivers::block::{BlockDevice, BlockDeviceInfo, BlockError};
pub use crabefi_drivers::drivers::serial::{MmioInitPolicy, SerialConfig};
pub use crabefi_drivers::platform::{
    ConsoleInput, DebugOutput, EcamReadWidth, Key, KeyState, PciEcamRegion, Timer,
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

/// Default adapter for embedders without their own chipset driver.
pub(crate) struct IntelPam;

/// PAM0 bits 5:4 route F-segment reads and writes to DRAM.
#[repr(u8)]
enum PamMode {
    ReadOnly = 0x10,
    ReadWrite = 0x30,
}

impl IntelPam {
    fn set_mode(&self, mode: PamMode) {
        use crabefi_drivers::drivers::pci::{self, PciAddress};

        let bridge = PciAddress::new(0, 0, 0, 0);
        let pam0 = match pci::try_read_config_u32(bridge, 0) {
            Ok(0x29C0_8086) => 0x90, // Q35 MCH
            Ok(0x1237_8086) => 0x59, // i440FX PMC
            _ => return,             // Assume the embedder already routed the F-segment to RAM.
        };
        let Ok(val) = pci::try_read_config_u8(bridge, pam0) else {
            return;
        };
        let _ = pci::try_write_config_u8(bridge, pam0, (val & !0x30) | mode as u8);
    }
}

impl LegacyRegion for IntelPam {
    fn make_fseg_writable(&self) {
        self.set_mode(PamMode::ReadWrite);
    }

    fn make_fseg_read_only(&self) {
        self.set_mode(PamMode::ReadOnly);
    }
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

/// A nonempty physical address range `[start, end)`.
///
/// Replaces the `(u64, u64)` tuples embedders used for firmware regions,
/// where an empty or inverted range was representable and only failed (if
/// at all) deep inside initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysRange {
    start: u64,
    end: u64,
}

impl PhysRange {
    /// Build the range, or `None` if it is empty or inverted.
    pub const fn new(start: u64, end: u64) -> Option<Self> {
        if start < end {
            Some(Self { start, end })
        } else {
            None
        }
    }

    pub(crate) fn from_size(start: u64, size: u64) -> Option<Self> {
        Self::new(start, start.checked_add(size)?)
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    pub(crate) fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    pub(crate) fn size(self) -> u64 {
        self.end - self.start
    }

    /// Inclusive start address.
    pub const fn start(&self) -> u64 {
        self.start
    }

    /// Exclusive end address.
    pub const fn end(&self) -> u64 {
        self.end
    }
}
