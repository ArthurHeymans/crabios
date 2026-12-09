//! `INT 10h` Video Services: 80x25 text console (VGA `0xB8000` and linear
//! framebuffer), VESA VBE 2.0 (`AX=4F00h..4F03h`), and serial mirroring of
//! teletype/string output.

use crabefi_drivers::drivers::serial;
use zerocopy::IntoBytes;
use zerocopy::little_endian::{U16, U32};

use crate::bios::display::{self, ScrollDir, VbeInfoHeader, Window};
use crate::bregs::Bregs;
use crate::shim16::FSEG_SEG;

/// F-segment offsets of the static VBE strings and mode list.
static VBE_DATA: spin::Once<crate::shim16::FsegData> = spin::Once::new();

pub fn set_fseg_data(data: crate::shim16::FsegData) {
    VBE_DATA.call_once(|| data);
}

fn mirror(ch: u8) {
    serial::write_byte(ch);
}

pub fn handle(regs: &mut Bregs) {
    match regs.ah() {
        // AH=00h: Set video mode (only 80x25 text modes are available).
        0x00 => {
            if !display::set_video_mode(regs.al()) {
                log::debug!("INT 10h: video mode {:#04x} not supported", regs.al());
            }
            // AL = CRT mode byte (traditional return for text modes).
            regs.set_al(0x30);
        }
        // AH=01h: Set cursor shape (CH=start, CL=end).
        0x01 => display::set_cursor_shape(regs.cx()),
        // AH=02h: Set cursor position (DH=row, DL=col). Only page 0 exists.
        // Moving down a row ends the line on the serial mirror.
        0x02 => {
            if regs.bh() == 0 {
                let (row, _) = display::cursor_pos();
                display::set_cursor_pos(regs.dh(), regs.dl());
                if regs.dh() > row {
                    mirror(b'\r');
                    mirror(b'\n');
                }
            }
        }
        // AH=03h: Get cursor position and shape.
        0x03 => {
            let (row, col) = display::cursor_pos();
            regs.set_cx(display::cursor_shape());
            regs.set_dh(row);
            regs.set_dl(col);
        }
        // AH=05h: Select active page (only page 0).
        0x05 => {}
        // AH=06h/07h: Scroll window up/down (AL=lines, 0=clear; BH=attribute;
        // CH,CL=top-left; DH,DL=bottom-right).
        0x06 | 0x07 => {
            if let Some(win) = Window::clamp(regs.ch(), regs.cl(), regs.dh(), regs.dl()) {
                display::scroll(
                    win,
                    regs.al(),
                    regs.bh(),
                    if regs.ah() == 0x06 {
                        ScrollDir::Up
                    } else {
                        ScrollDir::Down
                    },
                );
            }
        }
        // AH=08h: Read character and attribute at cursor.
        0x08 => regs.set_ax(display::read_cell_at_cursor()),
        // AH=09h/0Ah: Write character (with/without attribute) CX times at
        // the cursor. Single characters (how bootloaders print coloured
        // text) are mirrored to serial; repeated fills are not.
        0x09 | 0x0A => {
            let attr = (regs.ah() == 0x09).then(|| regs.bl());
            display::write_char_at_cursor(regs.al(), attr, regs.cx());
            if regs.cx() == 1 && regs.al() >= 0x20 {
                mirror(regs.al());
            }
        }
        // AH=0Eh: Teletype output.
        0x0E => {
            display::teletype(regs.al());
            mirror(regs.al());
        }
        // AH=0Fh: Get current video mode.
        0x0F => {
            regs.set_al(display::video_mode());
            regs.set_ah(display::COLS as u8);
            regs.set_bh(0);
        }
        // AH=12h BL=10h: EGA/VGA information (colour, 256 KiB).
        0x12 if regs.bl() == 0x10 => {
            regs.set_bx(0x0003);
            regs.set_cx(0x0009);
        }
        // AH=13h: Write string at ES:BP (CX chars) to DH,DL.
        // AL bit 0: update cursor; bit 1: string holds (char, attr) pairs.
        0x13 => write_string(regs),
        // AH=1Ah AL=00h: Display combination code (VGA colour).
        0x1A if regs.al() == 0x00 => {
            regs.set_al(0x1A);
            regs.set_bx(0x0008);
        }
        0x4F => handle_vbe(regs),
        other => log::debug!("INT 10h unhandled AH={:#04x}", other),
    }
}

fn write_string(regs: &mut Bregs) {
    if regs.bh() != 0 {
        return;
    }
    let mode = regs.al();
    let with_attrs = mode & 0x02 != 0;
    let len = regs.cx() as usize * if with_attrs { 2 } else { 1 };
    let src = Bregs::far_to_phys(regs.es, regs.bp());
    // SAFETY: the caller passed a string of `len` bytes at ES:BP.
    let bytes = unsafe { core::slice::from_raw_parts(src as *const u8, len) };
    let default_attr = regs.bl();
    let chars = (0..regs.cx() as usize).map(|i| {
        if with_attrs {
            let ch = bytes.get(2 * i).copied().unwrap_or(b' ');
            let attr = bytes.get(2 * i + 1).copied().unwrap_or(default_attr);
            (ch, attr)
        } else {
            (bytes.get(i).copied().unwrap_or(b' '), default_attr)
        }
    });
    display::write_string(regs.dh(), regs.dl(), chars.clone(), mode & 0x01 != 0);
    for (ch, _) in chars {
        mirror(ch);
    }
}

fn far_fseg(off: u16) -> U32 {
    U32::new(((FSEG_SEG as u32) << 16) | off as u32)
}

fn handle_vbe(regs: &mut Bregs) {
    match regs.al() {
        // AX=4F00h: Get VBE controller information.
        0x00 => {
            let Some(fb) = display::framebuffer() else {
                regs.set_ax(0x014F);
                return;
            };
            let data = VBE_DATA.get().copied().unwrap_or_default();
            let dst = Bregs::far_to_phys(regs.es, regs.di());
            // SAFETY: the caller supplied a VbeInfoBlock at ES:DI.
            let vbe2 = unsafe { core::ptr::read_unaligned(dst as *const [u8; 4]) } == *b"VBE2";
            let oem = far_fseg(data.vbe_oem_string);
            let hdr = VbeInfoHeader {
                signature: *b"VESA",
                version: U16::new(0x0200),
                oem_string: oem,
                capabilities: U32::new(0),
                video_modes: far_fseg(data.vbe_mode_list),
                total_memory_64k: U16::new((fb.size() / 65536).clamp(1, 0xFFFF) as u16),
                oem_software_rev: U16::new(0x0100),
                oem_vendor_name: oem,
                oem_product_name: oem,
                oem_product_rev: oem,
            };
            // VBE 1.x callers provide 256 bytes and only know the first 20.
            let (size, header) = if vbe2 {
                (512, hdr.as_bytes())
            } else {
                (256, hdr.as_bytes().get(..20).unwrap_or_default())
            };
            // SAFETY: `size` bytes at ES:DI belong to the caller's buffer.
            unsafe {
                core::ptr::write_bytes(dst as *mut u8, 0, size);
                core::ptr::copy_nonoverlapping(header.as_ptr(), dst as *mut u8, header.len());
            }
            regs.set_ax(0x004F);
        }
        // AX=4F01h: Get VBE mode information.
        0x01 => {
            let Some(info) = display::build_vbe_mode_info(regs.cx()) else {
                regs.set_ax(0x014F);
                return;
            };
            let dst = Bregs::far_to_phys(regs.es, regs.di());
            let bytes = info.as_bytes();
            // SAFETY: the caller supplied a 256-byte ModeInfoBlock at ES:DI.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
            }
            regs.set_ax(0x004F);
        }
        // AX=4F02h: Set VBE mode.
        0x02 => {
            let ok = display::set_vbe_mode(regs.bx());
            regs.set_ax(if ok { 0x004F } else { 0x014F });
        }
        // AX=4F03h: Get current VBE mode.
        0x03 => {
            regs.set_bx(display::vbe_mode());
            regs.set_ax(0x004F);
        }
        _ => regs.set_ax(0x014F),
    }
}
