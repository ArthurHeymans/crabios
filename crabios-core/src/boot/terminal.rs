//! The text screen on a serial terminal: full-screen ANSI drawing that sends
//! only the cells that changed since the last frame.

use core::fmt::Write;

use crate::bios::display::{COLS, DEFAULT_ATTR, ROWS, TextScreen, blank};

use super::cp437;

/// Unchanged cells shorter than this between two changes are sent again;
/// a cursor move costs about as many bytes.
const MAX_GAP: usize = 8;

/// ANSI colour number for each VGA colour 0..8.
const ANSI: [u8; 8] = [0, 4, 2, 6, 1, 5, 3, 7];

/// A serial terminal taken over for full-screen drawing.
pub struct Terminal {
    /// What the terminal shows.
    shown: TextScreen,
}

/// Text written byte by byte to a terminal.
struct Out<'a, F>(&'a mut F);

impl<F: FnMut(u8)> Write for Out<'_, F> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        s.bytes().for_each(&mut *self.0);
        Ok(())
    }
}

fn move_to(out: &mut impl FnMut(u8), row: usize, col: usize) {
    let _ = write!(Out(out), "\x1b[{};{}H", row + 1, col + 1);
}

fn set_attr(out: &mut impl FnMut(u8), attr: u8) {
    let fg = ANSI[usize::from(attr & 7)] + if attr & 8 != 0 { 90 } else { 30 };
    let bg = ANSI[usize::from((attr >> 4) & 7)] + 40;
    let _ = write!(Out(out), "\x1b[0;{fg};{bg}m");
}

impl Terminal {
    /// Take the terminal over: default colours, cursor and line wrap off,
    /// cleared. Without wrap off, the bottom-right cell would scroll a
    /// terminal that wraps eagerly.
    pub fn enter(out: &mut impl FnMut(u8)) -> Self {
        let _ = Out(out).write_str("\x1b[0m\x1b[?25l\x1b[?7l\x1b[2J");
        Self {
            shown: TextScreen {
                cells: [blank(DEFAULT_ATTR); COLS * ROWS],
            },
        }
    }

    /// Draw `frame`, sending each byte to `out`.
    pub fn draw(&mut self, frame: &TextScreen, out: &mut impl FnMut(u8)) {
        let shown = &mut self.shown;
        let mut attr = None;
        for row in 0..ROWS {
            let changed = |col: usize| frame.get(row, col) != shown.get(row, col);
            let mut cursor = None;
            for col in 0..COLS {
                if !changed(col) {
                    continue;
                }
                // Bridge a short unchanged gap instead of moving the cursor.
                let from = match cursor {
                    Some(c) if col - c < MAX_GAP => c,
                    _ => {
                        move_to(out, row, col);
                        col
                    }
                };
                for c in from..=col {
                    let cell = frame.get(row, c);
                    let a = (cell >> 8) as u8;
                    if attr != Some(a) {
                        set_attr(out, a);
                        attr = Some(a);
                    }
                    let _ = write!(Out(out), "{}", cp437::to_char(cell as u8));
                }
                cursor = Some(col + 1);
            }
        }
        *shown = TextScreen { cells: frame.cells };
    }

    /// Hand the terminal back: default colours, cleared, wrap and cursor on.
    pub fn leave(&mut self, out: &mut impl FnMut(u8)) {
        let _ = Out(out).write_str("\x1b[0m\x1b[2J\x1b[H\x1b[?7h\x1b[?25h");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn draw(term: &mut Terminal, frame: &TextScreen) -> Vec<u8> {
        let mut out = Vec::new();
        term.draw(frame, &mut |b| out.push(b));
        out
    }

    #[test]
    fn redraw_sends_only_changed_cells_in_colour_and_unicode() {
        let mut setup = Vec::new();
        let mut term = Terminal::enter(&mut |b| setup.push(b));
        assert_eq!(setup, b"\x1b[0m\x1b[?25l\x1b[?7l\x1b[2J");
        let mut frame = TextScreen::new();
        frame.set(0, 0, 0x1F00 | u16::from(b'A'));
        let first = draw(&mut term, &frame);
        assert_eq!(first, b"\x1b[1;1H\x1b[0;97;44mA");

        frame.set(2, 10, 0x0700 | 0xDA); // CP437 box corner
        frame.set(2, 12, 0x0700 | u16::from(b'x'));
        let second = draw(&mut term, &frame);
        assert_eq!(second, "\x1b[3;11H\x1b[0;37;40m┌ x".as_bytes());
        assert!(draw(&mut term, &frame).is_empty());
    }
}
