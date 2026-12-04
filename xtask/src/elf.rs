//! Read data-pointer relocations from linked little-endian x86 ELF images.

use std::collections::BTreeMap;
use std::ops::Range;

pub struct Elf {
    pub word_size: usize,
    pub entry: u64,
    data: Vec<Range<u64>>,
    symbols: BTreeMap<u64, u64>,
    pointers: BTreeMap<u64, u64>,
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
const SHT_RELA: u32 = 4;
const SHT_NOBITS: u32 = 8;
const SHT_REL: u32 = 9;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const SHF_MERGE: u64 = 0x10;
const SHF_STRINGS: u64 = 0x20;
const STT_OBJECT: u8 = 1;

struct Section {
    kind: u32,
    flags: u64,
    addr: u64,
    file_offset: usize,
    size: usize,
    info: usize,
    entsize: usize,
}

impl Section {
    fn pointer_data(&self) -> bool {
        self.addr != 0
            && self.kind != SHT_NOBITS
            && self.flags & (SHF_ALLOC | SHF_EXECINSTR | SHF_MERGE | SHF_STRINGS) == SHF_ALLOC
    }

    fn range(&self) -> Range<u64> {
        self.addr..self.addr + self.size as u64
    }

    fn entries(&self) -> impl Iterator<Item = usize> {
        (self.file_offset..self.file_offset + self.size).step_by(self.entsize)
    }
}

impl Elf {
    pub fn parse(b: &[u8]) -> Elf {
        assert!(
            b.starts_with(b"\x7fELF") && b[5] == 1,
            "not a little-endian ELF file"
        );
        let (word_size, shoff_field, shentsize_field, shnum_field) = match b[4] {
            1 => (4, 0x20, 0x2E, 0x30),
            2 => (8, 0x28, 0x3A, 0x3C),
            class => panic!("unsupported ELF class {class}"),
        };
        let word = |off| match word_size {
            4 => u64::from(u32_at(b, off)),
            _ => u64_at(b, off),
        };
        let shoff = word(shoff_field) as usize;
        let shentsize = u16_at(b, shentsize_field) as usize;
        let shnum = u16_at(b, shnum_field) as usize;
        let sections: Vec<_> = (0..shnum)
            .map(|i| {
                let h = shoff + i * shentsize;
                Section {
                    kind: u32_at(b, h + 4),
                    flags: word(h + 8),
                    addr: word(h + 8 + word_size),
                    file_offset: word(h + 8 + 2 * word_size) as usize,
                    size: word(h + 8 + 3 * word_size) as usize,
                    info: u32_at(b, h + 12 + 4 * word_size) as usize,
                    entsize: word(h + 16 + 5 * word_size) as usize,
                }
            })
            .collect();
        let mut symbols = BTreeMap::new();
        let mut pointers = BTreeMap::new();
        for sh in &sections {
            let (sym_min_size, value_field, info_field, index_field) = if word_size == 4 {
                (16, 4, 12, 14)
            } else {
                (24, 8, 4, 6)
            };
            if sh.kind == SHT_SYMTAB && sh.entsize >= sym_min_size {
                for s in sh.entries() {
                    let section_index = usize::from(u16_at(b, s + index_field));
                    if b[s + info_field] & 15 == STT_OBJECT
                        && sections
                            .get(section_index)
                            .is_some_and(Section::pointer_data)
                    {
                        let addr = word(s + value_field);
                        let size = word(s + value_field + word_size);
                        // At an alias prefer the actual backing object. Its bytes
                        // are never treated as pointers without relocations.
                        symbols
                            .entry(addr)
                            .and_modify(|sz: &mut u64| *sz = (*sz).max(size))
                            .or_insert(size);
                    }
                }
            }
            if matches!(sh.kind, SHT_REL | SHT_RELA)
                && sh.entsize >= 2 * word_size
                && let Some(data) = sections.get(sh.info).filter(|s| s.pointer_data())
            {
                for r in sh.entries() {
                    let addr = word(r);
                    let info = word(r + word_size);
                    let kind = if word_size == 4 {
                        info & 0xff
                    } else {
                        info & 0xffff_ffff
                    };
                    // R_386_32 or R_X86_64_64. The final linked word includes
                    // the relocation addend; relative offsets aren't pointers.
                    if kind == 1
                        && data.range().contains(&addr)
                        && (addr - data.addr) as usize + word_size <= data.size
                    {
                        pointers.insert(addr, word(data.file_offset + (addr - data.addr) as usize));
                    }
                }
            }
        }
        assert!(
            !pointers.is_empty(),
            "no data pointer relocations: link with --emit-relocs"
        );
        Elf {
            word_size,
            entry: word(0x18),
            data: sections
                .iter()
                .filter(|s| s.pointer_data())
                .map(Section::range)
                .collect(),
            symbols,
            pointers,
        }
    }

    /// Range of a named data object, or an anonymous object bounded by the
    /// next symbol in the section.
    pub fn object_at(&self, addr: u64) -> Option<Range<u64>> {
        let sec = self.data.iter().find(|s| s.contains(&addr))?;
        if let Some((&start, &len)) = self.symbols.range(sec.start..=addr).next_back() {
            let end = (start + len).min(sec.end);
            if addr < end {
                return Some(start..end);
            }
            if addr == start {
                return None; // A standalone zero-sized object has no pointers.
            }
        }
        let next_symbol = self
            .symbols
            .range(addr + 1..)
            .next()
            .map_or(sec.end, |(&a, _)| a);
        Some(addr..next_symbol.min(sec.end))
    }

    pub fn pointers_in(&self, range: Range<u64>) -> impl Iterator<Item = u64> + '_ {
        self.pointers.range(range).map(|(_, &target)| target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn linked_elf32_and_elf64_follow_relocations_not_literal_words() {
        let dir = std::env::temp_dir().join(format!("crabios-elf-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let src = dir.join("fixture.S");
        fs::write(
            &src,
            r#"
.macro ptr a
.if X86_64
    .quad \a
.else
    .long \a
.endif
.endm
.text
.global _start
_start:
    ret
callback:
    ret
    ptr callback           /* relocation, but in executable bytes */
.section .rodata
    .fill 80, 1, 0          /* anonymous object, larger than 64 bytes */
    ptr callback           /* actual linked callback pointer */
    ptr 0x02000000         /* same value as _start, but no relocation */
.type bytes, @object
bytes:
    ptr 0x02000000
.size bytes, .-bytes
.type empty, @object
empty:
.size empty, 0
"#,
        )
        .unwrap();
        for (as_mode, def, machine, word_size) in [
            ("--32", "X86_64=0", "elf_i386", 4),
            ("--64", "X86_64=1", "elf_x86_64", 8),
        ] {
            let obj = dir.join("fixture.o");
            let bin = dir.join("fixture.elf");
            crate::run(
                Command::new("as")
                    .args([as_mode, "--defsym", def, "-o"])
                    .arg(&obj)
                    .arg(&src),
            );
            crate::run(
                Command::new("ld")
                    .args([
                        "-m",
                        machine,
                        "--emit-relocs",
                        "-Ttext=0x02000000",
                        "--section-start=.rodata=0x03000000",
                        "-o",
                    ])
                    .arg(&bin)
                    .arg(&obj),
            );
            let elf = Elf::parse(&fs::read(bin).unwrap());
            let base = 0x0300_0000;
            let bytes = base + 80 + 2 * word_size as u64;
            assert_eq!(elf.word_size, word_size);
            assert_eq!(elf.entry, 0x0200_0000);
            assert!(elf.object_at(elf.entry + 2).is_none());
            let table = elf.object_at(base).unwrap();
            assert_eq!(table, base..bytes);
            assert_eq!(elf.pointers_in(table).collect::<Vec<_>>(), [elf.entry + 1]);
            let named = elf.object_at(bytes).unwrap();
            assert_eq!(named, bytes..bytes + word_size as u64);
            assert!(elf.pointers_in(named).next().is_none());
        }
    }
}
