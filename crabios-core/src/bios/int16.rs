//! `INT 16h` Keyboard Services backed by `crabefi-drivers::drivers::keyboard_common`
//! and serial console input.

use crabefi_drivers::drivers::{keyboard_common, serial};
use crabefi_drivers::exec;

use crate::bregs::Bregs;

fn poll_key() -> Option<u16> {
    exec::poll_background();
    if let Some((scancode, unicode_char)) = keyboard_common::try_read_key() {
        let ascii = if unicode_char <= 0x7F {
            unicode_char as u8
        } else {
            0
        };
        return Some((scancode << 8) | (ascii as u16));
    }
    if let Some(byte) = serial::try_read() {
        return Some(byte as u16);
    }
    None
}

pub fn handle(regs: &mut Bregs) {
    match regs.ah() {
        // AH=00h / 10h: Blocking read keystroke
        0x00 | 0x10 => loop {
            if let Some(ax) = poll_key() {
                regs.set_ax(ax);
                regs.clear_cf();
                return;
            }
            core::hint::spin_loop();
        },
        // AH=01h / 11h: Check for keystroke (non-blocking)
        0x01 | 0x11 => {
            exec::poll_background();
            if keyboard_common::is_pending() || serial::has_input() {
                regs.clear_zf();
            } else {
                regs.set_zf();
            }
            regs.clear_cf();
        }
        // AH=02h / 12h: Get shift flags
        0x02 | 0x12 => {
            regs.set_ax(0);
            regs.clear_cf();
        }
        _ => {
            regs.clear_cf();
        }
    }
}
