//! `crabios-core` — a platform-agnostic legacy x86 BIOS library in Rust.
//!
//! Designed to be either linked directly into host firmware (e.g. `fstart`)
//! or wrapped in a standalone coreboot payload (`crabios-coreboot`), sharing
//! `crabefi-drivers` via its pluggable [`crabefi_drivers::dma::PageAllocator`].
//!
//! Initialization is staged and typestate-checked: start at [`Platform`],
//! register the serial console ([`ConsoleReady`]), purely plan the whole
//! boot ([`BootPlan`]), then install it ([`Installed`]) and
//! [`Installed::boot`]. Fallible stages return typed errors
//! ([`ConsoleError`], [`ConfigError`], [`InstallError`]); crabios never
//! halts on the embedder's behalf.
//!
//! The public surface is deliberately just these stage types plus the
//! platform boundary types re-exported below (and [`halt_forever`],
//! [`MAX_PLATFORM_REGIONS`]): internal modules are `pub(crate)` so external
//! code cannot bypass the staged initialization by calling e.g.
//! `allocator::init` or `cpu::init` directly.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(target_arch = "x86_64", feature(abi_x86_interrupt))]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub(crate) mod allocator;
pub(crate) mod bios;
pub(crate) mod boot;
pub(crate) mod bregs;
#[cfg_attr(target_arch = "x86", path = "cpu32.rs")]
pub(crate) mod cpu;
pub(crate) mod dispatch;
mod gdt;
pub(crate) mod init;
#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
pub(crate) mod linux_boot;
pub(crate) mod platform;
pub(crate) mod shim16;

pub use bios::e820::{E820Error, MAX_PLATFORM_REGIONS};
pub use boot::BootMenu;
pub use cpu::halt_forever;
pub use init::{
    BootPlan, Config, ConfigError, ConsoleError, ConsoleReady, InstallError, Installed,
    MAX_FIRMWARE_REGIONS, Platform, TimeSource,
};
pub use platform::{
    BlockDevice, BlockDeviceInfo, BlockError, Console, ConsoleInput, DebugOutput, EcamReadWidth,
    FramebufferConfig, Key, KeyState, LegacyRegion, MemoryRegion as BiosMemoryRegion, MemoryType,
    MmioInitPolicy, PciEcamRegion, PhysRange, ResetHandler, SerialConfig, Timer,
};
pub use shim16::InstallError as ShimInstallError;

/// Check whether `[addr, addr + len)` is non-null and fits in `0..=max_addr`.
pub(crate) fn phys_range_fits_within(addr: u64, len: u64, max_addr: u64) -> bool {
    addr != 0
        && len != 0
        && addr
            .checked_add(len - 1)
            .is_some_and(|last| last <= max_addr)
}

/// Check whether `[addr, addr + len)` is non-null and addressable by this CPU.
pub(crate) fn phys_range_fits(addr: u64, len: u64) -> bool {
    phys_range_fits_within(addr, len, usize::MAX as u64)
}

/// Convert a physical address range to a raw pointer if it fits in the
/// current architecture's address space.
pub(crate) fn phys_range_to_ptr(addr: u64, len: usize) -> Option<*const u8> {
    phys_range_fits(addr, len as u64).then_some(addr as *const u8)
}
