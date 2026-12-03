//! Minimal `zerocopy` coreboot table parser (memory map + forward tag).

use crabefi_memmap::{MemoryRegion, RegionType};
use heapless::Vec;
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

const LB_HEADER_SIGNATURE: [u8; 4] = *b"LBIO";
const LB_TAG_MEMORY: u32 = 0x0001;
const LB_TAG_FORWARD: u32 = 0x0011;

const LB_MEM_RAM: u32 = 1;
const LB_MEM_ACPI: u32 = 3;
const LB_MEM_NVS: u32 = 4;

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbHeader {
    signature: [u8; 4],
    header_bytes: U32,
    header_checksum: U32,
    table_bytes: U32,
    table_checksum: U32,
    table_entries: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbRecord {
    tag: U32,
    size: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbForward {
    tag: U32,
    size: U32,
    forward: U64,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbMemoryRange {
    start: U64,
    size: U64,
    kind: U32,
}

/// Locate the coreboot table header (checking `hint`, then `0x0000..0x1000` and `0xF0000..0x100000`).
fn find_header(hint: u64) -> Option<u64> {
    let check = |addr: u64| -> bool {
        if addr == 0 {
            return false;
        }
        // SAFETY: Scanning known coreboot table locations in identity-mapped RAM.
        let bytes = unsafe {
            core::slice::from_raw_parts(addr as *const u8, core::mem::size_of::<LbHeader>())
        };
        let Ok((hdr, _)) = LbHeader::read_from_prefix(bytes) else {
            return false;
        };
        hdr.signature == LB_HEADER_SIGNATURE
            && hdr.header_bytes.get() >= 24
            && hdr.table_bytes.get() > 0
    };

    if check(hint) {
        return Some(hint);
    }
    for base in [0x0000_0000u64, 0x000F_0000u64] {
        for off in (0..0x1000u64).step_by(16) {
            if check(base + off) {
                return Some(base + off);
            }
        }
    }
    None
}

/// Parse coreboot's memory map into up to 64 [`MemoryRegion`] entries.
pub fn parse_memory_map(hint: u64) -> Vec<MemoryRegion, 64> {
    let mut regions: Vec<MemoryRegion, 64> = Vec::new();
    let Some(mut hdr_addr) = find_header(hint) else {
        return regions;
    };

    // Follow at most 4 forwarding records.
    for _ in 0..4 {
        // SAFETY: `hdr_addr` validated by `find_header`.
        let hdr_bytes = unsafe {
            core::slice::from_raw_parts(hdr_addr as *const u8, core::mem::size_of::<LbHeader>())
        };
        let Ok((hdr, _)) = LbHeader::read_from_prefix(hdr_bytes) else {
            break;
        };

        let table_start = hdr_addr + hdr.header_bytes.get() as u64;
        let table_end = table_start + hdr.table_bytes.get() as u64;
        let mut cursor = table_start;
        let mut forwarded = None;

        while cursor + 8 <= table_end {
            let rec_bytes = unsafe { core::slice::from_raw_parts(cursor as *const u8, 8) };
            let Ok((rec, _)) = LbRecord::read_from_prefix(rec_bytes) else {
                break;
            };
            let rec_size = rec.size.get();
            if rec_size < 8 || cursor + rec_size as u64 > table_end {
                break;
            }

            match rec.tag.get() {
                LB_TAG_FORWARD if rec_size >= 16 => {
                    let fwd_bytes = unsafe { core::slice::from_raw_parts(cursor as *const u8, 16) };
                    if let Ok((fwd, _)) = LbForward::read_from_prefix(fwd_bytes) {
                        forwarded = Some(fwd.forward.get());
                    }
                }
                LB_TAG_MEMORY => {
                    let mut entry_off = 8usize;
                    let entry_size = core::mem::size_of::<LbMemoryRange>();
                    while entry_off + entry_size <= rec_size as usize {
                        let e_bytes = unsafe {
                            core::slice::from_raw_parts(
                                (cursor + entry_off as u64) as *const u8,
                                entry_size,
                            )
                        };
                        if let Ok((range, _)) = LbMemoryRange::read_from_prefix(e_bytes) {
                            let region_type = match range.kind.get() {
                                LB_MEM_RAM => RegionType::Ram,
                                LB_MEM_ACPI => RegionType::AcpiReclaimable,
                                LB_MEM_NVS => RegionType::AcpiNvs,
                                _ => RegionType::Reserved,
                            };
                            let _ = regions.push(MemoryRegion {
                                base: range.start.get(),
                                size: range.size.get(),
                                region_type,
                            });
                        }
                        entry_off += entry_size;
                    }
                }
                _ => {}
            }

            cursor += rec_size as u64;
        }

        if let Some(next) = forwarded {
            hdr_addr = next;
        } else {
            break;
        }
    }

    regions
}
