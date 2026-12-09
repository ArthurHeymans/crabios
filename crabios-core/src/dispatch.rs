//! BIOS interrupt dispatcher invoked by the 16-bit shim trampoline.

use crate::bios::{int1a, int09, int10, int13, int15, int16, int19};
use crate::bregs::Bregs;

/// Interrupt vectors the shim can deliver. `Bregs.vector` stays a raw `u16`
/// because it is part of the `repr(C)` frame shared with `shim16.S`, but
/// dispatching goes through this decoded enum so handlers are matched on
/// meaning, and anything else falls through to the unknown-vector path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vector {
    KeyboardIrq,
    Video,
    Disk,
    System,
    Keyboard,
    Boot,
    Time,
}

impl Vector {
    fn from_raw(raw: u16) -> Option<Self> {
        Some(match raw {
            0x09 => Vector::KeyboardIrq,
            0x10 => Vector::Video,
            0x13 => Vector::Disk,
            0x15 => Vector::System,
            0x16 => Vector::Keyboard,
            0x19 => Vector::Boot,
            0x1A => Vector::Time,
            _ => return None,
        })
    }
}

/// Called in 32-bit protected mode or 64-bit long mode with interrupts
/// disabled. `regs` is the aligned copy of the caller's register frame.
pub extern "C" fn crabios_dispatch(regs: &mut Bregs) {
    match Vector::from_raw(regs.vector) {
        Some(Vector::KeyboardIrq) => int09::handle(),
        Some(Vector::Video) => int10::handle(regs),
        Some(Vector::Disk) => int13::handle(regs),
        Some(Vector::System) => int15::handle(regs),
        Some(Vector::Keyboard) => int16::handle(regs),
        Some(Vector::Boot) => int19::boot(),
        Some(Vector::Time) => int1a::handle(regs),
        None => {
            log::debug!(
                "Unhandled BIOS INT {:#04x} AX={:#06x}",
                regs.vector,
                regs.ax()
            );
            regs.set_cf();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_known_vectors_only() {
        assert_eq!(Vector::from_raw(0x10), Some(Vector::Video));
        assert_eq!(Vector::from_raw(0x1A), Some(Vector::Time));
        assert_eq!(Vector::from_raw(0x1B), None);
        assert_eq!(Vector::from_raw(0x0000), None);
    }

    #[test]
    fn unknown_vector_sets_carry() {
        let mut regs = Bregs {
            vector: 0x42,
            ..Default::default()
        };
        crabios_dispatch(&mut regs);
        assert!(regs.cf());
    }
}
