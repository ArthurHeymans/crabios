//! `INT 1Ah` Time-of-Day / RTC Services.

use crate::bregs::Bregs;

const BDA_TICKS_PHYS: u64 = 0x0000_046C;

pub fn handle(regs: &mut Bregs) {
    match regs.ah() {
        // AH=00h: Get system timer ticks
        0x00 => {
            // SAFETY: BDA tick counter at 0x0040:0x006C.
            let ticks = unsafe { core::ptr::read_volatile(BDA_TICKS_PHYS as *const u32) };
            regs.set_cx((ticks >> 16) as u16);
            regs.set_dx(ticks as u16);
            regs.set_al(0);
            regs.clear_cf();
        }
        // AH=01h: Set system timer ticks
        0x01 => {
            let ticks = ((regs.cx() as u32) << 16) | (regs.dx() as u32);
            // SAFETY: BDA tick counter at 0x0040:0x006C.
            unsafe { core::ptr::write_volatile(BDA_TICKS_PHYS as *mut u32, ticks) };
            regs.clear_cf();
        }
        _ => {
            regs.set_cf();
        }
    }
}
