//! `INT 10h` Video Services:
//! - Legacy VGA text mode (`0xB8000` + BDA/CRTC cursor)
//! - Linear framebuffer console (`FramebufferConfig`)
//! - VESA VBE 2.0 (`AX=4F00h/4F01h/4F02h/4F03h`)
//! - Serial console mirror (`COM1`)

use crabefi_drivers::arch::x86_64::io;
use zerocopy::IntoBytes;
use zerocopy::little_endian::{U16, U32};

use crate::bios::display::{self, VBE_LFB_MODE, VbeInfoHeader};
use crate::bregs::Bregs;

/// Direct, panic-free COM1 (0x3F8) byte write for INT 10h serial mirroring.
fn com1_write_byte(ch: u8) {
    // SAFETY: Standard x86 COM1 UART I/O ports (0x3F8 data, 0x3FD LSR).
    unsafe {
        for _ in 0..100_000u32 {
            if (io::inb(0x3FD) & 0x20) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        io::outb(0x3F8, ch);
    }
}

pub fn handle(regs: &mut Bregs) {
    // Handle VESA VBE (`AH=4Fh`) first.
    if regs.ah() == 0x4F {
        handle_vbe(regs);
        return;
    }

    match regs.ah() {
        // AH=00h: Set video mode
        0x00 => {
            display::set_video_mode(regs.al());
            regs.clear_cf();
        }
        // AH=02h: Set cursor position (DH=row, DL=col)
        0x02 => {
            display::set_cursor_pos(regs.dh(), regs.dl());
            regs.clear_cf();
        }
        // AH=03h: Get cursor position and shape
        0x03 => {
            let (row, col) = display::cursor_pos();
            regs.set_cx(0x0607);
            regs.set_dh(row);
            regs.set_dl(col);
            regs.clear_cf();
        }
        // AH=06h: Scroll window up / clear
        0x06 => {
            display::scroll_up(regs.al(), regs.bh());
            regs.clear_cf();
        }
        // AH=07h: Scroll window down (basic clear when AL=0)
        0x07 => {
            if regs.al() == 0 {
                display::scroll_up(0, regs.bh());
            }
            regs.clear_cf();
        }
        // AH=09h: Write character and attribute at cursor
        0x09 => {
            display::write_char_at_cursor(regs.al(), Some(regs.bl()), regs.cx());
            regs.clear_cf();
        }
        // AH=0Ah: Write character only at cursor
        0x0A => {
            display::write_char_at_cursor(regs.al(), None, regs.cx());
            regs.clear_cf();
        }
        // AH=0Eh: Teletype output — writes to VGA 0xB8000, linear framebuffer, and COM1
        0x0E => {
            let ch = regs.al();
            display::teletype(ch);
            com1_write_byte(ch);
            regs.clear_cf();
        }
        // AH=0Fh: Get current video mode
        0x0F => {
            regs.set_al(display::video_mode());
            regs.set_ah(80);
            regs.ebx &= !0xFF00; // Active page 0
            regs.clear_cf();
        }
        // AH=13h: Write string (ES:BP, CX=len, DH=row, DL=col)
        0x13 => {
            let len = regs.cx() as usize;
            let src_phys = Bregs::far_to_phys(regs.es, regs.ebp as u16);
            display::set_cursor_pos(regs.dh(), regs.dl());
            // SAFETY: Caller passed string of `len` bytes at ES:BP.
            let slice = unsafe { core::slice::from_raw_parts(src_phys as *const u8, len) };
            for &ch in slice {
                display::teletype(ch);
                com1_write_byte(ch);
            }
            regs.clear_cf();
        }
        _ => {
            regs.clear_cf();
        }
    }
}

fn handle_vbe(regs: &mut Bregs) {
    match regs.al() {
        // AX=4F00h: Get VBE Controller Information
        0x00 => {
            let Some(fb) = display::framebuffer() else {
                regs.set_ax(0x014F); // Function call failed (no LFB)
                return;
            };
            let dst_phys = Bregs::far_to_phys(regs.es, regs.di());
            let total_64k = (fb.size() / 65536).clamp(1, u16::MAX as u64) as u16;
            // Place mode list inside the caller's 512-byte buffer at offset +64.
            let mode_list_off = regs.di().wrapping_add(64);
            let hdr = VbeInfoHeader {
                signature: *b"VESA",
                version: U16::new(0x0200),
                oem_str_off: U16::new(0),
                oem_str_seg: U16::new(0),
                capabilities: U32::new(0),
                video_mode_off: U16::new(mode_list_off),
                video_mode_seg: U16::new(regs.es),
                total_memory_64k: U16::new(total_64k),
            };
            // SAFETY: Caller supplied a 512-byte VbeInfoBlock buffer at ES:DI.
            unsafe {
                core::ptr::write_bytes(dst_phys as *mut u8, 0, 512);
                let bytes = hdr.as_bytes();
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_phys as *mut u8, bytes.len());
                // Mode list: [VBE_LFB_MODE, 0xFFFF]
                let list_ptr = (dst_phys + 64) as *mut u16;
                core::ptr::write_unaligned(list_ptr, VBE_LFB_MODE);
                core::ptr::write_unaligned(list_ptr.add(1), 0xFFFF);
            }
            regs.set_ax(0x004F);
        }
        // AX=4F01h: Get VBE Mode Information
        0x01 => {
            let Some(info) = display::build_vbe_mode_info(regs.cx()) else {
                regs.set_ax(0x014F);
                return;
            };
            let dst_phys = Bregs::far_to_phys(regs.es, regs.di());
            let bytes = info.as_bytes();
            // SAFETY: Caller supplied a 256-byte ModeInfoBlock at ES:DI.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_phys as *mut u8, bytes.len());
            }
            regs.set_ax(0x004F);
        }
        // AX=4F02h: Set VBE Mode
        0x02 => {
            if display::set_vbe_mode(regs.bx()) {
                regs.set_ax(0x004F);
            } else {
                regs.set_ax(0x014F);
            }
        }
        // AX=4F03h: Get Current VBE Mode
        0x03 => {
            regs.set_bx(display::vbe_mode());
            regs.set_ax(0x004F);
        }
        _ => {
            regs.set_ax(0x014F);
        }
    }
}
