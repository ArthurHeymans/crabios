//! Legacy BIOS data structures (IVT, BDA, EBDA) and interrupt handlers.

pub mod display;
pub mod e820;
mod font;
pub mod int09;
pub mod int10;
pub mod int13;
pub mod int15;
pub mod int16;
pub mod int19;
pub mod int1a;
pub mod kbd;
pub mod pic;

use crate::shim16::{FSEG_SEG, ShimHeader};

/// Physical address of the real-mode Interrupt Vector Table (`0x0000:0x0000`).
const IVT_PHYS: u64 = 0x0000_0000;
/// Physical address of the BIOS Data Area (`0x0040:0x0000`).
const BDA_PHYS: u64 = 0x0000_0400;
/// Extended BIOS Data Area (1 KiB at the top of conventional memory).
pub const EBDA_PHYS: u64 = 0x0009_FC00;
const EBDA_SEG: u16 = (EBDA_PHYS >> 4) as u16;
/// Conventional memory reported by `INT 12h` (everything below the EBDA).
const BASE_MEMORY_KIB: u16 = (EBDA_PHYS / 1024) as u16;

fn bda_write8(off: u64, v: u8) {
    // SAFETY: the BDA (0x400..0x500) is identity-mapped low RAM owned by the BIOS.
    unsafe { core::ptr::write_volatile((BDA_PHYS + off) as *mut u8, v) }
}

fn bda_write16(off: u64, v: u16) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((BDA_PHYS + off) as *mut u16, v) }
}

/// Write one real-mode IVT entry `(seg, off)` for interrupt `vector`.
fn set_ivt_entry(vector: u8, seg: u16, off: u16) {
    let addr = IVT_PHYS + (vector as u64) * 4;
    // SAFETY: `0x0000..0x0400` is the x86 real-mode IVT in identity-mapped RAM.
    unsafe {
        core::ptr::write_volatile(addr as *mut u16, off);
        core::ptr::write_volatile((addr + 2) as *mut u16, seg);
    }
}

/// Initialize the BDA (`0x400`) and EBDA. Must run before anything else
/// stores state in the BDA (display cursor, keyboard buffer).
pub fn init_bda(com_port: Option<u16>) {
    // SAFETY: low memory 0x400..0x500 and the EBDA are RAM owned by the BIOS.
    unsafe {
        core::ptr::write_bytes(BDA_PHYS as *mut u8, 0, 256);
        core::ptr::write_bytes(EBDA_PHYS as *mut u8, 0, 1024);
        // EBDA size in KiB at EBDA + 0x00.
        core::ptr::write_volatile(EBDA_PHYS as *mut u16, 1);
    }

    let serial_ports = match com_port {
        Some(port) => {
            bda_write16(0x00, port);
            1u16
        }
        None => 0,
    };
    bda_write16(0x0E, EBDA_SEG);
    // Equipment list: serial port count, 80x25 colour video, FPU, no floppy.
    bda_write16(0x10, (serial_ports << 9) | 0x0020 | 0x0002);
    bda_write16(0x13, BASE_MEMORY_KIB);
    kbd::init(&mut kbd::PhysSeg40);
}

/// Record the number of fixed disks (`0x40:0x75`).
pub fn set_hard_disk_count(count: u8) {
    bda_write8(0x75, count);
}

/// Point the IVT at the installed shim.
pub fn install_ivt(hdr: &ShimHeader) {
    for vec in 0u8..=255 {
        set_ivt_entry(vec, FSEG_SEG, hdr.entry_iret);
    }

    // Hardware IRQs (after `pic::init` maps them to 08h..0Fh / 70h..77h).
    for irq in 2..=6 {
        set_ivt_entry(pic::MASTER_BASE + irq, FSEG_SEG, hdr.entry_irq_master);
    }
    set_ivt_entry(pic::MASTER_BASE + 7, FSEG_SEG, hdr.entry_irq7);
    for irq in 0..=6 {
        set_ivt_entry(pic::SLAVE_BASE + irq, FSEG_SEG, hdr.entry_irq_slave);
    }
    set_ivt_entry(pic::SLAVE_BASE + 7, FSEG_SEG, hdr.entry_irq15);

    set_ivt_entry(0x08, FSEG_SEG, hdr.entry_int08);
    set_ivt_entry(0x09, FSEG_SEG, hdr.entry_int09);
    set_ivt_entry(0x10, FSEG_SEG, hdr.entry_int10);
    set_ivt_entry(0x11, FSEG_SEG, hdr.entry_int11);
    set_ivt_entry(0x12, FSEG_SEG, hdr.entry_int12);
    set_ivt_entry(0x13, FSEG_SEG, hdr.entry_int13);
    set_ivt_entry(0x15, FSEG_SEG, hdr.entry_int15);
    set_ivt_entry(0x16, FSEG_SEG, hdr.entry_int16);
    set_ivt_entry(0x19, FSEG_SEG, hdr.entry_int19);
    set_ivt_entry(0x1A, FSEG_SEG, hdr.entry_int1a);
}
