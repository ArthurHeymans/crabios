//! Installer and interface for the 16-bit real-mode BIOS shim (`shim16.S`).

use crate::bregs::Bregs;

/// Physical base address of the F-segment BIOS ROM area (`0xF000:0x0000`).
pub const FSEG_BASE: u64 = 0x000F_0000;
pub const FSEG_SEG: u16 = 0xF000;

/// Physical address of the 4 KiB BIOS scratch area (`0x9E00:0x0000`, holds `Bregs`).
pub const BREGS_PHYS: u64 = 0x0009_E000;

/// Dedicated 64 KiB 64-bit stack used during BIOS interrupt dispatch.
#[repr(C, align(16))]
struct DispatchStack([u8; 64 * 1024]);

static mut DISPATCH_STACK: DispatchStack = DispatchStack([0; 64 * 1024]);

/// Raw 16-bit shim binary assembled by `build.rs` from `src/shim16.S`.
static SHIM16_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shim16.bin"));

/// Header at offset 0 of `shim16.bin` (physical `0xF0000`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShimHeader {
    pub cr3: u64,
    pub dispatch_fn: u64,
    pub stack_top: u64,
    pub entry_int08: u16,
    pub entry_int10: u16,
    pub entry_int11: u16,
    pub entry_int12: u16,
    pub entry_int13: u16,
    pub entry_int15: u16,
    pub entry_int16: u16,
    pub entry_int19: u16,
    pub entry_int1a: u16,
    pub entry_iret: u16,
    pub boot_16_entry: u16,
    pub reserved: u16,
}

/// Enable read/write RAM access to the F-segment (`0xF0000–0xFFFFF`) on
/// QEMU Q35 / i440FX chipsets via PAM0 if needed.
fn unlock_fseg_pam() {
    use crabefi_drivers::drivers::pci::{self, PciAddress};

    let host_bridge = PciAddress::new(0, 0, 0, 0);
    let vendor = pci::read_config_u16(host_bridge, 0x00);
    let device = pci::read_config_u16(host_bridge, 0x02);
    // Intel Q35 (8086:29C0) has PAM0 at 0x90; i440FX (8086:1237) has PAM0 at 0x59.
    if vendor == 0x8086 && device == 0x29C0 {
        let pam0 = pci::read_config_u8(host_bridge, 0x90);
        pci::write_config_u8(host_bridge, 0x90, pam0 | 0x30);
    } else if vendor == 0x8086 && device == 0x1237 {
        let pam0 = pci::read_config_u8(host_bridge, 0x59);
        pci::write_config_u8(host_bridge, 0x59, pam0 | 0x30);
    }
}

/// Install the 16-bit BIOS shim into `0xF0000`, patch its runtime pointers,
/// and return a copy of its header (containing all interrupt entry offsets).
pub fn install(pml4_phys: u64, dispatch_fn: extern "C" fn(u32, &mut Bregs)) -> ShimHeader {
    assert!(
        SHIM16_BIN.len() <= 0xE000,
        "shim16 binary ({} bytes) exceeds F-segment budget",
        SHIM16_BIN.len()
    );
    assert!(
        pml4_phys < u32::MAX as u64,
        "PML4 must reside below 4 GiB for 16->64 trampoline"
    );

    unlock_fseg_pam();

    // SAFETY: 0xF0000 is identity-mapped writable F-segment shadow RAM.
    unsafe {
        core::ptr::copy_nonoverlapping(
            SHIM16_BIN.as_ptr(),
            FSEG_BASE as *mut u8,
            SHIM16_BIN.len(),
        );

        let stack_top = (&raw mut DISPATCH_STACK as *mut u8)
            .add(core::mem::size_of::<DispatchStack>()) as u64;

        let hdr = FSEG_BASE as *mut ShimHeader;
        (*hdr).cr3 = pml4_phys;
        (*hdr).dispatch_fn = dispatch_fn as *const () as u64;
        (*hdr).stack_top = stack_top;

        // Zero Bregs scratch page at 0x9E000.
        core::ptr::write_bytes(BREGS_PHYS as *mut u8, 0, 4096);

        core::ptr::read(hdr)
    }
}

/// Transition from 64-bit Long Mode to 16-bit Real Mode and jump to
/// `0x0000:0x7C00` with `DL = boot_drive`.
pub fn jump_to_mbr(boot_drive: u8) -> ! {
    // SAFETY: `shim16` was installed at `FSEG_BASE` with a valid `boot_16_entry`.
    unsafe {
        let hdr = &*(FSEG_BASE as *const ShimHeader);
        let entry_phys = FSEG_BASE + hdr.boot_16_entry as u64;
        let entry: extern "C" fn(u8) -> ! = core::mem::transmute(entry_phys);
        entry(boot_drive)
    }
}
