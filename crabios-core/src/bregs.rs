//! Register snapshot passed between the 16-bit BIOS shim and 64-bit Rust handlers.

/// Must match the exact layout in `src/shim16.S` (located at physical `0x9E000`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Bregs {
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
    pub flags: u16,
    pub caller_sp: u16,
    pub caller_ss: u16,
    pub vector: u16,
}

const FLAG_CF: u16 = 1 << 0;
const FLAG_ZF: u16 = 1 << 6;

impl Bregs {
    #[inline]
    pub const fn al(&self) -> u8 {
        self.eax as u8
    }

    #[inline]
    pub const fn ah(&self) -> u8 {
        (self.eax >> 8) as u8
    }

    #[inline]
    pub const fn ax(&self) -> u16 {
        self.eax as u16
    }

    #[inline]
    pub fn set_al(&mut self, v: u8) {
        self.eax = (self.eax & !0xFF) | (v as u32);
    }

    #[inline]
    pub fn set_ah(&mut self, v: u8) {
        self.eax = (self.eax & !0xFF00) | ((v as u32) << 8);
    }

    #[inline]
    pub fn set_ax(&mut self, v: u16) {
        self.eax = (self.eax & !0xFFFF) | (v as u32);
    }

    #[inline]
    pub const fn bl(&self) -> u8 {
        self.ebx as u8
    }

    #[inline]
    pub const fn bh(&self) -> u8 {
        (self.ebx >> 8) as u8
    }

    #[inline]
    pub const fn bx(&self) -> u16 {
        self.ebx as u16
    }

    #[inline]
    pub fn set_bx(&mut self, v: u16) {
        self.ebx = (self.ebx & !0xFFFF) | (v as u32);
    }

    #[inline]
    pub const fn cl(&self) -> u8 {
        self.ecx as u8
    }

    #[inline]
    pub const fn ch(&self) -> u8 {
        (self.ecx >> 8) as u8
    }

    #[inline]
    pub const fn cx(&self) -> u16 {
        self.ecx as u16
    }

    #[inline]
    pub fn set_cx(&mut self, v: u16) {
        self.ecx = (self.ecx & !0xFFFF) | (v as u32);
    }

    #[inline]
    pub const fn dl(&self) -> u8 {
        self.edx as u8
    }

    #[inline]
    pub const fn dh(&self) -> u8 {
        (self.edx >> 8) as u8
    }

    #[inline]
    pub const fn dx(&self) -> u16 {
        self.edx as u16
    }

    #[inline]
    pub fn set_dl(&mut self, v: u8) {
        self.edx = (self.edx & !0xFF) | (v as u32);
    }

    #[inline]
    pub fn set_dh(&mut self, v: u8) {
        self.edx = (self.edx & !0xFF00) | ((v as u32) << 8);
    }

    #[inline]
    pub fn set_dx(&mut self, v: u16) {
        self.edx = (self.edx & !0xFFFF) | (v as u32);
    }

    #[inline]
    pub const fn si(&self) -> u16 {
        self.esi as u16
    }

    #[inline]
    pub const fn di(&self) -> u16 {
        self.edi as u16
    }

    #[inline]
    pub fn set_cf(&mut self) {
        self.flags |= FLAG_CF;
    }

    #[inline]
    pub fn clear_cf(&mut self) {
        self.flags &= !FLAG_CF;
    }

    #[inline]
    pub fn set_zf(&mut self) {
        self.flags |= FLAG_ZF;
    }

    #[inline]
    pub fn clear_zf(&mut self) {
        self.flags &= !FLAG_ZF;
    }

    /// Convert a real-mode `seg:off` pair into a flat physical address.
    #[inline]
    pub const fn far_to_phys(seg: u16, off: u16) -> u64 {
        ((seg as u64) << 4) + (off as u64)
    }
}
