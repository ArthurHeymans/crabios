//! E820-reserved physical page allocator implementing
//! [`crabefi_drivers::dma::PageAllocator`] plus optional `#[global_allocator]`.
//!
//! Unlike UEFI (where drivers are quiesced at `ExitBootServices`), legacy BIOS
//! drivers remain active after `INT 19h`, and some allocate DMA buffers per
//! transfer (e.g. xHCI bulk transfers). All DMA buffers, controller structs
//! and heap allocations live in a contiguous E820-reserved RAM region below
//! 4 GiB; DMA pages are tracked in a bitmap so freed buffers are reused.

use core::ops::RangeInclusive;

use crabefi_drivers::dma::{PAGE_SIZE, PageAllocator};
use spin::Mutex;

#[cfg(feature = "global-allocator")]
#[global_allocator]
static GLOBAL_HEAP: linked_list_allocator::LockedHeap = linked_list_allocator::LockedHeap::empty();

/// Size of the Rust heap carved out of the reserved BIOS pool (2 MiB).
pub const HEAP_SIZE: usize = 2 * 1024 * 1024;
/// Size of the DMA/driver page pool carved out of reserved RAM (14 MiB).
pub const PAGE_POOL_SIZE: u64 = 14 * 1024 * 1024;
/// Total reserved pool size (16 MiB).
pub const TOTAL_POOL_SIZE: u64 = HEAP_SIZE as u64 + PAGE_POOL_SIZE;

const POOL_PAGES: usize = (PAGE_POOL_SIZE / PAGE_SIZE) as usize;
const BITMAP_WORDS: usize = POOL_PAGES.div_ceil(64);

/// First-fit page allocator over a fixed pool, one bit per page.
///
/// Typestate: a fresh pool is [`Uninitialized`] and the only transition is
/// [`PagePool<Uninitialized>::init`], which consumes it and yields a
/// [`Ready`] pool. Allocation/freeing exist only on `Ready`, so there is no
/// `base == 0` sentinel state to guard against at runtime.
pub struct PagePool<S = Ready> {
    state: S,
    /// Bit set = page allocated.
    used: [u64; BITMAP_WORDS],
}

/// Pool created but not yet placed at a physical base address.
pub struct Uninitialized;

/// Pool placed at its (nonzero, page-aligned) physical base.
pub struct Ready {
    base: u64,
}

impl PagePool<Uninitialized> {
    pub const fn new() -> Self {
        Self {
            state: Uninitialized,
            used: [0; BITMAP_WORDS],
        }
    }

    /// Place the pool at `base` (must be nonzero and page-aligned).
    ///
    /// # Panics
    /// Panics if `base` is zero or misaligned: this transition is the
    /// one place the invariant can be enforced, and silently accepting a
    /// bad base would let the pool hand out page zero in release builds.
    pub fn init(self, base: u64) -> PagePool<Ready> {
        assert!(
            base != 0 && base.is_multiple_of(PAGE_SIZE),
            "page pool base must be nonzero and page-aligned"
        );
        PagePool {
            state: Ready { base },
            used: [0; BITMAP_WORDS],
        }
    }
}

impl Default for PagePool<Uninitialized> {
    fn default() -> Self {
        Self::new()
    }
}

impl PagePool<Ready> {
    fn is_used(&self, page: usize) -> bool {
        self.used
            .get(page / 64)
            .is_some_and(|w| w & (1 << (page % 64)) != 0)
    }

    fn set_range(&mut self, first: usize, count: usize, used: bool) {
        for page in first..first + count {
            if let Some(w) = self.used.get_mut(page / 64) {
                if used {
                    *w |= 1 << (page % 64);
                } else {
                    *w &= !(1 << (page % 64));
                }
            }
        }
    }

    // Host-test-only accounting view (model tests); not used by the
    // firmware allocation paths.
    #[cfg(test)]
    pub fn free_pages(&self) -> usize {
        (0..POOL_PAGES).filter(|&p| !self.is_used(p)).count()
    }

    /// Allocate `pages` contiguous pages whose physical range lies within
    /// `range` and starts on an `align` boundary.
    pub fn alloc(&mut self, pages: u64, range: RangeInclusive<u64>, align: u64) -> Option<u64> {
        if pages == 0 || pages > POOL_PAGES as u64 {
            return None;
        }
        let count = pages as usize;
        let align = align.max(PAGE_SIZE);
        if !align.is_power_of_two() {
            return None;
        }
        let bytes = pages * PAGE_SIZE;
        let base = self.state.base;

        let mut page = 0usize;
        while page + count <= POOL_PAGES {
            let addr = base + page as u64 * PAGE_SIZE;
            let aligned = addr.checked_next_multiple_of(align)?;
            if aligned != addr {
                page += ((aligned - addr) / PAGE_SIZE) as usize;
                continue;
            }
            if addr < *range.start() {
                page += (range.start() - addr).div_ceil(PAGE_SIZE) as usize;
                continue;
            }
            if addr + bytes - 1 > *range.end() {
                return None;
            }
            match (page..page + count).find(|&p| self.is_used(p)) {
                Some(busy) => page = busy + 1,
                None => {
                    self.set_range(page, count, true);
                    return Some(addr);
                }
            }
        }
        None
    }

    /// Free `pages` pages at `address`. Returns `false` (and changes nothing)
    /// unless the whole range is currently allocated from this pool.
    pub fn free(&mut self, address: u64, pages: u64) -> bool {
        let base = self.state.base;
        if pages == 0 || address < base || !(address - base).is_multiple_of(PAGE_SIZE) {
            return false;
        }
        let first = ((address - base) / PAGE_SIZE) as usize;
        let count = pages as usize;
        if first.checked_add(count).is_none_or(|end| end > POOL_PAGES)
            || (first..first + count).any(|p| !self.is_used(p))
        {
            return false;
        }
        self.set_range(first, count, false);
        true
    }
}

struct BiosPageAllocator {
    /// Assigned once by [`init`] (before registration with
    /// `crabefi-drivers`); the trait methods report failure rather than
    /// panicking if called before that, which cannot happen in practice
    /// because registration itself happens in `init`.
    pool: spin::Once<Mutex<PagePool<Ready>>>,
}

impl BiosPageAllocator {
    fn pool(&self) -> Option<&Mutex<PagePool<Ready>>> {
        self.pool.get()
    }
}

// SAFETY: allocations come from a nonzero, identity-mapped pool of RAM that
// is E820-reserved for crabios and never handed to anyone else; the bitmap
// makes every allocation exclusive until it is freed, and `PagePool::alloc`
// honours the requested size, alignment and range.
unsafe impl PageAllocator for BiosPageAllocator {
    fn allocate_pages(&self, pages: u64, max_address: u64) -> Option<u64> {
        self.pool()?.lock().alloc(pages, 0..=max_address, PAGE_SIZE)
    }

    fn allocate_pages_in_range(
        &self,
        pages: u64,
        range: RangeInclusive<u64>,
        align: u64,
    ) -> Option<u64> {
        self.pool()?.lock().alloc(pages, range, align)
    }

    unsafe fn free_pages(&self, address: u64, pages: u64) -> bool {
        match self.pool() {
            Some(pool) => pool.lock().free(address, pages),
            None => false,
        }
    }
}

static BIOS_PAGE_ALLOCATOR: BiosPageAllocator = BiosPageAllocator {
    pool: spin::Once::new(),
};

/// Initialize the reserved BIOS heap and DMA page pool at `pool_base`
/// (must be 4 KiB-aligned, below 4 GiB, and marked reserved in E820).
pub fn init(pool_base: u64) {
    debug_assert!(pool_base.is_multiple_of(PAGE_SIZE));

    #[cfg(feature = "global-allocator")]
    // SAFETY: `pool_base..pool_base + HEAP_SIZE` is reserved RAM owned by
    // crabios for the rest of the firmware lifetime and used by nothing else.
    unsafe {
        GLOBAL_HEAP.lock().init(pool_base as *mut u8, HEAP_SIZE);
    }

    BIOS_PAGE_ALLOCATOR.pool.call_once(|| {
        Mutex::new(PagePool::<Uninitialized>::new().init(pool_base + HEAP_SIZE as u64))
    });

    if !crabefi_drivers::dma::set_page_allocator(&BIOS_PAGE_ALLOCATOR) {
        log::warn!("A DMA page allocator was already registered; keeping it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1000_0000;

    fn pool() -> PagePool<Ready> {
        PagePool::<Uninitialized>::new().init(BASE)
    }

    #[test]
    fn freed_pages_are_reused() {
        let mut p = pool();
        let total = p.free_pages();
        // Far more transfers than the pool could hold without freeing.
        for _ in 0..10 * POOL_PAGES {
            let a = p.alloc(17, 0..=u64::MAX, PAGE_SIZE).unwrap();
            assert!(p.free(a, 17));
        }
        assert_eq!(p.free_pages(), total);
    }

    #[test]
    fn respects_alignment_and_range() {
        let mut p = pool();
        let _ = p.alloc(1, 0..=u64::MAX, PAGE_SIZE).unwrap();
        let a = p.alloc(2, 0..=u64::MAX, 0x10000).unwrap();
        assert_eq!(a % 0x10000, 0);
        let lo = BASE + 0x40_0000;
        let b = p.alloc(1, lo..=lo + 0xFFFF, PAGE_SIZE).unwrap();
        assert!(b >= lo && b + PAGE_SIZE - 1 <= lo + 0xFFFF);
        assert_eq!(p.alloc(1, 0..=BASE - 1, PAGE_SIZE), None);
    }

    #[test]
    fn rejects_bogus_frees() {
        let mut p = pool();
        let a = p.alloc(4, 0..=u64::MAX, PAGE_SIZE).unwrap();
        assert!(!p.free(a + 1, 1));
        assert!(!p.free(a, 5));
        assert!(!p.free(BASE - PAGE_SIZE, 1));
        assert!(p.free(a, 4));
        assert!(!p.free(a, 4));
    }

    #[test]
    fn exhaustion_returns_none() {
        let mut p = pool();
        assert!(
            p.alloc(POOL_PAGES as u64, 0..=u64::MAX, PAGE_SIZE)
                .is_some()
        );
        assert_eq!(p.alloc(1, 0..=u64::MAX, PAGE_SIZE), None);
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
    fn alloc_free_matches_model() {
        let mut rng = Rng(0xBAD_C0DE);
        let mut p = pool();
        let mut live: std::vec::Vec<(u64, u64)> = std::vec::Vec::new();
        let mut used_pages = 0u64;
        for _ in 0..500 {
            if live.is_empty() || rng.below(10) < 6 {
                let pages = 1 + rng.below(8);
                let align = [PAGE_SIZE, 0x1_0000, 0x10_0000][rng.below(3) as usize];
                let result = p.alloc(pages, 0..=u64::MAX, align);
                if let Some(a) = result {
                    assert_eq!(a % align, 0);
                    assert!(a >= BASE);
                    assert!(a + pages * PAGE_SIZE <= BASE + PAGE_POOL_SIZE);
                    for &(x, n) in &live {
                        assert!(
                            a + pages * PAGE_SIZE <= x || x + n * PAGE_SIZE <= a,
                            "allocation {a:#x}+{pages} overlaps {x:#x}+{n}"
                        );
                    }
                    live.push((a, pages));
                    used_pages += pages;
                } else {
                    // Oracle: `None` is only acceptable when no aligned
                    // placement inside the pool is disjoint from `live`.
                    let step = align.max(PAGE_SIZE);
                    let mut addr = BASE;
                    let mut exists = false;
                    while addr + pages * PAGE_SIZE <= BASE + PAGE_POOL_SIZE {
                        let disjoint = live.iter().all(|&(x, n)| {
                            addr + pages * PAGE_SIZE <= x || x + n * PAGE_SIZE <= addr
                        });
                        if disjoint {
                            exists = true;
                            break;
                        }
                        addr += step;
                    }
                    assert!(
                        !exists,
                        "alloc({pages}, align={align:#x}) returned None but a placement exists"
                    );
                }
            } else {
                let i = rng.below(live.len() as u64) as usize;
                let (a, n) = live.swap_remove(i);
                assert!(p.free(a, n));
                used_pages -= n;
                assert!(!p.free(a, n), "double free accepted");
            }
            assert_eq!(p.free_pages() as u64, POOL_PAGES as u64 - used_pages);
        }
    }
}
