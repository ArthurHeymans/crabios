//! `INT 09h` (IRQ1) keyboard interrupt: move keys from the keyboard drivers
//! into the BDA buffer so programs that read it directly see them, then
//! acknowledge the master PIC.

use crate::bios::{kbd, pic};

pub fn handle() {
    kbd::poll_devices();
    pic::eoi_master();
}
