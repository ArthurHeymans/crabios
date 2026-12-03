//! `INT 10h` Video Services (serial-backed teletype console + basic BDA video state).

use crabefi_drivers::drivers::serial;

use crate::bregs::Bregs;

pub fn handle(regs: &mut Bregs) {
    match regs.ah() {
        // AH=00h: Set video mode
        0x00 => {
            regs.clear_cf();
        }
        // AH=02h: Set cursor position
        0x02 => {
            regs.clear_cf();
        }
        // AH=03h: Get cursor position and shape
        0x03 => {
            regs.set_cx(0x0607);
            regs.set_dx(0x0000);
            regs.clear_cf();
        }
        // AH=06h / 07h: Scroll window up/down
        0x06 | 0x07 => {
            regs.clear_cf();
        }
        // AH=0Eh: Teletype output — forward to COM1 serial console!
        0x0E => {
            let ch = regs.al();
            serial::write_byte(ch);
            regs.clear_cf();
        }
        // AH=0Fh: Get current video mode (80x25 text, mode 3, page 0)
        0x0F => {
            regs.set_al(0x03);
            regs.set_ah(80);
            regs.ebx &= !0xFF00;
            regs.clear_cf();
        }
        _ => {
            regs.clear_cf();
        }
    }
}
