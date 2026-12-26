//! BIOS Data Area keyboard buffer and key translation.
//!
//! Keys from the `crabefi-drivers` keyboards (PS/2, USB HID) and the serial
//! console are translated to PC scan code / ASCII pairs and queued in the
//! standard BDA ring buffer (`0x40:0x1A` head, `0x40:0x1C` tail, buffer bounds
//! at `0x40:0x80`/`0x40:0x82`), so software that reads the BDA directly sees
//! the same keys as `INT 16h`.

use crabefi_drivers::drivers::{keyboard_common, serial};
use crabefi_drivers::time::Timeout;

/// Byte offsets relative to segment `0x40`.
const HEAD: usize = 0x1A;
const TAIL: usize = 0x1C;
const START: usize = 0x80;
const END: usize = 0x82;
pub const DEFAULT_START: u16 = 0x1E;
pub const DEFAULT_END: u16 = 0x3E;

/// Access to the 64 KiB segment `0x40` (the BDA and anything a program
/// relocated the keyboard buffer to).
pub trait Seg40 {
    fn read16(&self, off: usize) -> u16;
    fn write16(&mut self, off: usize, v: u16);
}

/// The real segment `0x40` in identity-mapped low memory.
pub struct PhysSeg40;

impl Seg40 for PhysSeg40 {
    fn read16(&self, off: usize) -> u16 {
        // SAFETY: segment 0x40 (0x400..0x10400) is identity-mapped low RAM.
        unsafe { core::ptr::read_volatile((0x400 + (off & 0xFFFF)) as *const u16) }
    }

    fn write16(&mut self, off: usize, v: u16) {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile((0x400 + (off & 0xFFFF)) as *mut u16, v) }
    }
}

fn bounds(m: &impl Seg40) -> (u16, u16) {
    let (start, end) = (m.read16(START), m.read16(END));
    if start < end && (end - start) >= 4 && start.is_multiple_of(2) && end.is_multiple_of(2) {
        (start, end)
    } else {
        (DEFAULT_START, DEFAULT_END)
    }
}

/// Initialize empty buffer bounds and pointers.
pub fn init(m: &mut impl Seg40) {
    m.write16(START, DEFAULT_START);
    m.write16(END, DEFAULT_END);
    m.write16(HEAD, DEFAULT_START);
    m.write16(TAIL, DEFAULT_START);
}

/// Append a key (`scan << 8 | ascii`). Returns `false` if the buffer is full.
pub fn push(m: &mut impl Seg40, key: u16) -> bool {
    let next = next_tail(m);
    if next == m.read16(HEAD) {
        return false;
    }
    m.write16(m.read16(TAIL) as usize, key);
    m.write16(TAIL, next);
    true
}

fn next_tail(m: &impl Seg40) -> u16 {
    let (start, end) = bounds(m);
    let next = m.read16(TAIL).wrapping_add(2);
    if next >= end { start } else { next }
}

fn is_full(m: &impl Seg40) -> bool {
    next_tail(m) == m.read16(HEAD)
}

/// Next key without removing it.
pub fn peek(m: &impl Seg40) -> Option<u16> {
    let head = m.read16(HEAD);
    (head != m.read16(TAIL)).then(|| m.read16(head as usize))
}

/// Remove and return the next key.
pub fn pop(m: &mut impl Seg40) -> Option<u16> {
    let key = peek(m)?;
    let (start, end) = bounds(m);
    let mut head = m.read16(HEAD).wrapping_add(2);
    if head >= end {
        head = start;
    }
    m.write16(HEAD, head);
    Some(key)
}

/// US-layout set-1 scan codes for ASCII 0x00..0x7F.
#[rustfmt::skip]
static ASCII_SCAN: [u8; 128] = [
    0x03, 0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x0E, 0x0F, 0x24, 0x25, 0x26, 0x1C, 0x31, 0x18, // ^@..^O
    0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C, 0x01, 0x2B, 0x1B, 0x07, 0x0C, // ^P..^_
    0x39, 0x02, 0x28, 0x04, 0x05, 0x06, 0x08, 0x28, 0x0A, 0x0B, 0x09, 0x0D, 0x33, 0x0C, 0x34, 0x35, //  !"#$%&'()*+,-./
    0x0B, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x27, 0x27, 0x33, 0x0D, 0x34, 0x35, // 0-9:;<=>?
    0x03, 0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, // @A-O
    0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C, 0x1A, 0x2B, 0x1B, 0x07, 0x0C, // P-Z[\]^_
    0x29, 0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, // `a-o
    0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C, 0x1A, 0x2B, 0x1B, 0x29, 0x0E, // p-z{|}~DEL
];

/// `scan << 8 | ascii` for an ASCII character.
pub fn ascii_key(ch: u8) -> u16 {
    match ch {
        0x0A | 0x0D => 0x1C0D,
        0x7F => 0x0E08,
        0x1B => 0x011B,
        _ => {
            let scan = ASCII_SCAN.get(ch as usize).copied().unwrap_or(0);
            ((scan as u16) << 8) | ch as u16
        }
    }
}

/// Translate an EFI scan code (as reported by `crabefi-drivers`) to a BIOS key.
fn efi_scan_key(scan: u16) -> Option<u16> {
    let pc = match scan {
        0x01 => 0x48,                              // up
        0x02 => 0x50,                              // down
        0x03 => 0x4D,                              // right
        0x04 => 0x4B,                              // left
        0x05 => 0x47,                              // home
        0x06 => 0x4F,                              // end
        0x07 => 0x52,                              // insert
        0x08 => 0x53,                              // delete
        0x09 => 0x49,                              // page up
        0x0A => 0x51,                              // page down
        0x0B..=0x14 => 0x3B + (scan - 0x0B) as u8, // F1..F10
        0x15 => 0x85,                              // F11
        0x16 => 0x86,                              // F12
        0x17 => return Some(0x011B),               // escape
        _ => return None,
    };
    Some((pc as u16) << 8)
}

fn efi_key(scan: u16, unicode: u16) -> Option<u16> {
    match unicode {
        0 => efi_scan_key(scan),
        1..=0x7F => Some(ascii_key(unicode as u8)),
        _ => None,
    }
}

fn serial_byte(timeout_us: u64) -> Option<u8> {
    let deadline = Timeout::from_us(timeout_us);
    loop {
        if let Some(b) = serial::try_read() {
            return Some(b);
        }
        if deadline.is_expired() {
            return None;
        }
        core::hint::spin_loop();
    }
}

/// Read one key from the serial console, decoding ANSI cursor/editing keys.
fn serial_key() -> Option<u16> {
    let b = serial::try_read()?;
    if b != 0x1B {
        return Some(ascii_key(b));
    }
    // ESC: an escape sequence arrives within a few milliseconds.
    let Some(intro) = serial_byte(5_000) else {
        return Some(0x011B);
    };
    if intro != b'[' && intro != b'O' {
        return Some(0x011B);
    }
    let fin = serial_byte(5_000)?;
    let pc = match fin {
        b'A' => 0x48,
        b'B' => 0x50,
        b'C' => 0x4D,
        b'D' => 0x4B,
        b'H' => 0x47,
        b'F' => 0x4F,
        b'P'..=b'S' => 0x3B + (fin - b'P'), // F1..F4 (ESC O P..S)
        b'2' | b'3' | b'5' | b'6' => {
            let _tilde = serial_byte(5_000);
            match fin {
                b'2' => 0x52,
                b'3' => 0x53,
                b'5' => 0x49,
                _ => 0x51,
            }
        }
        _ => return None,
    };
    Some((pc as u16) << 8)
}

/// Move all pending keys from the keyboard drivers and serial console into
/// the BDA buffer.
pub fn poll_devices() {
    let mut seg = PhysSeg40;
    crabefi_drivers::exec::poll_background();
    while let Some((scan, unicode)) = keyboard_common::try_read_key() {
        if let Some(key) = efi_key(scan, unicode) {
            let _ = push(&mut seg, key);
        }
    }
    // Text pasted into a terminal outruns the 15-key buffer: leave the rest
    // in the UART until a caller has made room.
    while !is_full(&seg)
        && let Some(key) = serial_key()
    {
        let _ = push(&mut seg, key);
    }
}

/// BDA shift flags (`0x40:0x17`, `0x40:0x18`) from the keyboard drivers.
pub fn shift_flags() -> (u8, u8) {
    use keyboard_common::{efi_shift_state as s, efi_toggle_state as t};

    let (shift, toggle) = keyboard_common::get_efi_key_state();
    let mut flags = 0u8;
    let mut ext = 0u8;
    if shift & s::SHIFT_STATE_VALID != 0 {
        if shift & s::RIGHT_SHIFT_PRESSED != 0 {
            flags |= 0x01;
        }
        if shift & s::LEFT_SHIFT_PRESSED != 0 {
            flags |= 0x02;
        }
        if shift & (s::LEFT_CONTROL_PRESSED | s::RIGHT_CONTROL_PRESSED) != 0 {
            flags |= 0x04;
        }
        if shift & (s::LEFT_ALT_PRESSED | s::RIGHT_ALT_PRESSED) != 0 {
            flags |= 0x08;
        }
        if shift & s::LEFT_CONTROL_PRESSED != 0 {
            ext |= 0x01;
        }
        if shift & s::LEFT_ALT_PRESSED != 0 {
            ext |= 0x02;
        }
    }
    if toggle & t::TOGGLE_STATE_VALID != 0 {
        if toggle & t::SCROLL_LOCK_ACTIVE != 0 {
            flags |= 0x10;
        }
        if toggle & t::NUM_LOCK_ACTIVE != 0 {
            flags |= 0x20;
        }
        if toggle & t::CAPS_LOCK_ACTIVE != 0 {
            flags |= 0x40;
        }
    }
    (flags, ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(std::vec::Vec<u8>);

    impl Seg40 for Mem {
        fn read16(&self, off: usize) -> u16 {
            u16::from_le_bytes([self.0[off], self.0[off + 1]])
        }
        fn write16(&mut self, off: usize, v: u16) {
            self.0[off..off + 2].copy_from_slice(&v.to_le_bytes());
        }
    }

    fn mem() -> Mem {
        let mut m = Mem(vec![0; 0x100]);
        init(&mut m);
        m
    }

    #[test]
    fn fifo_order_and_peek() {
        let mut m = mem();
        assert_eq!(peek(&m), None);
        assert!(push(&mut m, 0x1E61));
        assert!(push(&mut m, 0x3062));
        assert_eq!(peek(&m), Some(0x1E61));
        assert_eq!(pop(&mut m), Some(0x1E61));
        assert_eq!(pop(&mut m), Some(0x3062));
        assert_eq!(pop(&mut m), None);
    }

    #[test]
    fn holds_fifteen_keys_and_wraps() {
        let mut m = mem();
        for round in 0..3u16 {
            for i in 0..15 {
                assert!(push(&mut m, round * 100 + i), "push {i}");
            }
            assert!(is_full(&m));
            assert!(!push(&mut m, 0xFFFF), "buffer must be full");
            for i in 0..15 {
                assert_eq!(pop(&mut m), Some(round * 100 + i));
            }
        }
    }

    #[test]
    fn translates_keys() {
        assert_eq!(ascii_key(b'a'), 0x1E61);
        assert_eq!(ascii_key(b'\r'), 0x1C0D);
        assert_eq!(ascii_key(0x7F), 0x0E08);
        assert_eq!(efi_key(0x01, 0), Some(0x4800)); // up arrow
        assert_eq!(efi_key(0x0B, 0), Some(0x3B00)); // F1
        assert_eq!(efi_key(0, 0x263A), None);
    }
}
