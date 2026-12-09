//! E820 physical memory map served by `INT 15h AX=E820h`.
//!
//! The map is built once at init from the platform memory map plus the ranges
//! `crabios` itself occupies. [`build`] produces a sorted, non-overlapping
//! map: where regions overlap, the most restrictive type wins
//! (reserved > ACPI NVS > ACPI reclaimable > RAM), and adjacent ranges of the
//! same type are merged.

use crabefi_memmap::{MemoryRegion, RegionType};
use heapless::Vec;
use spin::Mutex;
use zerocopy::little_endian::{U32, U64};
use zerocopy::{Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::platform::PhysRange;

pub const E820_RAM: u32 = 1;
pub const E820_RESERVED: u32 = 2;
pub const E820_ACPI: u32 = 3;
pub const E820_NVS: u32 = 4;

/// Maximum number of platform regions accepted.
pub const MAX_PLATFORM_REGIONS: usize = 64;
/// Maximum number of `crabios` reservations.
pub const MAX_RESERVATIONS: usize = 8;
/// Maximum number of entries in the resulting map.
pub const MAX_ENTRIES: usize = 2 * (MAX_PLATFORM_REGIONS + MAX_RESERVATIONS);

/// 20-byte E820 address range descriptor returned by `INT 15h AX=E820h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct E820Entry {
    pub base: U64,
    pub length: U64,
    pub kind: U32,
}

impl E820Entry {
    pub const fn new(base: u64, length: u64, kind: u32) -> Self {
        Self {
            base: U64::new(base),
            length: U64::new(length),
            kind: U32::new(kind),
        }
    }

    pub fn end(&self) -> u64 {
        self.base.get().saturating_add(self.length.get())
    }
}

pub type E820Map = Vec<E820Entry, MAX_ENTRIES>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum E820Error {
    /// More platform regions than [`MAX_PLATFORM_REGIONS`].
    TooManyRegions,
    /// More reservations than [`MAX_RESERVATIONS`].
    TooManyReservations,
}

struct State {
    map: E820Map,
    /// Ranges owned by `crabios` (firmware image, heap/DMA pool).
    protected: Vec<(u64, u64), MAX_RESERVATIONS>,
}

static STATE: Mutex<State> = Mutex::new(State {
    map: Vec::new(),
    protected: Vec::new(),
});

fn region_kind(ty: RegionType) -> u32 {
    match ty {
        RegionType::Ram => E820_RAM,
        RegionType::AcpiReclaimable => E820_ACPI,
        RegionType::AcpiNvs => E820_NVS,
        _ => E820_RESERVED,
    }
}

/// Overlap priority: a higher rank wins.
fn rank(kind: u32) -> u8 {
    match kind {
        E820_RAM => 1,
        E820_ACPI => 2,
        E820_NVS => 3,
        _ => 4,
    }
}

/// Build a sanitized E820 map from `platform` regions and `reserved`
/// ranges (always typed `E820_RESERVED`).
pub fn build(platform: &[MemoryRegion], reserved: &[PhysRange]) -> Result<E820Map, E820Error> {
    if platform.len() > MAX_PLATFORM_REGIONS {
        return Err(E820Error::TooManyRegions);
    }
    if reserved.len() > MAX_RESERVATIONS {
        return Err(E820Error::TooManyReservations);
    }

    let mut ranges: Vec<(u64, u64, u32), { MAX_PLATFORM_REGIONS + MAX_RESERVATIONS }> = Vec::new();
    for r in platform {
        let end = r.base.saturating_add(r.size);
        if end > r.base {
            let _ = ranges.push((r.base, end, region_kind(r.region_type)));
        }
    }
    for range in reserved {
        let _ = ranges.push((range.start(), range.end(), E820_RESERVED));
    }

    let mut all: Vec<u64, MAX_ENTRIES> = Vec::new();
    for &(start, end, _) in &ranges {
        let _ = all.push(start);
        let _ = all.push(end);
    }
    all.sort_unstable();
    let mut points: Vec<u64, MAX_ENTRIES> = Vec::new();
    for p in all {
        if points.last() != Some(&p) {
            let _ = points.push(p);
        }
    }

    let mut map = E820Map::new();
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        let kind = ranges
            .iter()
            .filter(|&&(s, e, _)| s <= a && b <= e)
            .map(|&(_, _, k)| k)
            .max_by_key(|&k| rank(k));
        let Some(kind) = kind else {
            continue;
        };
        if let Some(last) = map.last_mut()
            && last.kind.get() == kind
            && last.end() == a
        {
            last.length = U64::new(b - last.base.get());
            continue;
        }
        // Cannot overflow: at most one entry per elementary interval.
        let _ = map.push(E820Entry::new(a, b - a, kind));
    }
    Ok(map)
}

/// Install a built E820 map to serve from `INT 15h`, recording
/// `protected` ranges (firmware image and BIOS pool) as owned by crabios.
pub fn install(map: E820Map, protected: &[PhysRange]) {
    log::info!("E820 memory map ({} entries):", map.len());
    for e in &map {
        log::info!(
            "  {:#012x} - {:#012x} (type {})",
            e.base.get(),
            e.end(),
            e.kind.get()
        );
    }

    let mut st = STATE.lock();
    st.map = map;
    st.protected.clear();
    for range in protected {
        let _ = st.protected.push((range.start(), range.end()));
    }
}

/// Return entry `index` and the continuation index (0 after the last entry).
pub fn get(index: usize) -> Option<(E820Entry, usize)> {
    let st = STATE.lock();
    let entry = *st.map.get(index)?;
    let next = if index + 1 < st.map.len() {
        index + 1
    } else {
        0
    };
    Some((entry, next))
}

/// Whether `[start, end)` overlaps memory owned by `crabios`.
pub fn overlaps_crabios(start: u64, end: u64) -> bool {
    STATE
        .lock()
        .protected
        .iter()
        .any(|&(s, e)| start < e && end > s)
}

/// End of the contiguous RAM block containing `addr` (or `addr` if none).
fn contiguous_ram_end(map: &[E820Entry], addr: u64) -> u64 {
    map.iter()
        .find(|e| e.kind.get() == E820_RAM && e.base.get() <= addr && addr < e.end())
        .map_or(addr, E820Entry::end)
}

const MIB: u64 = 1024 * 1024;

/// Sizes reported by `INT 15h AX=E801h`: (KiB of contiguous RAM between 1 MiB
/// and 16 MiB, 64 KiB blocks of contiguous RAM between 16 MiB and 4 GiB).
pub fn e801_sizes_of(map: &[E820Entry]) -> (u16, u16) {
    let low_end = contiguous_ram_end(map, MIB).min(16 * MIB);
    let low_kib = low_end.saturating_sub(MIB) / 1024;
    let high_end = contiguous_ram_end(map, 16 * MIB).min(4096 * MIB);
    let high_blocks = high_end.saturating_sub(16 * MIB) / (64 * 1024);
    (low_kib as u16, high_blocks.min(u16::MAX as u64) as u16)
}

/// KiB of contiguous RAM above 1 MiB for `INT 15h AH=88h` (capped at 63 MiB).
pub fn ext_mem_kib_of(map: &[E820Entry]) -> u16 {
    let end = contiguous_ram_end(map, MIB).min(64 * MIB);
    (end.saturating_sub(MIB) / 1024) as u16
}

pub fn e801_sizes() -> (u16, u16) {
    e801_sizes_of(&STATE.lock().map)
}

pub fn ext_mem_kib() -> u16 {
    ext_mem_kib_of(&STATE.lock().map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(base: u64, size: u64, region_type: RegionType) -> MemoryRegion {
        MemoryRegion {
            base,
            size,
            region_type,
        }
    }

    fn entries(map: &E820Map) -> std::vec::Vec<(u64, u64, u32)> {
        map.iter()
            .map(|e| (e.base.get(), e.end(), e.kind.get()))
            .collect()
    }

    #[test]
    fn reservations_split_ram_and_never_overlap() {
        let platform = [
            region(0, 0x1000, RegionType::Reserved),
            region(0x1000, 0x9F000, RegionType::Ram),
            region(0xA0000, 0x60000, RegionType::Reserved),
            region(0x10_0000, 0x1FF0_0000, RegionType::Ram),
        ];
        let map = build(
            &platform,
            &[
                PhysRange::new(0x9FC00, 0x10_0000).unwrap(),
                PhysRange::new(0x200_0000, 0x210_0000).unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(
            entries(&map),
            [
                (0, 0x1000, E820_RESERVED),
                (0x1000, 0x9FC00, E820_RAM),
                (0x9FC00, 0x10_0000, E820_RESERVED),
                (0x10_0000, 0x200_0000, E820_RAM),
                (0x200_0000, 0x210_0000, E820_RESERVED),
                (0x210_0000, 0x2000_0000, E820_RAM),
            ]
        );
        for w in map.windows(2) {
            assert!(w[0].end() <= w[1].base.get());
        }
    }

    #[test]
    fn overlapping_platform_regions_take_most_restrictive_type() {
        let platform = [
            region(0, 0x10000, RegionType::Ram),
            region(0x8000, 0x10000, RegionType::AcpiNvs),
            region(0xC000, 0x1000, RegionType::AcpiReclaimable),
        ];
        let map = build(&platform, &[]).unwrap();
        assert_eq!(
            entries(&map),
            [(0, 0x8000, E820_RAM), (0x8000, 0x18000, E820_NVS)]
        );
    }

    #[test]
    fn too_many_regions_is_an_error() {
        let platform = [region(0, 0x1000, RegionType::Ram); MAX_PLATFORM_REGIONS + 1];
        assert_eq!(build(&platform, &[]), Err(E820Error::TooManyRegions));
    }

    #[test]
    fn legacy_sizes_stop_at_holes() {
        let platform = [
            region(0x1000, 0x9E000, RegionType::Ram),
            region(0x10_0000, 0x7F0_0000, RegionType::Ram), // 1 MiB .. 128 MiB
        ];
        // crabios image at 32 MiB splits the RAM above 16 MiB.
        let map = build(
            &platform,
            &[PhysRange::new(0x200_0000, 0x210_0000).unwrap()],
        )
        .unwrap();
        assert_eq!(e801_sizes_of(&map), (15 * 1024, 256));
        assert_eq!(ext_mem_kib_of(&map), 31 * 1024);
    }

    /// Tiny deterministic PRNG (xorshift64*): reproducible model tests
    /// without a dev-dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545F4914F6CDD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn build_output_is_sorted_disjoint_merged_and_covering() {
        const TYPES: [RegionType; 4] = [
            RegionType::Ram,
            RegionType::Reserved,
            RegionType::AcpiReclaimable,
            RegionType::AcpiNvs,
        ];
        let mut rng = Rng(0x00C0FFEE);
        for _ in 0..60 {
            let mut platform = std::vec::Vec::new();
            for _ in 0..(1 + rng.below(10)) {
                platform.push(region(
                    rng.below(64) * 0x1000,
                    (1 + rng.below(32)) * 0x1000,
                    TYPES[rng.below(4) as usize],
                ));
            }
            let mut reserved = std::vec::Vec::new();
            for _ in 0..rng.below(3) {
                let s = rng.below(64) * 0x1000;
                reserved.push((s, s + rng.below(8) * 0x1000));
            }
            let reserved_phys: std::vec::Vec<PhysRange> = reserved
                .iter()
                .filter_map(|&(s, e)| PhysRange::new(s, e))
                .collect();
            let map = build(&platform, &reserved_phys).unwrap();
            for e in &map {
                assert!(e.length.get() > 0);
                assert_eq!(e.end(), e.base.get() + e.length.get());
            }
            for w in map.windows(2) {
                assert!(w[0].end() <= w[1].base.get(), "overlapping output");
                if w[0].end() == w[1].base.get() {
                    assert_ne!(w[0].kind.get(), w[1].kind.get(), "adjacent not merged");
                }
            }
            let mut pts = std::vec::Vec::new();
            for r in &platform {
                pts.push(r.base);
                pts.push(r.base + r.size - 1);
            }
            for &(s, e) in &reserved {
                if e > s {
                    pts.push(s);
                    pts.push(e - 1);
                }
            }
            for p in pts {
                let in_reserved = reserved.iter().any(|&(s, e)| s <= p && p < e);
                let in_platform = platform.iter().any(|r| r.base <= p && p < r.base + r.size);
                let hit = map.iter().find(|e| e.base.get() <= p && p < e.end());
                if in_reserved {
                    assert_eq!(
                        hit.map(|e| e.kind.get()),
                        Some(E820_RESERVED),
                        "point {p:#x} inside a reservation"
                    );
                } else if in_platform {
                    assert!(hit.is_some(), "point {p:#x} lost by build");
                    // Winner selection: most restrictive covering type
                    // (reserved > ACPI NVS > ACPI reclaimable > RAM),
                    // restated here from the module spec as the oracle.
                    fn rank_of(kind: u32) -> u8 {
                        match kind {
                            E820_RAM => 1,
                            E820_ACPI => 2,
                            E820_NVS => 3,
                            _ => 4,
                        }
                    }
                    let expected = platform
                        .iter()
                        .filter(|r| r.base <= p && p < r.base + r.size)
                        .map(|r| region_kind(r.region_type))
                        .max_by_key(|&kind| rank_of(kind));
                    assert_eq!(
                        hit.map(|e| e.kind.get()),
                        expected,
                        "point {p:#x} has wrong winning type"
                    );
                }
            }
        }
    }
}
