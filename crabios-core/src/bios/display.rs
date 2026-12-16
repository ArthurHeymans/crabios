//! Display backend for `INT 10h`:
//! - 80x25 text console kept in a shadow cell buffer, mirrored to the legacy
//!   VGA text buffer at `0xB8000` (written only, never read back, so it is
//!   harmless on machines without legacy VGA decoding) and, while no VBE
//!   graphics mode is active, rendered to the linear framebuffer with a CP437
//!   8x16 font, centred and scaled by the largest integer factor that fits.
//! - VESA VBE 2.0 mode `0x118` exposing the platform linear framebuffer.

use core::num::NonZeroU32;

use crabefi_drivers::arch::x86::io;
use crabefi_ui::FramebufferConfig;
use spin::Mutex;
use zerocopy::little_endian::{U16, U32};
use zerocopy::{Immutable, IntoBytes, KnownLayout, Unaligned};

use super::font::CP437_8X8;

const VGA_TEXT_PHYS: u64 = 0x000B_8000;
const BDA_PHYS: u64 = 0x0000_0400;
pub const COLS: usize = 80;
pub const ROWS: usize = 25;
const CELLS: usize = COLS * ROWS;
const CELL_W: u32 = 8;
const CELL_H: u32 = 16;
pub const DEFAULT_ATTR: u8 = 0x07; // light grey on black
const DEFAULT_CURSOR_SHAPE: u16 = 0x0607;
const TEXT_MODE: u8 = 0x03;

/// VBE mode number exposed for the platform linear framebuffer.
pub const VBE_LFB_MODE: u16 = 0x0118;
/// VBE "mode" number for the standard 80x25 text mode.
const VBE_TEXT_MODE: u16 = 0x0003;

/// 16-colour VGA palette (RGB).
const VGA_PALETTE: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00),
    (0x00, 0x00, 0xAA),
    (0x00, 0xAA, 0x00),
    (0x00, 0xAA, 0xAA),
    (0xAA, 0x00, 0x00),
    (0xAA, 0x00, 0xAA),
    (0xAA, 0x55, 0x00),
    (0xAA, 0xAA, 0xAA),
    (0x55, 0x55, 0x55),
    (0x55, 0x55, 0xFF),
    (0x55, 0xFF, 0x55),
    (0x55, 0xFF, 0xFF),
    (0xFF, 0x55, 0x55),
    (0xFF, 0x55, 0xFF),
    (0xFF, 0xFF, 0x55),
    (0xFF, 0xFF, 0xFF),
];

/// VBE 2.0 controller info (`INT 10h AX=4F00h`). VBE 1.x callers only get
/// the first 20 bytes (`VbeInfoBlock` is 256 bytes for them, 512 for VBE 2).
#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct VbeInfoHeader {
    pub signature: [u8; 4],
    pub version: U16,
    pub oem_string: U32,
    pub capabilities: U32,
    pub video_modes: U32,
    pub total_memory_64k: U16,
    // VBE 2.0+
    pub oem_software_rev: U16,
    pub oem_vendor_name: U32,
    pub oem_product_name: U32,
    pub oem_product_rev: U32,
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

const _: () = assert!(core::mem::size_of::<VbeInfoHeader>() == 0x22);
const _: () = assert!(core::mem::size_of::<VbeModeInfoBlock>() == 256);

/// A text window, inclusive bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

impl Window {
    pub const FULL: Self = Self {
        top: 0,
        left: 0,
        bottom: ROWS - 1,
        right: COLS - 1,
    };

    /// Clamp `INT 10h` window coordinates to the screen; `None` if empty.
    pub fn clamp(top: u8, left: u8, bottom: u8, right: u8) -> Option<Self> {
        let w = Self {
            top: top as usize,
            left: left as usize,
            bottom: (bottom as usize).min(ROWS - 1),
            right: (right as usize).min(COLS - 1),
        };
        (w.top <= w.bottom && w.left <= w.right).then_some(w)
    }
}

pub struct TextScreen {
    pub cells: [u16; CELLS],
}

impl TextScreen {
    pub const fn new() -> Self {
        Self {
            cells: [blank(DEFAULT_ATTR); CELLS],
        }
    }

    pub fn get(&self, row: usize, col: usize) -> u16 {
        self.cells
            .get(row * COLS + col)
            .copied()
            .unwrap_or(blank(DEFAULT_ATTR))
    }

    pub fn set(&mut self, row: usize, col: usize, cell: u16) {
        if let Some(slot) = self.cells.get_mut(row * COLS + col) {
            *slot = cell;
        }
    }

    /// Scroll `win` in `dir` by `lines`, filling with blanks of
    /// `attr`. `lines == 0` or more than the window height clears it.
    pub fn scroll(&mut self, win: Window, lines: usize, attr: u8, dir: ScrollDir) {
        let up = dir == ScrollDir::Up;
        let height = win.bottom - win.top + 1;
        let lines = if lines == 0 || lines > height {
            height
        } else {
            lines
        };
        for i in 0..height {
            let row = if up { win.top + i } else { win.bottom - i };
            for col in win.left..=win.right {
                let src_row = if up {
                    row.checked_add(lines).filter(|&r| r <= win.bottom)
                } else {
                    row.checked_sub(lines).filter(|&r| r >= win.top)
                };
                let cell = match src_row {
                    Some(src) => self.get(src, col),
                    None => blank(attr),
                };
                self.set(row, col, cell);
            }
        }
    }
}

impl Default for TextScreen {
    fn default() -> Self {
        Self::new()
    }
}

pub const fn blank(attr: u8) -> u16 {
    ((attr as u16) << 8) | b' ' as u16
}

/// Direction of a scroll operation (`INT 10h AH=06h` scrolls up,
/// `AH=07h` scrolls down).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDir {
    Up,
    Down,
}

/// Active display mode. `VbeLfb` retains the last text-mode number because
/// `INT 10h AH=0Fh` still reports it after a VBE mode is set; the old
/// parallel `video_mode: u8` + `vbe_mode: u16` fields permitted text/VBE
/// combinations no setter ever produced.
#[derive(Clone, Copy)]
enum DisplayMode {
    Text(u8),
    VbeLfb { video_mode: u8 },
}

impl DisplayMode {
    fn video_mode(self) -> u8 {
        match self {
            DisplayMode::Text(num) | DisplayMode::VbeLfb { video_mode: num } => num,
        }
    }

    fn vbe_mode(self) -> u16 {
        match self {
            DisplayMode::Text(_) => VBE_TEXT_MODE,
            DisplayMode::VbeLfb { .. } => VBE_LFB_MODE,
        }
    }
}

/// Where the 80x25 text grid sits on the linear framebuffer: centred, each
/// font pixel drawn as a `scale` x `scale` block.
#[derive(Clone, Copy)]
struct TextFb {
    fb: FramebufferConfig,
    x0: u32,
    y0: u32,
    scale: NonZeroU32,
}

impl TextFb {
    fn new(fb: FramebufferConfig) -> Self {
        let (grid_w, grid_h) = (COLS as u32 * CELL_W, ROWS as u32 * CELL_H);
        let scale =
            NonZeroU32::new((fb.width / grid_w).min(fb.height / grid_h)).unwrap_or(NonZeroU32::MIN);
        Self {
            fb,
            x0: fb.width.saturating_sub(grid_w * scale.get()) / 2,
            y0: fb.height.saturating_sub(grid_h * scale.get()) / 2,
            scale,
        }
    }

    /// Top-left framebuffer pixel of text cell `(row, col)`.
    fn cell_origin(&self, row: usize, col: usize) -> (u32, u32) {
        let s = self.scale.get();
        (
            self.x0 + col as u32 * CELL_W * s,
            self.y0 + row as u32 * CELL_H * s,
        )
    }
}

struct DisplayState {
    fb: Option<TextFb>,
    screen: TextScreen,
    col: usize,
    row: usize,
    cursor_shape: u16,
    mode: DisplayMode,
}

static DISPLAY: Mutex<DisplayState> = Mutex::new(DisplayState {
    fb: None,
    screen: TextScreen::new(),
    col: 0,
    row: 0,
    cursor_shape: DEFAULT_CURSOR_SHAPE,
    mode: DisplayMode::Text(TEXT_MODE),
});

impl DisplayState {
    /// Text is rendered to the framebuffer unless a VBE graphics mode owns it.
    fn fb_text(&self) -> Option<TextFb> {
        self.fb
            .filter(|_| matches!(self.mode, DisplayMode::Text(_)))
    }

    fn put(&mut self, row: usize, col: usize, cell: u16) {
        self.screen.set(row, col, cell);
        write_vga_cell(row * COLS + col, cell);
        if let Some(fb) = self.fb_text() {
            draw_fb_cell(&fb, row, col, cell);
        }
    }

    fn attr_at_cursor(&self) -> u8 {
        (self.screen.get(self.row, self.col) >> 8) as u8
    }

    fn scroll(&mut self, win: Window, lines: usize, attr: u8, dir: ScrollDir) {
        let up = dir == ScrollDir::Up;
        self.screen.scroll(win, lines, attr, dir);
        for row in win.top..=win.bottom {
            for col in win.left..=win.right {
                write_vga_cell(row * COLS + col, self.screen.get(row, col));
            }
        }
        if let Some(fb) = self.fb_text() {
            let height = win.bottom - win.top + 1;
            let moved = if lines == 0 || lines >= height {
                0
            } else {
                height - lines
            };
            fb_move_rows(&fb, win, lines, moved, dir);
            // Redraw the newly exposed rows.
            for i in 0..height - moved {
                let row = if up { win.bottom - i } else { win.top + i };
                for col in win.left..=win.right {
                    draw_fb_cell(&fb, row, col, self.screen.get(row, col));
                }
            }
        }
    }

    fn newline(&mut self) {
        self.row += 1;
        if self.row >= ROWS {
            let attr = self.attr_at_cursor();
            self.scroll(Window::FULL, 1, attr, ScrollDir::Up);
            self.row = ROWS - 1;
        }
    }

    /// Teletype output of one character with `attr` (or the cell's existing
    /// attribute), handling BEL/BS/LF/CR.
    fn teletype(&mut self, ch: u8, attr: Option<u8>) {
        match ch {
            b'\r' => self.col = 0,
            b'\n' => self.newline(),
            0x08 => self.col = self.col.saturating_sub(1),
            0x07 => {}
            _ => {
                let a = attr.unwrap_or_else(|| self.attr_at_cursor());
                self.put(self.row, self.col, ((a as u16) << 8) | ch as u16);
                self.col += 1;
                if self.col >= COLS {
                    self.col = 0;
                    self.newline();
                }
            }
        }
    }

    fn redraw_all(&mut self) {
        for (i, &cell) in self.screen.cells.iter().enumerate() {
            write_vga_cell(i, cell);
        }
        if let Some(fb) = self.fb_text() {
            clear_fb(&fb.fb);
            for (i, &cell) in self.screen.cells.iter().enumerate() {
                draw_fb_cell(&fb, i / COLS, i % COLS, cell);
            }
        }
    }

    fn sync_cursor(&self) {
        let pos = (self.row * COLS + self.col) as u16;
        // SAFETY: BDA video area and VGA CRTC index/data ports.
        unsafe {
            core::ptr::write_volatile((BDA_PHYS + 0x50) as *mut u8, self.col as u8);
            core::ptr::write_volatile((BDA_PHYS + 0x51) as *mut u8, self.row as u8);
            io::outb(0x3D4, 0x0F);
            io::outb(0x3D5, pos as u8);
            io::outb(0x3D4, 0x0E);
            io::outb(0x3D5, (pos >> 8) as u8);
        }
    }

    fn sync_bda(&self) {
        // SAFETY: BDA video fields (0x449..0x489) in identity-mapped low RAM.
        unsafe {
            let w8 = |off: u64, v: u8| core::ptr::write_volatile((BDA_PHYS + off) as *mut u8, v);
            let w16 = |off: u64, v: u16| core::ptr::write_volatile((BDA_PHYS + off) as *mut u16, v);
            w8(0x49, self.mode.video_mode());
            w16(0x4A, COLS as u16);
            w16(0x4C, (CELLS * 2).next_multiple_of(0x1000) as u16);
            w16(0x4E, 0);
            w16(0x60, self.cursor_shape);
            w8(0x62, 0);
            w16(0x63, 0x3D4);
            w8(0x84, (ROWS - 1) as u8);
            w16(0x85, CELL_H as u16);
        }
        self.sync_cursor();
    }
}

fn framebuffer_fits_in(f: &FramebufferConfig, max_addr: u64) -> bool {
    let line = u64::from(f.stride) * u64::from(f.bits_per_pixel / 8);
    f.width != 0
        && f.width <= f.stride
        && line.checked_mul(u64::from(f.height)).is_some_and(|size| {
            size <= isize::MAX as u64
                && crate::phys_range_fits_within(f.physical_address, size, max_addr)
        })
}

/// Initialize the display (blank 80x25 text screen) and BDA video fields.
pub fn init(fb: Option<FramebufferConfig>) {
    let mut st = DISPLAY.lock();
    st.fb = fb
        .filter(|f| {
            matches!(f.bits_per_pixel, 16 | 24 | 32) && framebuffer_fits_in(f, usize::MAX as u64)
        })
        .map(TextFb::new);
    st.screen = TextScreen::new();
    st.col = 0;
    st.row = 0;
    st.cursor_shape = DEFAULT_CURSOR_SHAPE;
    st.mode = DisplayMode::Text(TEXT_MODE);
    st.redraw_all();
    st.sync_bda();
    match st.fb {
        Some(TextFb { fb, scale, .. }) => log::info!(
            "Display: {}x{} {} bpp framebuffer @ {:#x} (text x{}) + VGA text 0xB8000",
            fb.width,
            fb.height,
            fb.bits_per_pixel,
            fb.physical_address,
            scale
        ),
        None => log::info!("Display: VGA text 0xB8000 (no linear framebuffer)"),
    }
}

pub fn framebuffer() -> Option<FramebufferConfig> {
    DISPLAY.lock().fb.map(|t| t.fb)
}

pub fn cursor_pos() -> (u8, u8) {
    let st = DISPLAY.lock();
    (st.row as u8, st.col as u8)
}

pub fn set_cursor_pos(row: u8, col: u8) {
    let mut st = DISPLAY.lock();
    st.row = (row as usize).min(ROWS - 1);
    st.col = (col as usize).min(COLS - 1);
    st.sync_cursor();
}

pub fn cursor_shape() -> u16 {
    DISPLAY.lock().cursor_shape
}

pub fn set_cursor_shape(shape: u16) {
    let mut st = DISPLAY.lock();
    st.cursor_shape = shape;
    // SAFETY: VGA CRTC cursor start/end registers.
    unsafe {
        io::outb(0x3D4, 0x0A);
        io::outb(0x3D5, (shape >> 8) as u8);
        io::outb(0x3D4, 0x0B);
        io::outb(0x3D5, shape as u8);
    }
    st.sync_bda();
}

/// `INT 10h AH=00h`. Only the 80x25 text modes (`02h`, `03h`) are
/// supported; other modes are refused and leave the current mode unchanged,
/// which callers can detect with `AH=0Fh`.
pub fn set_video_mode(mode: u8) -> bool {
    let num = mode & 0x7F;
    if num != 0x02 && num != TEXT_MODE {
        return false;
    }
    let mut st = DISPLAY.lock();
    st.mode = DisplayMode::Text(num);
    st.col = 0;
    st.row = 0;
    if mode & 0x80 == 0 {
        st.screen = TextScreen::new();
    }
    st.redraw_all();
    st.sync_bda();
    true
}

pub fn video_mode() -> u8 {
    DISPLAY.lock().mode.video_mode()
}

pub fn set_vbe_mode(mode: u16) -> bool {
    let num = mode & 0x01FF;
    let keep_memory = mode & 0x8000 != 0;
    let mut st = DISPLAY.lock();
    if num == VBE_LFB_MODE
        && let Some(TextFb { fb, .. }) = st.fb
    {
        st.mode = DisplayMode::VbeLfb {
            video_mode: st.mode.video_mode(),
        };
        if !keep_memory {
            clear_fb(&fb);
        }
        true
    } else if num == VBE_TEXT_MODE {
        drop(st);
        set_video_mode(TEXT_MODE | if keep_memory { 0x80 } else { 0 })
    } else {
        false
    }
}

pub fn vbe_mode() -> u16 {
    DISPLAY.lock().mode.vbe_mode()
}

/// Size and position of the reserved channel above the colour channels.
fn reserved_mask(fb: &FramebufferConfig) -> (u8, u8) {
    let top = [
        fb.red_mask_pos + fb.red_mask_size,
        fb.green_mask_pos + fb.green_mask_size,
        fb.blue_mask_pos + fb.blue_mask_size,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    if fb.bits_per_pixel > top {
        (fb.bits_per_pixel - top, top)
    } else {
        (0, 0)
    }
}

pub fn build_vbe_mode_info(mode: u16) -> Option<VbeModeInfoBlock> {
    if (mode & 0x01FF) != VBE_LFB_MODE {
        return None;
    }
    let fb = DISPLAY.lock().fb?.fb;
    if fb.physical_address > u32::MAX as u64 {
        return None;
    }
    let (rsvd_size, rsvd_pos) = reserved_mask(&fb);
    Some(VbeModeInfoBlock {
        // Supported | reserved(1) | colour | graphics | linear framebuffer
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
        x_char_size: CELL_W as u8,
        y_char_size: CELL_H as u8,
        number_of_planes: 1,
        bits_per_pixel: fb.bits_per_pixel,
        number_of_banks: 1,
        memory_model: 6, // direct colour
        bank_size: 0,
        number_of_image_pages: 0,
        reserved1: 1,
        red_mask_size: fb.red_mask_size,
        red_field_position: fb.red_mask_pos,
        green_mask_size: fb.green_mask_size,
        green_field_position: fb.green_mask_pos,
        blue_mask_size: fb.blue_mask_size,
        blue_field_position: fb.blue_mask_pos,
        rsvd_mask_size: rsvd_size,
        rsvd_field_position: rsvd_pos,
        direct_color_mode_info: 0,
        phys_base_ptr: U32::new(fb.physical_address as u32),
        reserved2: [0; 212],
    })
}

/// Character and attribute at the cursor (`INT 10h AH=08h`).
pub fn read_cell_at_cursor() -> u16 {
    let st = DISPLAY.lock();
    st.screen.get(st.row, st.col)
}

/// Write `ch` `count` times from the cursor without moving it
/// (`AH=09h` with an attribute, `AH=0Ah` keeping existing attributes).
pub fn write_char_at_cursor(ch: u8, attr: Option<u8>, count: u16) {
    let mut st = DISPLAY.lock();
    let start = st.row * COLS + st.col;
    for idx in start..(start + count as usize).min(CELLS) {
        let (row, col) = (idx / COLS, idx % COLS);
        let a = attr.unwrap_or_else(|| (st.screen.get(row, col) >> 8) as u8);
        st.put(row, col, ((a as u16) << 8) | ch as u16);
    }
}

/// `INT 10h AH=0Eh` teletype output (keeps the attribute already on screen).
pub fn teletype(ch: u8) {
    let mut st = DISPLAY.lock();
    st.teletype(ch, None);
    st.sync_cursor();
}

/// `INT 10h AH=13h`: write `chars` (each with an optional attribute) at
/// `(row, col)` with teletype semantics. The cursor ends after the string if
/// `update_cursor`, otherwise it is restored.
pub fn write_string(row: u8, col: u8, chars: impl Iterator<Item = (u8, u8)>, update_cursor: bool) {
    let mut st = DISPLAY.lock();
    let saved = (st.row, st.col);
    st.row = (row as usize).min(ROWS - 1);
    st.col = (col as usize).min(COLS - 1);
    for (ch, attr) in chars {
        st.teletype(ch, Some(attr));
    }
    if !update_cursor {
        (st.row, st.col) = saved;
    }
    st.sync_cursor();
}

/// Cursor start-line bit that turns the hardware cursor off.
const CURSOR_OFF: u16 = 0x2000;

/// Show `frame` as the whole text screen with the cursor hidden, redrawing
/// only the cells that change.
pub fn present(frame: &TextScreen) {
    let mut st = DISPLAY.lock();
    for (i, &cell) in frame.cells.iter().enumerate() {
        if st.screen.cells.get(i) != Some(&cell) {
            st.put(i / COLS, i % COLS, cell);
        }
    }
    drop(st);
    set_cursor_shape(CURSOR_OFF);
}

/// A blank 80x25 text screen with the default cursor, as after `INT 10h`
/// mode 3.
pub fn reset() {
    set_video_mode(TEXT_MODE);
    set_cursor_shape(DEFAULT_CURSOR_SHAPE);
}

/// `INT 10h AH=06h/07h`: scroll `win` up or down by `lines` (0 = clear).
pub fn scroll(win: Window, lines: u8, attr: u8, dir: ScrollDir) {
    DISPLAY.lock().scroll(win, lines as usize, attr, dir);
}

fn write_vga_cell(index: usize, cell: u16) {
    if index >= CELLS {
        return;
    }
    // SAFETY: `0xB8000` is the VGA text buffer (or unbacked legacy space,
    // where writes are dropped). It is never read back.
    unsafe {
        core::ptr::write_volatile((VGA_TEXT_PHYS as *mut u16).add(index), cell);
    }
}

fn clear_fb(fb: &FramebufferConfig) {
    // SAFETY: `fb` describes a mapped linear framebuffer of `size()` bytes.
    unsafe { core::ptr::write_bytes(fb.as_ptr(), 0, fb.size() as usize) };
}

/// Move the framebuffer pixels of the `moved` surviving text rows of `win`
/// by `lines` rows.
fn fb_move_rows(t: &TextFb, win: Window, lines: usize, moved: usize, dir: ScrollDir) {
    if moved == 0 {
        return;
    }
    let fb = &t.fb;
    let bpp = (fb.bits_per_pixel / 8) as usize;
    let (x0, top_y) = t.cell_origin(win.top, win.left);
    let (_, end_y) = t.cell_origin(win.bottom + 1, win.left);
    let s = t.scale.get();
    let width_px =
        ((win.right - win.left + 1) as u32 * CELL_W * s).min(fb.width.saturating_sub(x0));
    let bytes = width_px as usize * bpp;
    if bytes == 0 {
        // The window starts right of a framebuffer narrower than the grid.
        return;
    }
    let shift_px = lines as u32 * CELL_H * s;
    let rows_px = moved as u32 * CELL_H * s;
    for i in 0..rows_px {
        // Process rows in the direction that never overwrites unread data.
        let (dst_y, src_y) = if dir == ScrollDir::Up {
            let dst = top_y + i;
            (dst, dst + shift_px)
        } else {
            let dst = end_y - 1 - i;
            (dst, dst - shift_px)
        };
        if dst_y >= fb.height || src_y >= fb.height {
            continue;
        }
        // SAFETY: both rows are inside the framebuffer (checked above) and
        // distinct, so the ranges do not overlap.
        unsafe {
            core::ptr::copy_nonoverlapping(
                fb.as_ptr().add(fb.pixel_offset(x0, src_y)),
                fb.as_ptr().add(fb.pixel_offset(x0, dst_y)),
                bytes,
            );
        }
    }
}

fn put_pixel(fb: &FramebufferConfig, x: u32, y: u32, pixel: u32) {
    if x >= fb.width || y >= fb.height {
        return;
    }
    let off = fb.pixel_offset(x, y);
    // SAFETY: `(x, y)` is bounds-checked above.
    unsafe {
        let p = fb.as_ptr().add(off);
        match fb.bits_per_pixel {
            32 => core::ptr::write_volatile(p as *mut u32, pixel),
            24 => {
                core::ptr::write_volatile(p, pixel as u8);
                core::ptr::write_volatile(p.add(1), (pixel >> 8) as u8);
                core::ptr::write_volatile(p.add(2), (pixel >> 16) as u8);
            }
            16 => core::ptr::write_volatile(p as *mut u16, pixel as u16),
            _ => {}
        }
    }
}

/// Render one 8x16 text cell (8x8 CP437 glyph, doubled vertically) at the
/// grid's scale.
fn draw_fb_cell(t: &TextFb, row: usize, col: usize, cell: u16) {
    let fb = &t.fb;
    let ch = cell as u8;
    let attr = (cell >> 8) as u8;
    let color = |i: u8| VGA_PALETTE.get(i as usize).copied().unwrap_or_default();
    let fg = color(attr & 0x0F);
    let bg = color((attr >> 4) & 0x07);
    let fg = fb.encode_pixel(fg.0, fg.1, fg.2);
    let bg = fb.encode_pixel(bg.0, bg.1, bg.2);
    let glyph = CP437_8X8.get(ch as usize).copied().unwrap_or_default();
    let (x0, y0) = t.cell_origin(row, col);
    let s = t.scale;
    for y in 0..CELL_H * s.get() {
        // Each 8x8 glyph row covers two 8x16 cell rows.
        let bits = glyph.get((y / s / 2) as usize).copied().unwrap_or(0);
        for x in 0..CELL_W * s.get() {
            let color = if bits & (0x80u8 >> ((x / s) & 7)) != 0 {
                fg
            } else {
                bg
            };
            put_pixel(fb, x0 + x, y0 + y, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_or_unaddressable_32bit_framebuffers() {
        let mut f = FramebufferConfig {
            physical_address: (1u64 << 32) - 8,
            width: 2,
            height: 1,
            stride: 2,
            bits_per_pixel: 32,
            red_mask_pos: 16,
            red_mask_size: 8,
            green_mask_pos: 8,
            green_mask_size: 8,
            blue_mask_pos: 0,
            blue_mask_size: 8,
        };
        let max32 = u64::from(u32::MAX);
        assert!(framebuffer_fits_in(&f, max32));
        f.physical_address += 4;
        assert!(!framebuffer_fits_in(&f, max32));
        f.physical_address = 1u64 << 32;
        f.height = 0;
        assert!(!framebuffer_fits_in(&f, max32));
    }

    fn screen_with_rows() -> TextScreen {
        let mut s = TextScreen::new();
        for r in 0..ROWS {
            for c in 0..COLS {
                s.cells[r * COLS + c] = 0x0700 | (b'A' + r as u8) as u16;
            }
        }
        s
    }

    fn ch(s: &TextScreen, r: usize, c: usize) -> u8 {
        s.cells[r * COLS + c] as u8
    }

    #[test]
    fn scroll_up_only_touches_window() {
        let mut s = screen_with_rows();
        let win = Window::clamp(2, 10, 5, 20).unwrap();
        s.scroll(win, 1, 0x1F, ScrollDir::Up);
        assert_eq!(ch(&s, 2, 10), b'D');
        assert_eq!(ch(&s, 4, 20), b'F');
        assert_eq!(s.cells[5 * COLS + 15], blank(0x1F));
        // Outside the window is untouched.
        assert_eq!(ch(&s, 2, 9), b'C');
        assert_eq!(ch(&s, 2, 21), b'C');
        assert_eq!(ch(&s, 6, 15), b'G');
    }

    #[test]
    fn scroll_down_and_clear() {
        let mut s = screen_with_rows();
        let win = Window::clamp(0, 0, 3, 79).unwrap();
        s.scroll(win, 2, 0x07, ScrollDir::Down);
        assert_eq!(ch(&s, 0, 0), b' ');
        assert_eq!(ch(&s, 1, 0), b' ');
        assert_eq!(ch(&s, 2, 0), b'A');
        assert_eq!(ch(&s, 3, 0), b'B');
        assert_eq!(ch(&s, 4, 0), b'E');
        s.scroll(win, 0, 0x30, ScrollDir::Up);
        assert!((0..=3).all(|r| s.cells[r * COLS] == blank(0x30)));
    }

    #[test]
    fn window_clamps_to_screen() {
        assert_eq!(Window::clamp(0, 0, 200, 200), Some(Window::FULL));
        assert_eq!(Window::clamp(5, 0, 4, 79), None);
    }

    #[test]
    fn text_grid_is_centred_at_the_largest_integer_scale() {
        let fb = |width, height| FramebufferConfig {
            physical_address: 0x8000_0000,
            width,
            height,
            stride: width,
            bits_per_pixel: 32,
            red_mask_pos: 16,
            red_mask_size: 8,
            green_mask_pos: 8,
            green_mask_size: 8,
            blue_mask_pos: 0,
            blue_mask_size: 8,
        };
        let grid = |w, h| {
            let t = TextFb::new(fb(w, h));
            (t.scale.get(), t.x0, t.y0)
        };
        assert_eq!(grid(1920, 1080), (2, 320, 140));
        assert_eq!(grid(1024, 768), (1, 192, 184));
        // Smaller than the grid: unscaled at the origin, clipped as before.
        assert_eq!(grid(320, 200), (1, 0, 0));
    }

    #[test]
    fn font_has_real_glyphs() {
        assert_ne!(CP437_8X8[b'a' as usize], CP437_8X8[b'A' as usize]);
        assert_ne!(CP437_8X8[b'/' as usize], CP437_8X8[0xFE]);
        assert_eq!(CP437_8X8[b' ' as usize], [0; 8]);
        assert_ne!(CP437_8X8[0xC9], [0; 8]); // box drawing
    }
}
