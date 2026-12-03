//! `INT 16h` Keyboard Services backed by the BDA keyboard buffer, which is
//! fed from the `crabefi-drivers` PS/2 + USB HID keyboards and the serial
//! console (see [`super::kbd`]).

use crate::bios::kbd::{self, PhysSeg40};
use crate::bregs::Bregs;

const BDA_SHIFT_FLAGS: u64 = 0x417;

pub fn handle(regs: &mut Bregs) {
    let mut seg = PhysSeg40;
    match regs.ah() {
        // AH=00h / 10h: Read keystroke. If none is pending, yield to
        // real-mode interrupts (timer ticks keep counting) and retry.
        0x00 | 0x10 => {
            kbd::poll_devices();
            match kbd::pop(&mut seg) {
                Some(key) => regs.set_ax(key),
                None => regs.request_resume(),
            }
        }
        // AH=01h / 11h: Check for keystroke; ZF=0 and AX=key if one is pending.
        0x01 | 0x11 => {
            kbd::poll_devices();
            match kbd::peek(&seg) {
                Some(key) => {
                    regs.set_ax(key);
                    regs.clear_zf();
                }
                None => regs.set_zf(),
            }
        }
        // AH=02h / 12h: Shift flags.
        0x02 | 0x12 => {
            let (flags, ext) = kbd::shift_flags();
            // SAFETY: BDA shift flag bytes at 0x417/0x418.
            unsafe {
                core::ptr::write_volatile(BDA_SHIFT_FLAGS as *mut u8, flags);
                core::ptr::write_volatile((BDA_SHIFT_FLAGS + 1) as *mut u8, ext);
            }
            regs.set_al(flags);
            if regs.ah() == 0x12 {
                regs.set_ah(ext);
            }
        }
        // AH=05h: Store keystroke CX in the buffer; AL=1 if it is full.
        0x05 => {
            let stored = kbd::push(&mut seg, regs.cx());
            regs.set_al(if stored { 0 } else { 1 });
        }
        // AH=09h: Keyboard functionality (AH=10h..12h supported).
        0x09 => regs.set_al(0x20),
        // AH=03h (typematic rate) has no effect on these keyboards.
        0x03 => {}
        other => log::debug!("INT 16h unhandled AH={:#04x}", other),
    }
}
