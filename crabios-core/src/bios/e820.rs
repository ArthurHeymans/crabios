//! E820 physical memory map served by `INT 15h AX=E820h`.
//!
//! The map is built once at init from the platform memory map plus the ranges
//! `crabios` itself occupies. [`build`] produces a sorted, non-overlapping
//! map: where regions overlap, the most restrictive type wins
//! (reserved > ACPI NVS > ACPI reclaimable > RAM), and adjacent ranges of the
//! same type are merged.

use crabefi_memmap::{MemoryRegion, RegionType};
use heapless::Vec;
use spin::Once;

use crate::platform::PhysRange;

/// Maximum number of platform regions accepted.
pub const MAX_PLATFORM_REGIONS: usize = 64;
/// Maximum number of `crabios` reservations.
pub const MAX_RESERVATIONS: usize = 8;
/// Maximum number of entries in the resulting map.
pub const MAX_ENTRIES: usize = 2 * (MAX_PLATFORM_REGIONS + MAX_RESERVATIONS);

/// Only `build` can construct a nonempty map. Allocation relies on its order.
#[derive(Debug)]
pub struct E820Map(Vec<MemoryRegion, MAX_ENTRIES>);

impl core::ops::Deref for E820Map {
    type Target = [MemoryRegion];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub fn ram(map: &[MemoryRegion]) -> impl DoubleEndedIterator<Item = PhysRange> + '_ {
    map.iter()
        .filter(|r| r.region_type == RegionType::Ram)
        .filter_map(|r| PhysRange::from_size(r.base, r.size))
}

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
    protected: Vec<PhysRange, MAX_RESERVATIONS>,
}

static STATE: Once<State> = Once::new();

/// Only these four types can appear in the sanitized map.
fn normalize(ty: RegionType) -> RegionType {
    match ty {
        RegionType::Ram | RegionType::AcpiReclaimable | RegionType::AcpiNvs => ty,
        _ => RegionType::Reserved,
    }
}

fn rank(kind: RegionType) -> u8 {
    match kind {
        RegionType::Ram => 1,
        RegionType::AcpiReclaimable => 2,
        RegionType::AcpiNvs => 3,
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

    let ranges = platform
        .iter()
        .filter_map(|r| {
            let range = PhysRange::new(r.base, r.base.saturating_add(r.size))?;
            Some((range, normalize(r.region_type)))
        })
        .chain(reserved.iter().map(|&r| (r, RegionType::Reserved)));
    // Two endpoints per input. The counts above bound both this vector and
    // the output, which has at most one entry per consecutive pair.
    let mut points: Vec<u64, MAX_ENTRIES> = Vec::new();
    for (range, _) in ranges.clone() {
        let _ = points.push(range.start());
        let _ = points.push(range.end());
    }
    points.sort_unstable();

    let mut map = Vec::<MemoryRegion, MAX_ENTRIES>::new();
    for w in points.windows(2) {
        let Some(span) = PhysRange::new(w[0], w[1]) else {
            continue;
        };
        let Some(region_type) = ranges
            .clone()
            .filter(|(range, _)| range.contains(span))
            .map(|(_, kind)| kind)
            .max_by_key(|&kind| rank(kind))
        else {
            continue;
        };
        if let Some(last) = map.last_mut()
            && last.region_type == region_type
            && last.base + last.size == span.start()
        {
            last.size = span.end() - last.base;
        } else {
            let _ = map.push(MemoryRegion {
                base: span.start(),
                size: span.size(),
                region_type,
            });
        }
    }
    Ok(E820Map(map))
}

/// Install a built E820 map to serve from `INT 15h`, recording
/// `protected` ranges (firmware image and BIOS pool) as owned by crabios.
pub fn install(map: E820Map, protected: Vec<PhysRange, MAX_RESERVATIONS>) {
    log::info!("E820 memory map ({} entries):", map.len());
    for e in map.iter() {
        log::info!(
            "  {:#012x} - {:#012x} ({:?})",
            e.base,
            e.base + e.size,
            e.region_type
        );
    }

    STATE.call_once(|| State { map, protected });
}

pub fn regions() -> &'static E820Map {
    static EMPTY: E820Map = E820Map(Vec::new());
    STATE.get().map_or(&EMPTY, |state| &state.map)
}

pub fn overlaps_crabios(buffer: PhysRange) -> bool {
    STATE
        .get()
        .is_none_or(|state| state.protected.iter().any(|r| r.overlaps(buffer)))
}

/// End of the contiguous RAM block containing `addr` (or `addr` if none).
fn contiguous_ram_end(map: &[MemoryRegion], addr: u64) -> u64 {
    ram(map)
        .find(|r| r.start() <= addr && addr < r.end())
        .map_or(addr, |r| r.end())
}

const MIB: u64 = 1024 * 1024;

/// Sizes reported by `INT 15h AX=E801h`: (KiB of contiguous RAM between 1 MiB
/// and 16 MiB, 64 KiB blocks of contiguous RAM between 16 MiB and 4 GiB).
pub fn e801_sizes_of(map: &[MemoryRegion]) -> (u16, u16) {
    let low_end = contiguous_ram_end(map, MIB).min(16 * MIB);
    let low_kib = low_end.saturating_sub(MIB) / 1024;
    let high_end = contiguous_ram_end(map, 16 * MIB).min(4096 * MIB);
    let high_blocks = high_end.saturating_sub(16 * MIB) / (64 * 1024);
    (low_kib as u16, high_blocks.min(u16::MAX as u64) as u16)
}

/// KiB of contiguous RAM above 1 MiB for `INT 15h AH=88h` (capped at 63 MiB).
pub fn ext_mem_kib_of(map: &[MemoryRegion]) -> u16 {
    let end = contiguous_ram_end(map, MIB).min(64 * MIB);
    (end.saturating_sub(MIB) / 1024) as u16
}

pub fn e801_sizes() -> (u16, u16) {
    e801_sizes_of(regions())
}

pub fn ext_mem_kib() -> u16 {
    ext_mem_kib_of(regions())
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

    use RegionType::{
        AcpiNvs as E820_NVS, AcpiReclaimable as E820_ACPI, Ram as E820_RAM,
        Reserved as E820_RESERVED,
    };

    fn entries(map: &E820Map) -> std::vec::Vec<(u64, u64, RegionType)> {
        map.iter()
            .map(|e| (e.base, e.base + e.size, e.region_type))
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
            assert!(w[0].base + w[0].size <= w[1].base);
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
        assert_eq!(
            build(&platform, &[]).unwrap_err(),
            E820Error::TooManyRegions
        );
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
            for e in map.iter() {
                assert!(PhysRange::from_size(e.base, e.size).is_some());
            }
            for w in map.windows(2) {
                let end = w[0].base + w[0].size;
                assert!(end <= w[1].base, "overlapping output");
                if end == w[1].base {
                    assert_ne!(w[0].region_type, w[1].region_type, "adjacent not merged");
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
                let hit = map.iter().find(|e| e.base <= p && p < e.base + e.size);
                if in_reserved {
                    assert_eq!(
                        hit.map(|e| e.region_type),
                        Some(E820_RESERVED),
                        "point {p:#x} inside a reservation"
                    );
                } else if in_platform {
                    assert!(hit.is_some(), "point {p:#x} lost by build");
                    // Winner selection: most restrictive covering type
                    // (reserved > ACPI NVS > ACPI reclaimable > RAM),
                    // restated here from the module spec as the oracle.
                    fn rank_of(kind: RegionType) -> u8 {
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
                        .map(|r| r.region_type)
                        .max_by_key(|&kind| rank_of(kind));
                    assert_eq!(
                        hit.map(|e| e.region_type),
                        expected,
                        "point {p:#x} has wrong winning type"
                    );
                }
            }
        }
    }
}
