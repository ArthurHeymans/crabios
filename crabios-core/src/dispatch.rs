//! 64-bit BIOS interrupt dispatcher invoked by the 16-bit shim trampoline.

use crate::bios::{int1a, int10, int13, int15, int16, int19};
use crate::bregs::Bregs;

/// Entry point called by `shim16.S` in 64-bit Long Mode.
pub extern "C" fn crabios_dispatch(vector: u32, regs: &mut Bregs) {
    match vector {
        0x10 => int10::handle(regs),
        0x13 => int13::handle(regs),
        0x15 => int15::handle(regs),
        0x16 => int16::handle(regs),
        0x19 => int19::boot_first_disk(),
        0x1A => int1a::handle(regs),
        other => {
            log::debug!("Unhandled BIOS INT {:#04x} AX={:#06x}", other, regs.ax());
            regs.set_cf();
        }
    }
}
