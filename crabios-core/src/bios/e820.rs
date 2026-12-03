//! E820 physical memory map table served by `INT 15h AX=E820h`.

use crabefi_memmap::{MemoryRegion, RegionType};
use heapless::Vec;
use spin::Mutex;
use zerocopy::little_endian::{U32, U64};
use zerocopy::{Immutable, IntoBytes, KnownLayout, Unaligned};

pub const E820_RAM: u32 = 1;
pub const E820_RESERVED: u32 = 2;
pub const E820_ACPI: u32 = 3;
pub const E820_NVS: u32 = 4;

/// 20-byte E820 address range descriptor returned by `INT 15h AX=E820h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct E820Entry {
    pub base: U64,
    pub length: U64,
    pub kind: U32,
}

impl E820Entry {
    const fn new(base: u64, length: u64, kind: u32) -> Self {
        Self {
            base: U64::new(base),
            length: U64::new(length),
            kind: U32::new(kind),
        }
    }
}

static E820_MAP: Mutex<Vec<E820Entry, 64>> = Mutex::new(Vec::new());

fn region_kind(ty: RegionType) -> u32 {
    match ty {
        RegionType::Ram => E820_RAM,
        RegionType::AcpiReclaimable => E820_ACPI,
        RegionType::AcpiNvs => E820_NVS,
        _ => E820_RESERVED,
    }
}

/// Panic-free in-place insertion sort for E820 entries (max 64 entries).
fn sort_entries(entries: &mut [E820Entry]) {
    let mut i = 1;
    while i < entries.len() {
        let mut j = i;
        while j > 0 {
            let (Some(prev), Some(curr)) = (entries.get(j - 1).copied(), entries.get(j).copied())
            else {
                break;
            };
            if prev.base.get() <= curr.base.get() {
                break;
            }
            entries.swap(j - 1, j);
            j -= 1;
        }
        i += 1;
    }
}

/// Carve a reserved range `[res_start, res_end)` out of any `E820_RAM` entries
/// and append a `E820_RESERVED` entry for it.
fn reserve_range(entries: &mut Vec<E820Entry, 64>, res_start: u64, res_end: u64) {
    if res_end <= res_start {
        return;
    }
    let mut updated: Vec<E820Entry, 64> = Vec::new();
    for &entry in entries.iter() {
        let e_start = entry.base.get();
        let e_end = e_start.saturating_add(entry.length.get());
        if entry.kind.get() != E820_RAM || e_end <= res_start || e_start >= res_end {
            let _ = updated.push(entry);
            continue;
        }
        if e_start < res_start {
            let _ = updated.push(E820Entry::new(e_start, res_start - e_start, E820_RAM));
        }
        if e_end > res_end {
            let _ = updated.push(E820Entry::new(res_end, e_end - res_end, E820_RAM));
        }
    }
    let _ = updated.push(E820Entry::new(
        res_start,
        res_end - res_start,
        E820_RESERVED,
    ));
    sort_entries(&mut updated);
    *entries = updated;
}

/// Build the E820 table from the platform memory map, reserving low BIOS areas,
/// `firmware_region`, and `bios_pool`.
pub fn init(platform_map: &[MemoryRegion], firmware_region: (u64, u64), bios_pool: (u64, u64)) {
    let mut entries: Vec<E820Entry, 64> = Vec::new();
    for region in platform_map {
        if region.size == 0 {
            continue;
        }
        let _ = entries.push(E820Entry::new(
            region.base,
            region.size,
            region_kind(region.region_type),
        ));
    }
    sort_entries(&mut entries);

    // Reserve BIOS scratch (0x9E000) + EBDA (0x9FC00..0xA0000) + legacy hole (0xA0000..0x100000).
    reserve_range(&mut entries, 0x0009_E000, 0x0010_0000);
    // Reserve crabios code/data/stack.
    reserve_range(&mut entries, firmware_region.0, firmware_region.1);
    // Reserve crabios DMA/heap pool.
    reserve_range(&mut entries, bios_pool.0, bios_pool.1);

    log::info!("E820 memory map ({} entries):", entries.len());
    for e in &entries {
        log::info!(
            "  {:#012x} - {:#012x} (type {})",
            e.base.get(),
            e.base.get().saturating_add(e.length.get()),
            e.kind.get()
        );
    }

    *E820_MAP.lock() = entries;
}

/// Return entry `index` and whether more entries follow.
pub fn get(index: usize) -> Option<(E820Entry, usize)> {
    let map = E820_MAP.lock();
    let entry = *map.get(index)?;
    let next = if index + 1 < map.len() { index + 1 } else { 0 };
    Some((entry, next))
}

/// Compute conventional extended memory above 1 MiB (in KiB, capped for INT 15h AH=88h / E801h).
pub fn extended_mem_kib_below_16m() -> u16 {
    let map = E820_MAP.lock();
    let mut bytes = 0u64;
    for e in map.iter() {
        let base = e.base.get();
        if e.kind.get() == E820_RAM && (0x0010_0000..0x0100_0000).contains(&base) {
            let end = base.saturating_add(e.length.get()).min(0x0100_0000);
            bytes = bytes.saturating_add(end.saturating_sub(base));
        }
    }
    (bytes / 1024).min(15 * 1024) as u16
}
