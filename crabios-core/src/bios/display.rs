//! Display backend supporting:
//! - Legacy 80x25 VGA text mode (`0xB8000` + BDA cursor + CRTC `0x3D4`/`0x3D5`)
//! - Coreboot / platform linear framebuffer text console (`crabefi_ui::FramebufferConfig`)
//! - VESA VBE 2.0 (`INT 10h AX=4F00h/4F01h/4F02h/4F03h`) exposing the linear framebuffer

use crabefi_drivers::arch::x86_64::io;
use crabefi_ui::FramebufferConfig;
use spin::Mutex;
use zerocopy::little_endian::{U16, U32};
use zerocopy::{Immutable, IntoBytes, KnownLayout, Unaligned};

const VGA_TEXT_PHYS: u64 = 0x000B_8000;
const BDA_CURSOR_PHYS: u64 = 0x0000_0450;
const COLS: usize = 80;
const ROWS: usize = 25;
const DEFAULT_ATTR: u8 = 0x07; // Light gray on black

/// VBE mode number exposed for the platform linear framebuffer.
pub const VBE_LFB_MODE: u16 = 0x0118;

/// Minimal 16-color VGA palette (RGB).
const VGA_PALETTE: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00), // 0 Black
    (0x00, 0x00, 0xAA), // 1 Blue
    (0x00, 0xAA, 0x00), // 2 Green
    (0x00, 0xAA, 0xAA), // 3 Cyan
    (0xAA, 0x00, 0x00), // 4 Red
    (0xAA, 0x00, 0xAA), // 5 Magenta
    (0xAA, 0x55, 0x00), // 6 Brown
    (0xAA, 0xAA, 0xAA), // 7 Light Gray
    (0x55, 0x55, 0x55), // 8 Dark Gray
    (0x55, 0x55, 0xFF), // 9 Light Blue
    (0x55, 0xFF, 0x55), // 10 Light Green
    (0x55, 0xFF, 0xFF), // 11 Light Cyan
    (0xFF, 0x55, 0x55), // 12 Light Red
    (0xFF, 0x55, 0xFF), // 13 Light Magenta
    (0xFF, 0xFF, 0x55), // 14 Yellow
    (0xFF, 0xFF, 0xFF), // 15 White
];

/// VBE 2.0 Info Block (`INT 10h AX=4F00h`, 512 bytes total; we write the 34-byte header + mode list).
#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct VbeInfoHeader {
    pub signature: [u8; 4], // "VESA"
    pub version: U16,       // 0x0200
    pub oem_str_off: U16,
    pub oem_str_seg: U16,
    pub capabilities: U32,
    pub video_mode_off: U16,
    pub video_mode_seg: U16,
    pub total_memory_64k: U16,
}

/// VBE 2.0 Mode Info Block (`INT 10h AX=4F01h`, 256 bytes).
#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct VbeModeInfoBlock {
    pub mode_attributes: U16,
    pub win_a_attributes: u8,
    pub win_b_attributes: u8,
    pub win_granularity: U16,
    pub win_size: U16,
    pub win_a_segment: U16,
    pub win_b_segment: U16,
    pub win_func_ptr: U32,
    pub bytes_per_scanline: U16,
    pub x_resolution: U16,
    pub y_resolution: U16,
    pub x_char_size: u8,
    pub y_char_size: u8,
    pub number_of_planes: u8,
    pub bits_per_pixel: u8,
    pub number_of_banks: u8,
    pub memory_model: u8,
    pub bank_size: u8,
    pub number_of_image_pages: u8,
    pub reserved1: u8,
    pub red_mask_size: u8,
    pub red_field_position: u8,
    pub green_mask_size: u8,
    pub green_field_position: u8,
    pub blue_mask_size: u8,
    pub blue_field_position: u8,
    pub rsvd_mask_size: u8,
    pub rsvd_field_position: u8,
    pub direct_color_mode_info: u8,
    pub phys_base_ptr: U32,
    pub reserved2: [u8; 212],
}

struct DisplayState {
    fb: Option<FramebufferConfig>,
    col: usize,
    row: usize,
    video_mode: u8,
    vbe_mode: u16,
}

static DISPLAY: Mutex<DisplayState> = Mutex::new(DisplayState {
    fb: None,
    col: 0,
    row: 0,
    video_mode: 0x03,
    vbe_mode: 0x0003,
});

/// Initialize display state (clears 80x25 VGA text buffer at `0xB8000` and
/// optional linear framebuffer).
pub fn init(fb: Option<FramebufferConfig>) {
    let mut st = DISPLAY.lock();
    st.fb = fb;
    st.col = 0;
    st.row = 0;
    st.video_mode = 0x03;
    st.vbe_mode = 0x0003;
    clear_vga_text(DEFAULT_ATTR);
    if let Some(fb) = fb {
        clear_fb(&fb);
        log::info!(
            "Display: linear framebuffer {}x{} ({} bpp) @ {:#x} + legacy VGA text 0xB8000",
            fb.width,
            fb.height,
            fb.bits_per_pixel,
            fb.physical_address
        );
    } else {
        log::info!("Display: legacy VGA text mode 80x25 @ 0xB8000 (no linear framebuffer)");
    }
    sync_bda_and_crtc_cursor(0, 0);
}

pub fn framebuffer() -> Option<FramebufferConfig> {
    DISPLAY.lock().fb
}

pub fn cursor_pos() -> (u8, u8) {
    let st = DISPLAY.lock();
    (st.row as u8, st.col as u8)
}

pub fn set_cursor_pos(row: u8, col: u8) {
    let mut st = DISPLAY.lock();
    st.row = (row as usize).min(ROWS - 1);
    st.col = (col as usize).min(COLS - 1);
    sync_bda_and_crtc_cursor(st.row, st.col);
}

pub fn set_video_mode(mode: u8) {
    let mut st = DISPLAY.lock();
    st.video_mode = mode & 0x7F;
    st.col = 0;
    st.row = 0;
    if mode & 0x80 == 0 {
        clear_vga_text(DEFAULT_ATTR);
        if let Some(fb) = st.fb {
            clear_fb(&fb);
        }
    }
    sync_bda_and_crtc_cursor(0, 0);
}

pub fn video_mode() -> u8 {
    DISPLAY.lock().video_mode
}

pub fn set_vbe_mode(mode: u16) -> bool {
    let mut st = DISPLAY.lock();
    let mode_num = mode & 0x01FF;
    if mode_num == VBE_LFB_MODE && st.fb.is_some() {
        st.vbe_mode = mode_num;
        if mode & 0x8000 == 0
            && let Some(fb) = st.fb
        {
            clear_fb(&fb);
        }
        true
    } else if mode_num == 0x0003 {
        st.vbe_mode = 0x0003;
        true
    } else {
        false
    }
}

pub fn vbe_mode() -> u16 {
    DISPLAY.lock().vbe_mode
}

pub fn build_vbe_mode_info(mode: u16) -> Option<VbeModeInfoBlock> {
    if (mode & 0x01FF) != VBE_LFB_MODE {
        return None;
    }
    let fb = DISPLAY.lock().fb?;
    if fb.physical_address > u32::MAX as u64 {
        return None;
    }
    Some(VbeModeInfoBlock {
        // Supported | Color | Graphics | Linear framebuffer available
        mode_attributes: U16::new(0x009B),
        win_a_attributes: 0,
        win_b_attributes: 0,
        win_granularity: U16::new(0),
        win_size: U16::new(0),
        win_a_segment: U16::new(0),
        win_b_segment: U16::new(0),
        win_func_ptr: U32::new(0),
        bytes_per_scanline: U16::new(fb.bytes_per_line().min(u16::MAX as u32) as u16),
        x_resolution: U16::new(fb.width.min(u16::MAX as u32) as u16),
        y_resolution: U16::new(fb.height.min(u16::MAX as u32) as u16),
        x_char_size: 8,
        y_char_size: 16,
        number_of_planes: 1,
        bits_per_pixel: fb.bits_per_pixel,
        number_of_banks: 1,
        memory_model: 6, // Direct Color
        bank_size: 0,
        number_of_image_pages: 0,
        reserved1: 1,
        red_mask_size: fb.red_mask_size,
        red_field_position: fb.red_mask_pos,
        green_mask_size: fb.green_mask_size,
        green_field_position: fb.green_mask_pos,
        blue_mask_size: fb.blue_mask_size,
        blue_field_position: fb.blue_mask_pos,
        rsvd_mask_size: 8,
        rsvd_field_position: 24,
        direct_color_mode_info: 0,
        phys_base_ptr: U32::new(fb.physical_address as u32),
        reserved2: [0; 212],
    })
}

/// Write a character at the current cursor position without advancing the cursor.
pub fn write_char_at_cursor(ch: u8, attr: Option<u8>, count: u16) {
    let st = DISPLAY.lock();
    let mut col = st.col;
    let mut row = st.row;
    let attr_val = attr.unwrap_or(DEFAULT_ATTR);
    for _ in 0..count {
        put_vga_cell(row, col, ch, attr_val);
        if let Some(fb) = st.fb {
            draw_fb_cell(&fb, row, col, ch, attr_val);
        }
        col += 1;
        if col >= COLS {
            col = 0;
            row = (row + 1).min(ROWS - 1);
        }
    }
}

/// Write a single character in teletype mode (`INT 10h AH=0Eh`), advancing cursor
/// and scrolling as needed.
pub fn teletype(ch: u8) {
    let mut st = DISPLAY.lock();
    match ch {
        b'\r' => {
            st.col = 0;
        }
        b'\n' => {
            st.row += 1;
            if st.row >= ROWS {
                scroll_up_one(&mut st, DEFAULT_ATTR);
                st.row = ROWS - 1;
            }
        }
        0x08 => {
            // Backspace
            if st.col > 0 {
                st.col -= 1;
            }
        }
        0x07 => {
            // Bell (ignore)
        }
        _ => {
            let r = st.row;
            let c = st.col;
            put_vga_cell(r, c, ch, DEFAULT_ATTR);
            if let Some(fb) = st.fb {
                draw_fb_cell(&fb, r, c, ch, DEFAULT_ATTR);
            }
            st.col += 1;
            if st.col >= COLS {
                st.col = 0;
                st.row += 1;
                if st.row >= ROWS {
                    scroll_up_one(&mut st, DEFAULT_ATTR);
                    st.row = ROWS - 1;
                }
            }
        }
    }
    sync_bda_and_crtc_cursor(st.row, st.col);
}

/// Scroll or clear the screen (`INT 10h AH=06h`).
pub fn scroll_up(lines: u8, attr: u8) {
    let mut st = DISPLAY.lock();
    if lines == 0 || lines as usize >= ROWS {
        clear_vga_text(attr);
        if let Some(fb) = st.fb {
            clear_fb(&fb);
        }
    } else {
        for _ in 0..lines {
            scroll_up_one(&mut st, attr);
        }
    }
}

fn put_vga_cell(row: usize, col: usize, ch: u8, attr: u8) {
    if row >= ROWS || col >= COLS {
        return;
    }
    let cell = ((attr as u16) << 8) | (ch as u16);
    let offset = (row * COLS + col) * 2;
    // SAFETY: `0xB8000` is the standard x86 VGA text-mode buffer (4000 bytes).
    unsafe {
        core::ptr::write_volatile((VGA_TEXT_PHYS + offset as u64) as *mut u16, cell);
    }
}

fn clear_vga_text(attr: u8) {
    let blank = ((attr as u16) << 8) | (b' ' as u16);
    // SAFETY: `0xB8000` is 80x25 u16 cells.
    unsafe {
        let base = VGA_TEXT_PHYS as *mut u16;
        for i in 0..(ROWS * COLS) {
            core::ptr::write_volatile(base.add(i), blank);
        }
    }
}

fn scroll_up_one(st: &mut DisplayState, attr: u8) {
    let blank = ((attr as u16) << 8) | (b' ' as u16);
    // SAFETY: Scroll rows 1..ROWS up into 0..ROWS-1 in `0xB8000`.
    unsafe {
        let base = VGA_TEXT_PHYS as *mut u16;
        for r in 0..(ROWS - 1) {
            for c in 0..COLS {
                let v = core::ptr::read_volatile(base.add((r + 1) * COLS + c));
                core::ptr::write_volatile(base.add(r * COLS + c), v);
            }
        }
        for c in 0..COLS {
            core::ptr::write_volatile(base.add((ROWS - 1) * COLS + c), blank);
        }
    }

    if let Some(fb) = st.fb {
        // Re-render framebuffer rows from the VGA text buffer (simple & exact).
        for r in 0..ROWS {
            for c in 0..COLS {
                let cell = unsafe {
                    core::ptr::read_volatile((VGA_TEXT_PHYS as *const u16).add(r * COLS + c))
                };
                draw_fb_cell(&fb, r, c, cell as u8, (cell >> 8) as u8);
            }
        }
    }
}

fn sync_bda_and_crtc_cursor(row: usize, col: usize) {
    let pos = (row * COLS + col) as u16;
    // SAFETY: BDA cursor page-0 entry at 0x0450 (col, row).
    unsafe {
        core::ptr::write_volatile(BDA_CURSOR_PHYS as *mut u8, col as u8);
        core::ptr::write_volatile((BDA_CURSOR_PHYS + 1) as *mut u8, row as u8);
        // Update VGA CRT controller hardware cursor (ports 0x3D4/0x3D5).
        io::outb(0x3D4, 0x0F);
        io::outb(0x3D5, (pos & 0xFF) as u8);
        io::outb(0x3D4, 0x0E);
        io::outb(0x3D5, (pos >> 8) as u8);
    }
}

fn clear_fb(fb: &FramebufferConfig) {
    let total = fb.size() as usize;
    if fb.physical_address == 0 || total == 0 {
        return;
    }
    // SAFETY: `fb` is a valid linear framebuffer mapped identity in RAM/MMIO.
    unsafe {
        core::ptr::write_bytes(fb.as_ptr(), 0, total);
    }
}

fn put_pixel(fb: &FramebufferConfig, x: u32, y: u32, pixel: u32) {
    if x >= fb.width || y >= fb.height {
        return;
    }
    let off = fb.pixel_offset(x, y);
    let bpp = (fb.bits_per_pixel / 8) as usize;
    // SAFETY: `(x, y)` is bounds-checked above.
    unsafe {
        let p = fb.as_ptr().add(off);
        match bpp {
            4 => core::ptr::write_volatile(p as *mut u32, pixel),
            3 => {
                core::ptr::write_volatile(p, pixel as u8);
                core::ptr::write_volatile(p.add(1), (pixel >> 8) as u8);
                core::ptr::write_volatile(p.add(2), (pixel >> 16) as u8);
            }
            2 => core::ptr::write_volatile(p as *mut u16, pixel as u16),
            _ => {}
        }
    }
}

/// Render an 8x16 cell onto the linear framebuffer using a minimal built-in 8x8
/// font (scaled 2x vertically to 8x16).
fn draw_fb_cell(fb: &FramebufferConfig, row: usize, col: usize, ch: u8, attr: u8) {
    let fg_rgb = VGA_PALETTE
        .get((attr & 0x0F) as usize)
        .copied()
        .unwrap_or((0xAA, 0xAA, 0xAA));
    let bg_rgb = VGA_PALETTE
        .get(((attr >> 4) & 0x07) as usize)
        .copied()
        .unwrap_or((0x00, 0x00, 0x00));
    let fg = fb.encode_pixel(fg_rgb.0, fg_rgb.1, fg_rgb.2);
    let bg = fb.encode_pixel(bg_rgb.0, bg_rgb.1, bg_rgb.2);
    let glyph = font8x8(ch);
    let x0 = (col * 8) as u32;
    let y0 = (row * 16) as u32;
    for (gy, &bits) in glyph.iter().enumerate() {
        for gx in 0..8u32 {
            let color = if (bits & (1 << (7 - gx))) != 0 {
                fg
            } else {
                bg
            };
            put_pixel(fb, x0 + gx, y0 + (gy as u32) * 2, color);
            put_pixel(fb, x0 + gx, y0 + (gy as u32) * 2 + 1, color);
        }
    }
}

/// Compact 8x8 ASCII glyph lookup for printable characters.
fn font8x8(ch: u8) -> [u8; 8] {
    match ch {
        b' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
        b'-' => [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        b':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        b'[' => [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00],
        b']' => [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00],
        b'0'..=b'9' => {
            const DIGITS: [[u8; 8]; 10] = [
                [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
                [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
                [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00],
                [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00],
                [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00],
                [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00],
                [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00],
                [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00],
                [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
                [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00],
            ];
            DIGITS.get((ch - b'0') as usize).copied().unwrap_or([0; 8])
        }
        b'A'..=b'Z' | b'a'..=b'z' => {
            let idx = (ch.to_ascii_uppercase() - b'A') as usize;
            const LETTERS: [[u8; 8]; 26] = [
                [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00], // A
                [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00], // B
                [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00], // C
                [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00], // D
                [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x7E, 0x00], // E
                [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x60, 0x00], // F
                [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00], // G
                [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00], // H
                [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // I
                [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00], // J
                [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00], // K
                [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00], // L
                [0x63, 0x77, 0x7F, 0x6B, 0x63, 0x63, 0x63, 0x00], // M
                [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00], // N
                [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // O
                [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00], // P
                [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00], // Q
                [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00], // R
                [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00], // S
                [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // T
                [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // U
                [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00], // V
                [0x63, 0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63, 0x00], // W
                [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00], // X
                [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00], // Y
                [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00], // Z
            ];
            LETTERS.get(idx).copied().unwrap_or([0; 8])
        }
        _ => [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0x00],
    }
}
