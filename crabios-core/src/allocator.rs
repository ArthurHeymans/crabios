//! E820-reserved physical page allocator implementing
//! [`crabefi_drivers::dma::PageAllocator`] plus optional `#[global_allocator]`.
//!
//! Unlike UEFI (where drivers are quiesced at `ExitBootServices`), legacy BIOS
//! drivers remain active after `INT 19h`. All DMA buffers, controller structs,
//! and heap allocations live inside a contiguous E820-reserved RAM region
//! carved out below 4 GiB.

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

struct PoolState {
    base: u64,
    end: u64,
    next: u64,
}

impl PoolState {
    const fn empty() -> Self {
        Self {
            base: 0,
            end: 0,
            next: 0,
        }
    }

    fn alloc(&mut self, pages: u64, range: RangeInclusive<u64>, align: u64) -> Option<u64> {
        if pages == 0 || self.base == 0 {
            return None;
        }
        let bytes = pages.checked_mul(PAGE_SIZE)?;
        let align = align.max(PAGE_SIZE);
        let start = self.next.max(*range.start());
        let aligned = (start.checked_add(align - 1)?) & !(align - 1);
        let last = aligned.checked_add(bytes)?.checked_sub(1)?;
        if last > *range.end() || aligned + bytes > self.end {
            return None;
        }
        self.next = aligned + bytes;
        Some(aligned)
    }
}

struct BiosPageAllocator {
    pool: Mutex<PoolState>,
}

impl PageAllocator for BiosPageAllocator {
    fn allocate_pages(&self, pages: u64, max_address: u64) -> Option<u64> {
        self.pool.lock().alloc(pages, 0..=max_address, PAGE_SIZE)
    }

    fn allocate_pages_in_range(
        &self,
        pages: u64,
        range: RangeInclusive<u64>,
        align: u64,
    ) -> Option<u64> {
        self.pool.lock().alloc(pages, range, align)
    }

    fn free_pages(&self, _address: u64, _pages: u64) -> bool {
        // Bump allocator inside the reserved BIOS pool; short-lived DMA
        // buffers are tiny compared to the 14 MiB pool.
        true
    }
}

static BIOS_PAGE_ALLOCATOR: BiosPageAllocator = BiosPageAllocator {
    pool: Mutex::new(PoolState::empty()),
};

/// Initialize the reserved BIOS heap and DMA page pool at `pool_base`
/// (must be 4 KiB-aligned, below 4 GiB, and marked reserved in E820).
pub fn init(pool_base: u64) {
    assert!(
        pool_base.is_multiple_of(PAGE_SIZE),
        "BIOS pool must be page-aligned"
    );

    #[cfg(feature = "global-allocator")]
    unsafe {
        GLOBAL_HEAP.lock().init(pool_base as *mut u8, HEAP_SIZE);
    }

    let page_pool_base = pool_base + HEAP_SIZE as u64;
    let mut state = BIOS_PAGE_ALLOCATOR.pool.lock();
    state.base = page_pool_base;
    state.next = page_pool_base;
    state.end = page_pool_base + PAGE_POOL_SIZE;
    drop(state);

    crabefi_drivers::dma::set_page_allocator(&BIOS_PAGE_ALLOCATOR);
}
