//! The kernel's page allocator: `kcore::pages::PageAllocator` over the RAM
//! above the kernel image, behind a lock. Pages are zeroed as they're handed
//! out.

use crate::board::*;
use crate::layout::Layout;
use crate::sync::SpinLock;
use kcore::pages::{self, PageAllocator};

/// Number of page colors: how many 4 KB pages fit in one way of the L2.
pub const CACHE_COLORS: usize = (L2_SIZE / L2_WAYS / PAGE_SIZE) as usize; // 16 on the Pi 4
const _: () = assert!(CACHE_COLORS <= 32);
const _: () = assert!(PAGE_SIZE == pages::PAGE_SIZE);

const BITMAP_WORDS: usize = (RAM_SIZE / PAGE_SIZE) as usize / 64;

pub struct Pmm(SpinLock<PageAllocator<BITMAP_WORDS>>);

pub static PMM: Pmm = Pmm::new();

impl Pmm {
    const fn new() -> Self {
        Pmm(SpinLock::new(PageAllocator::new()))
    }

    /// Everything from the end of the kernel image to the end of RAM is free.
    pub fn init(&self, layout: &Layout) {
        let end = RAM_BASE + RAM_SIZE;
        self.0.lock().init(layout.stack_el1.end as u64, end);
    }

    /// Physical address of the first of `count` zeroed pages in a row, or None.
    pub fn alloc_pages(&self, count: usize) -> Option<u64> {
        let addr = self.0.lock().alloc(count)?;
        unsafe { zero(addr, count) };
        Some(addr)
    }

    /// Allocate one zeroed page whose color is in `colors` (bit c set =
    /// color c allowed).
    pub fn alloc_page_colored(&self, colors: u32) -> Option<u64> {
        let addr = self.0.lock().alloc_colored(colors, CACHE_COLORS)?;
        unsafe { zero(addr, 1) };
        Some(addr)
    }

    pub fn free_pages(&self, addr: u64, count: usize) {
        self.0.lock().free(addr, count);
    }

    /// (pages in all, pages free)
    pub fn stats(&self) -> (usize, usize) {
        self.0.lock().stats()
    }
}

/// Safety: `count` pages from `addr` on, identity-mapped, just allocated and
/// not in use by anyone.
unsafe fn zero(addr: u64, count: usize) {
    core::ptr::write_bytes(addr as *mut u8, 0, count * PAGE_SIZE as usize);
}

pub fn color_of(pa: u64) -> usize {
    pages::color_of(pa, CACHE_COLORS)
}

// TODO(test, P3): pages come back zeroed: `alloc`, `poke`, `free`, `alloc`
// again and `peek` (smoke.py). The allocator itself is tested in kcore.
