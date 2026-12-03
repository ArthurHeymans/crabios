//! Legacy BIOS data structures (IVT, BDA, EBDA) and interrupt handlers.

pub mod display;
pub mod e820;
pub mod int10;
pub mod int13;
pub mod int15;
pub mod int16;
pub mod int19;
pub mod int1a;

use crate::shim16::{FSEG_SEG, ShimHeader};

/// Physical address of the Real-Mode Interrupt Vector Table (`0x0000:0x0000`).
const IVT_PHYS: u64 = 0x0000_0000;
/// Physical address of the BIOS Data Area (`0x0040:0x0000`).
const BDA_PHYS: u64 = 0x0000_0400;
/// Physical address of the Extended BIOS Data Area (`0x9FC0:0x0000`).
const EBDA_PHYS: u64 = 0x0009_FC00;
const EBDA_SEG: u16 = 0x9FC0;

/// Write one real-mode IVT entry `(seg, off)` for interrupt `vector`.
fn set_ivt_entry(vector: u8, seg: u16, off: u16) {
    let addr = IVT_PHYS + (vector as u64) * 4;
    // SAFETY: `0x0000..0x0400` is the x86 real-mode IVT in identity-mapped RAM.
    unsafe {
        core::ptr::write_volatile(addr as *mut u16, off);
        core::ptr::write_volatile((addr + 2) as *mut u16, seg);
    }
}

/// Initialize the IVT (`0x0000`), BDA (`0x0400`), and EBDA (`0x9FC00`).
pub fn init_ivt_and_bda(hdr: &ShimHeader, num_hard_disks: u8) {
    // SAFETY: Low memory 0x0000..0x0500 and 0x9FC00..0xA0000 are writable RAM.
    unsafe {
        // Point all 256 vectors to default `iret` first.
        for vec in 0u8..=255 {
            set_ivt_entry(vec, FSEG_SEG, hdr.entry_iret);
        }

        // Install active BIOS handlers.
        set_ivt_entry(0x08, FSEG_SEG, hdr.entry_int08);
        set_ivt_entry(0x10, FSEG_SEG, hdr.entry_int10);
        set_ivt_entry(0x11, FSEG_SEG, hdr.entry_int11);
        set_ivt_entry(0x12, FSEG_SEG, hdr.entry_int12);
        set_ivt_entry(0x13, FSEG_SEG, hdr.entry_int13);
        set_ivt_entry(0x15, FSEG_SEG, hdr.entry_int15);
        set_ivt_entry(0x16, FSEG_SEG, hdr.entry_int16);
        set_ivt_entry(0x19, FSEG_SEG, hdr.entry_int19);
        set_ivt_entry(0x1A, FSEG_SEG, hdr.entry_int1a);

        // Zero BDA (256 bytes at 0x400) and EBDA (1 KiB at 0x9FC00).
        core::ptr::write_bytes(BDA_PHYS as *mut u8, 0, 256);
        core::ptr::write_bytes(EBDA_PHYS as *mut u8, 0, 1024);

        // Populate essential BDA fields:
        // +0x00: COM1 base port (0x3F8)
        core::ptr::write_volatile((BDA_PHYS + 0x00) as *mut u16, 0x03F8);
        // +0x0E: EBDA segment (0x9FC0)
        core::ptr::write_volatile((BDA_PHYS + 0x0E) as *mut u16, EBDA_SEG);
        // +0x10: Equipment list (1 serial port, 80x25 color video, FPU)
        core::ptr::write_volatile((BDA_PHYS + 0x10) as *mut u16, 0x0222);
        // +0x13: Conventional memory size in KiB (632 KiB = up to 0x9E000)
        core::ptr::write_volatile((BDA_PHYS + 0x13) as *mut u16, 632);
        // +0x49: Video mode (0x03 = 80x25 color text)
        core::ptr::write_volatile((BDA_PHYS + 0x49) as *mut u8, 0x03);
        // +0x4A: Screen columns (80)
        core::ptr::write_volatile((BDA_PHYS + 0x4A) as *mut u16, 80);
        // +0x75: Number of fixed hard disk drives
        core::ptr::write_volatile((BDA_PHYS + 0x75) as *mut u8, num_hard_disks);
        // +0x84: Screen rows - 1 (24)
        core::ptr::write_volatile((BDA_PHYS + 0x84) as *mut u8, 24);

        // EBDA size in KiB at EBDA + 0x00 (1 KiB)
        core::ptr::write_volatile(EBDA_PHYS as *mut u16, 1);
    }
}
