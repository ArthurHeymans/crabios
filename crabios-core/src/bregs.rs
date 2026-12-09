//! Register frame passed between the 16-bit BIOS shim and Rust handlers.
//!
//! The shim builds this frame on the *caller's* real-mode stack, including
//! the `IP, CS, FLAGS` interrupt frame (see `shim16.S`, `common_int`), then
//! stages an aligned copy at the top of crabios's reserved dispatch stack
//! before calling [`crate::dispatch::crabios_dispatch`].
//! The staged copy is written back to the caller's stack before returning to
//! real mode (including before yielding with interrupts enabled).
//! Because every invocation gets its own frame, BIOS calls made from inside a
//! hardware interrupt handler (e.g. a hooked `INT 1Ch`) or while another call
//! is yielding do not clobber each other's state.

/// Must match the push order in `src/shim16.S` (`common_int`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bregs {
    /// Caller's A20 state (2 = enabled, 0 = disabled), restored on return.
    pub a20: u16,
    /// Set by a handler to make the shim briefly enable interrupts in real
    /// mode and re-dispatch the same call (used by blocking services).
    pub resume: u16,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub ebp: u32,
    pub ds: u16,
    pub es: u16,
    pub fs: u16,
    pub gs: u16,
    /// Interrupt vector that entered the shim.
    pub vector: u16,
    /// The caller's `IRET` frame. Changes to `flags` are returned to the caller.
    pub ip: u16,
    pub cs: u16,
    pub flags: u16,
}

const _: () = assert!(core::mem::size_of::<Bregs>() == 0x30);
const _: () = assert!(core::mem::offset_of!(Bregs, eax) == 0x04);
const _: () = assert!(core::mem::offset_of!(Bregs, ds) == 0x20);
const _: () = assert!(core::mem::offset_of!(Bregs, vector) == 0x28);
const _: () = assert!(core::mem::offset_of!(Bregs, flags) == 0x2E);

const FLAG_CF: u16 = 1 << 0;
const FLAG_ZF: u16 = 1 << 6;

macro_rules! reg8 {
    ($get_lo:ident, $get_hi:ident, $set_lo:ident, $set_hi:ident, $field:ident) => {
        #[inline]
        pub const fn $get_lo(&self) -> u8 {
            self.$field as u8
        }
        #[inline]
        pub const fn $get_hi(&self) -> u8 {
            (self.$field >> 8) as u8
        }
        #[inline]
        pub fn $set_lo(&mut self, v: u8) {
            self.$field = (self.$field & !0xFF) | v as u32;
        }
        #[inline]
        pub fn $set_hi(&mut self, v: u8) {
            self.$field = (self.$field & !0xFF00) | ((v as u32) << 8);
        }
    };
}

macro_rules! reg16 {
    ($get:ident, $set:ident, $field:ident) => {
        #[inline]
        pub const fn $get(&self) -> u16 {
            self.$field as u16
        }
        #[inline]
        pub fn $set(&mut self, v: u16) {
            self.$field = (self.$field & !0xFFFF) | v as u32;
        }
    };
}

// Register accessors are a complete shim-ABI surface: firmware handlers
// use the subset their services need, host tests exercise the rest.
#[allow(dead_code)]
impl Bregs {
    reg8!(al, ah, set_al, set_ah, eax);
    reg8!(bl, bh, set_bl, set_bh, ebx);
    reg8!(cl, ch, set_cl, set_ch, ecx);
    reg8!(dl, dh, set_dl, set_dh, edx);
    reg16!(ax, set_ax, eax);
    reg16!(bx, set_bx, ebx);
    reg16!(cx, set_cx, ecx);
    reg16!(dx, set_dx, edx);
    reg16!(si, set_si, esi);
    reg16!(di, set_di, edi);
    reg16!(bp, set_bp, ebp);

    #[inline]
    pub fn set_cf(&mut self) {
        self.flags |= FLAG_CF;
    }

    #[inline]
    pub fn clear_cf(&mut self) {
        self.flags &= !FLAG_CF;
    }

    #[inline]
    pub const fn cf(&self) -> bool {
        self.flags & FLAG_CF != 0
    }

    #[inline]
    pub fn set_zf(&mut self) {
        self.flags |= FLAG_ZF;
    }

    #[inline]
    pub fn clear_zf(&mut self) {
        self.flags &= !FLAG_ZF;
    }

    #[inline]
    pub const fn zf(&self) -> bool {
        self.flags & FLAG_ZF != 0
    }

    /// Ask the shim to yield to real-mode interrupts and call the handler
    /// again with the unchanged register frame.
    #[inline]
    pub fn request_resume(&mut self) {
        self.resume = 1;
    }

    /// Convert a real-mode `seg:off` pair into a flat physical address.
    #[inline]
    pub const fn far_to_phys(seg: u16, off: u16) -> u64 {
        ((seg as u64) << 4) + (off as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_registers_round_trip() {
        let mut r = Bregs {
            eax: 0xDEAD_BEEF,
            ..Default::default()
        };
        assert_eq!(r.ax(), 0xBEEF);
        assert_eq!(r.ah(), 0xBE);
        assert_eq!(r.al(), 0xEF);
        r.set_ah(0x12);
        r.set_al(0x34);
        assert_eq!(r.eax, 0xDEAD_1234);
        r.set_ax(0x5678);
        assert_eq!(r.eax, 0xDEAD_5678);
    }

    #[test]
    fn flags() {
        let mut r = Bregs::default();
        r.set_cf();
        r.set_zf();
        assert!(r.cf() && r.zf());
        r.clear_cf();
        assert!(!r.cf() && r.zf());
    }

    #[test]
    fn far_pointer() {
        assert_eq!(Bregs::far_to_phys(0xF000, 0xFFF0), 0xFFFF0);
        assert_eq!(Bregs::far_to_phys(0xFFFF, 0xFFFF), 0x10FFEF);
    }
}
