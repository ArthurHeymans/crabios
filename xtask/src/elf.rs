//! Minimal ELF64 little-endian reader: section contents and symbol bounds.

use std::ops::Range;

pub struct Section {
    pub addr: u64,
    pub data: Vec<u8>,
}

pub struct Symbol {
    pub addr: u64,
    pub size: u64,
}

pub struct Elf {
    pub sections: Vec<Section>,
    pub symbols: Vec<Symbol>,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;

impl Elf {
    pub fn parse(b: &[u8]) -> Elf {
        assert!(
            b.len() > 64 && &b[..4] == b"\x7fELF" && b[4] == 2,
            "not an ELF64 file"
        );
        let shoff = u64_at(b, 0x28) as usize;
        let shentsize = u16_at(b, 0x3A) as usize;
        let shnum = u16_at(b, 0x3C) as usize;
        let sh = |i: usize| shoff + i * shentsize;

        let mut sections = Vec::new();
        let mut symbols = Vec::new();
        for i in 0..shnum {
            let h = sh(i);
            let ty = u32_at(b, h + 4);
            let addr = u64_at(b, h + 0x10);
            let off = u64_at(b, h + 0x18) as usize;
            let size = u64_at(b, h + 0x20) as usize;
            let entsize = u64_at(b, h + 0x38) as usize;
            if ty == SHT_SYMTAB && entsize >= 24 {
                for s in (off..off + size).step_by(entsize) {
                    let value = u64_at(b, s + 8);
                    let sz = u64_at(b, s + 16);
                    if value != 0 && sz != 0 {
                        symbols.push(Symbol {
                            addr: value,
                            size: sz,
                        });
                    }
                }
            }
            if addr != 0 && ty != SHT_NOBITS {
                sections.push(Section {
                    addr,
                    data: b[off..off + size].to_vec(),
                });
            }
        }
        symbols.sort_by_key(|s| s.addr);
        Elf { sections, symbols }
    }

    /// Bytes of the symbol containing `addr` (or 64 bytes from `addr` if no
    /// sized symbol covers it), clipped to its section.
    pub fn object_at(&self, addr: u64) -> Option<(u64, &[u8])> {
        let sec = self
            .sections
            .iter()
            .find(|s| (s.addr..s.addr + s.data.len() as u64).contains(&addr))?;
        let range: Range<u64> = self
            .symbols
            .iter()
            .find(|s| (s.addr..s.addr + s.size).contains(&addr))
            .map_or(addr..addr + 64, |s| s.addr..s.addr + s.size);
        let start = range.start.max(sec.addr);
        let end = range.end.min(sec.addr + sec.data.len() as u64);
        let data = &sec.data[(start - sec.addr) as usize..(end - sec.addr) as usize];
        Some((start, data))
    }
}
