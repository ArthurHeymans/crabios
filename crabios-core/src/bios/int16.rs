//! `INT 16h` Keyboard Services backed by COM1 serial and `crabefi-drivers`
//! PS/2 + USB HID keyboard drivers.

use crabefi_drivers::arch::x86_64::io;

use crate::bregs::Bregs;

/// Direct, panic-free COM1 receive check (LSR bit 0).
fn com1_has_input() -> bool {
    // SAFETY: Standard x86 COM1 LSR port 0x3FD.
    unsafe { (io::inb(0x3FD) & 0x01) != 0 }
}

/// Direct, panic-free COM1 byte read.
fn com1_try_read() -> Option<u8> {
    if com1_has_input() {
        // SAFETY: Standard x86 COM1 RBR port 0x3F8.
        Some(unsafe { io::inb(0x3F8) })
    } else {
        None
    }
}

/// Non-inlined bridge into `crabefi-drivers` keyboard/USB pollers.
#[inline(never)]
#[unsafe(no_mangle)]
fn crabios_driver_poll_key() -> Option<u16> {
    crabefi_drivers::exec::poll_background();
    if let Some((scancode, unicode_char)) =
        crabefi_drivers::drivers::keyboard_common::try_read_key()
    {
        let ascii = if unicode_char <= 0x7F {
            unicode_char as u8
        } else {
            0
        };
        return Some((scancode << 8) | (ascii as u16));
    }
    None
}

#[inline(never)]
#[unsafe(no_mangle)]
fn crabios_driver_has_key() -> bool {
    crabefi_drivers::exec::poll_background();
    crabefi_drivers::drivers::keyboard_common::is_pending()
}

fn poll_key() -> Option<u16> {
    if let Some(ax) = crabios_driver_poll_key() {
        return Some(ax);
    }
    com1_try_read().map(|b| b as u16)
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
            if crabios_driver_has_key() || com1_has_input() {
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
