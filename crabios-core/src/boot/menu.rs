//! The boot menu: a countdown and a selection driven by keys and one-second
//! ticks, and its picture as an 80x25 text screen. No hardware access.

use alloc::string::String;
use core::fmt::Write;
use core::num::NonZeroU8;

use crate::bios::display::{COLS, ROWS, TextScreen, blank};

use super::cp437;

/// Entry rows shown at once; longer lists scroll with the selection.
const VISIBLE: usize = 15;
const BOX_TOP: usize = 4;
const BOX_LEFT: usize = 2;
const BOX_RIGHT: usize = COLS - 3;

const BAR: u8 = 0x1F; // white on blue
const HEADING: u8 = 0x0F; // white
const TEXT: u8 = 0x07; // light grey
const DIM: u8 = 0x08; // dark grey
const SELECTED: u8 = 0x70; // black on light grey
const COUNTDOWN: u8 = 0x0E; // yellow
const FAILURE: u8 = 0x0C; // light red
const HELP: u8 = 0x70;

/// A menu key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Home,
    End,
    Enter,
    /// `1`..`9`: the entry at this 0-based index.
    Number(usize),
    /// Anything else, including stray bytes from a serial console. It does
    /// not stop the countdown.
    Other,
}

impl Key {
    /// Decode a BIOS keystroke (`scan << 8 | ascii`).
    pub fn from_bios(key: u16) -> Self {
        let (scan, ascii) = ((key >> 8) as u8, key as u8);
        match (scan, ascii) {
            (_, b'\r') => Self::Enter,
            (_, b'1'..=b'9') => Self::Number(usize::from(ascii - b'1')),
            (0x48, 0 | 0xE0) => Self::Up,
            (0x50, 0 | 0xE0) => Self::Down,
            (0x47, 0 | 0xE0) => Self::Home,
            (0x4F, 0 | 0xE0) => Self::End,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Countdown {
    /// Seconds until the selected entry boots, then the others in order.
    Running(NonZeroU8),
    /// Stopped by a menu key; only Enter or a number boots now.
    Stopped,
}

/// What the menu loop does next.
#[derive(Debug)]
pub enum Step<'a, I> {
    /// Nothing changed.
    Wait,
    /// Draw the menu again.
    Redraw,
    /// The user chose this entry.
    Boot(&'a I),
    /// The countdown ran out: boot the entry at this index, then the
    /// others in order.
    Autoboot(usize),
}

/// One menu line.
pub trait Item {
    fn title(&self) -> &str;
    fn detail(&self) -> &str;
}

pub struct Menu<'a, I> {
    /// At least two entries.
    items: &'a [I],
    selected: usize,
    seconds: NonZeroU8,
    countdown: Countdown,
    /// The entry the user chose last and why it did not boot.
    failure: Option<(usize, String)>,
}

impl<'a, I: Item> Menu<'a, I> {
    /// A menu over `items` counting down from `seconds`; `None` with fewer
    /// than two items, which leave nothing to choose.
    pub fn new(items: &'a [I], seconds: NonZeroU8) -> Option<Self> {
        (items.len() >= 2).then_some(Self {
            items,
            selected: 0,
            seconds,
            countdown: Countdown::Running(seconds),
            failure: None,
        })
    }

    fn last(&self) -> usize {
        self.items.len() - 1
    }

    fn boot(&self, index: usize) -> Step<'a, I> {
        self.items.get(index).map_or(Step::Redraw, Step::Boot)
    }

    /// A menu key stops the countdown and clears a failure message.
    pub fn key(&mut self, key: Key) -> Step<'a, I> {
        if key == Key::Other {
            return Step::Wait;
        }
        self.countdown = Countdown::Stopped;
        self.failure = None;
        match key {
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::Down => self.selected = (self.selected + 1).min(self.last()),
            Key::Home => self.selected = 0,
            Key::End => self.selected = self.last(),
            Key::Enter => return self.boot(self.selected),
            Key::Number(n) if n <= self.last() => {
                self.selected = n;
                return self.boot(n);
            }
            Key::Number(_) | Key::Other => {}
        }
        Step::Redraw
    }

    /// One second passed.
    pub fn tick(&mut self) -> Step<'a, I> {
        let Countdown::Running(left) = self.countdown else {
            return Step::Wait;
        };
        match NonZeroU8::new(left.get() - 1) {
            Some(left) => {
                self.countdown = Countdown::Running(left);
                Step::Redraw
            }
            None => {
                self.countdown = Countdown::Stopped;
                Step::Autoboot(self.selected)
            }
        }
    }

    /// The selected entry, which the user chose, did not boot. Show `why`
    /// and count down again on the next entry, so an unattended machine
    /// still boots.
    pub fn failed(&mut self, why: String) {
        self.failure = Some((self.selected, why));
        self.selected = (self.selected + 1) % self.items.len();
        self.countdown = Countdown::Running(self.seconds);
    }

    /// The menu as an 80x25 text screen.
    pub fn render(&self) -> TextScreen {
        let mut s = Screen(TextScreen::new());
        s.fill(0, BAR);
        s.text(0, 2, BAR, "crabios");
        s.text_right(0, COLS - 2, BAR, "legacy BIOS in Rust");
        s.text(2, BOX_LEFT + 1, HEADING, "Select a boot entry");

        let first = (self.selected + 1).saturating_sub(VISIBLE);
        let shown = self.items.iter().enumerate().skip(first).take(VISIBLE);
        let rows = shown.len();
        s.frame(BOX_TOP, BOX_TOP + rows + 1);
        for (row, (i, item)) in (BOX_TOP + 1..).zip(shown) {
            let (text, dim) = if i == self.selected {
                (SELECTED, SELECTED)
            } else {
                (TEXT, DIM)
            };
            let (left, right) = (BOX_LEFT + 1, BOX_RIGHT - 1);
            for col in left..=right {
                s.put(row, col, b' ', text);
            }
            if i < 9 {
                s.put(row, left + 1, b'1' + i as u8, dim);
            }
            let detail_col = right - 1 - item.detail().chars().count().min(30);
            s.clip(row, detail_col + 1, right - 1, dim, item.detail());
            s.clip(row, left + 4, detail_col - 2, text, item.title());
        }
        if first > 0 {
            s.text(BOX_TOP, BOX_RIGHT - 9, DIM, " more ");
        }
        if first + rows < self.items.len() {
            s.text(BOX_TOP + rows + 1, BOX_RIGHT - 9, DIM, " more ");
        }

        let mut row = BOX_TOP + rows + 3;
        let (left, right) = (BOX_LEFT + 1, BOX_RIGHT);
        let width = right - left + 1;
        let title = |i: usize| self.items.get(i).map_or("", Item::title);
        if let Some((failed, why)) = &self.failure {
            let mut tail = Line::default();
            let _ = write!(tail, " did not boot: {why}");
            let line = titled("", title(*failed), &tail.0, width);
            s.clip(row, left, right, FAILURE, &line.0);
            row += 1;
        }
        if let Countdown::Running(seconds) = self.countdown {
            let mut tail = Line::default();
            let _ = write!(tail, " in {seconds} s. Press a key to stop.");
            let line = titled("Booting ", title(self.selected), &tail.0, width);
            s.clip(row, left, right, COUNTDOWN, &line.0);
        }

        s.fill(ROWS - 1, HELP);
        s.text(
            ROWS - 1,
            2,
            HELP,
            "Up/Down  Select     Enter  Boot     1-9  Boot that entry",
        );
        s.0
    }
}

/// `head`, `title` and `tail` in `width` columns. The title is cut short
/// first, so the text around it stays readable.
fn titled(head: &str, title: &str, tail: &str, width: usize) -> Line {
    let fixed = head.chars().count() + tail.chars().count();
    let room = width.saturating_sub(fixed).max(12);
    let mut line = Line::default();
    let _ = line.write_str(head);
    for c in title.chars().take(room) {
        let _ = line.write_char(c);
    }
    let _ = line.write_str(tail);
    line
}

/// One screen line of text: up to [`COLS`] characters of up to four UTF-8
/// bytes each. [`Screen::clip`] cuts it to the columns it is drawn in.
#[derive(Default)]
struct Line(heapless::String<{ COLS * 4 }>);

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for c in s.chars() {
            self.0.push(c).map_err(|_| core::fmt::Error)?;
        }
        Ok(())
    }
}

struct Screen(TextScreen);

impl Screen {
    fn put(&mut self, row: usize, col: usize, ch: u8, attr: u8) {
        self.0.set(row, col, (u16::from(attr) << 8) | u16::from(ch));
    }

    fn fill(&mut self, row: usize, attr: u8) {
        for col in 0..COLS {
            self.0.set(row, col, blank(attr));
        }
    }

    /// Write `text` from `col` up to column `last` inclusive.
    fn clip(&mut self, row: usize, col: usize, last: usize, attr: u8, text: &str) {
        for (col, c) in (col..=last).zip(text.chars()) {
            self.put(row, col, cp437::from_char(c), attr);
        }
    }

    fn text(&mut self, row: usize, col: usize, attr: u8, text: &str) {
        self.clip(row, col, COLS - 1, attr, text);
    }

    /// Write `text` so that it ends just before column `end`.
    fn text_right(&mut self, row: usize, end: usize, attr: u8, text: &str) {
        let col = end.saturating_sub(text.chars().count());
        self.clip(row, col, end - 1, attr, text);
    }

    /// A single-line box from row `top` to `bottom`.
    fn frame(&mut self, top: usize, bottom: usize) {
        for col in BOX_LEFT + 1..BOX_RIGHT {
            self.put(top, col, 0xC4, DIM);
            self.put(bottom, col, 0xC4, DIM);
        }
        for row in top + 1..bottom {
            self.put(row, BOX_LEFT, 0xB3, DIM);
            self.put(row, BOX_RIGHT, 0xB3, DIM);
        }
        self.put(top, BOX_LEFT, 0xDA, DIM);
        self.put(top, BOX_RIGHT, 0xBF, DIM);
        self.put(bottom, BOX_LEFT, 0xC0, DIM);
        self.put(bottom, BOX_RIGHT, 0xD9, DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec::Vec;

    struct Entry(String);

    impl Item for Entry {
        fn title(&self) -> &str {
            &self.0
        }
        fn detail(&self) -> &str {
            "MBR · NVMe ns1"
        }
    }

    fn entries(n: usize) -> Vec<Entry> {
        (1..=n).map(|i| Entry(format!("entry {i}"))).collect()
    }

    fn seconds(n: u8) -> NonZeroU8 {
        NonZeroU8::new(n).unwrap()
    }

    fn booted<I: Item>(step: Step<'_, I>) -> Option<&str> {
        match step {
            Step::Boot(item) => Some(item.title()),
            Step::Wait | Step::Redraw | Step::Autoboot(_) => None,
        }
    }

    fn row_text(screen: &TextScreen, row: usize) -> String {
        (0..COLS)
            .map(|col| cp437::to_char(screen.get(row, col) as u8))
            .collect()
    }

    #[test]
    fn countdown_boots_unless_a_menu_key_stops_it_and_restarts_after_a_failure() {
        let items = entries(3);
        assert!(Menu::new(&items[..1], seconds(2)).is_none());

        let mut m = Menu::new(&items, seconds(2)).unwrap();
        // Stray serial bytes do not stop the countdown.
        assert!(matches!(m.key(Key::Other), Step::Wait));
        assert!(matches!(m.tick(), Step::Redraw));
        assert!(matches!(m.tick(), Step::Autoboot(0)));
        assert!(matches!(m.tick(), Step::Wait));

        let mut m = Menu::new(&items, seconds(2)).unwrap();
        assert!(matches!(m.key(Key::Down), Step::Redraw));
        assert!(matches!(m.tick(), Step::Wait));
        m.key(Key::Down);
        m.key(Key::Down);
        assert_eq!(booted(m.key(Key::Enter)), Some("entry 3"));
        // After a failed choice the countdown runs again, on the next entry.
        m.failed("entry 3 did not boot".into());
        assert!(matches!(m.tick(), Step::Redraw));
        assert!(matches!(m.tick(), Step::Autoboot(0)));
        assert!(matches!(m.key(Key::Number(3)), Step::Redraw));
        assert_eq!(booted(m.key(Key::Number(1))), Some("entry 2"));
        assert!(matches!(m.key(Key::from_bios(0x4800)), Step::Redraw)); // up
    }

    #[test]
    fn long_lists_scroll_to_keep_the_selection_visible() {
        let items = entries(20);
        let mut m = Menu::new(&items, seconds(5)).unwrap();
        let screen = m.render();
        let status_row = BOX_TOP + VISIBLE + 3;
        assert!(row_text(&screen, BOX_TOP + 1).contains("1  entry 1 "));
        assert!(row_text(&screen, status_row).contains("Booting entry 1 in 5 s."));
        assert_eq!(
            screen.get(BOX_TOP + 1, BOX_LEFT + 1) >> 8,
            u16::from(SELECTED)
        );

        m.key(Key::End);
        let screen = m.render();
        let last = BOX_TOP + VISIBLE;
        assert!(row_text(&screen, last).contains("entry 20"));
        assert!(row_text(&screen, last).contains("MBR · NVMe ns1"));
        assert_eq!(screen.get(last, BOX_LEFT + 1) >> 8, u16::from(SELECTED));
        assert!(row_text(&screen, BOX_TOP).contains(" more "));

        m.failed("kernel load failed".into());
        let screen = m.render();
        assert!(
            row_text(&screen, status_row).contains("entry 20 did not boot: kernel load failed")
        );
        assert!(row_text(&screen, status_row + 1).contains("Booting entry 1 in 5 s."));

        // A long title, in multi-byte UTF-8 too, is cut so the countdown
        // stays readable.
        for title in ["x".repeat(70), "é".repeat(70)] {
            let long = [Entry(title), Entry("short".into())];
            let screen = Menu::new(&long, seconds(3)).unwrap().render();
            assert!(row_text(&screen, BOX_TOP + 5).contains("in 3 s. Press a key to stop."));
        }
    }
}
