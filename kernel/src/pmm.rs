use crate::board::*;
use crate::layout::Layout;
use crate::sync::SpinLock;

/// Number of page colors: how many 4 KB pages fit in one way of the L2.
pub const CACHE_COLORS: usize = (L2_SIZE / L2_WAYS / PAGE_SIZE) as usize; // 16 on the Pi 4
const _: () = assert!(CACHE_COLORS <= 32);

const BITMAP_WORDS: usize = (RAM_SIZE / PAGE_SIZE) as usize / 64;

#[repr(C)]
struct PmmState {
    bitmap: [u64; BITMAP_WORDS], // Bit index i -> word i / 64, bit i % 64.
    base: u64,                   // physical address of page 0 in bitmap
    pages: usize,                // how many pages are tracked
    free: usize,                 // number of free pages
}

impl PmmState {
    fn is_set(&self, i: usize) -> bool {
        (self.bitmap[i / 64] & (1u64 << (i % 64))) != 0
    }

    fn set(&mut self, i: usize, used: bool) {
        let word = i / 64; // which u64 holds bit i
        let mask = 1u64 << (i % 64); // a u64 with only bit (i % 64) set
        if used {
            self.bitmap[word] |= mask; // OR:  force that bit to 1
        } else {
            self.bitmap[word] &= !mask; // AND with the inverted mask: force that bit to 0
        }
    }
}

pub struct Pmm(SpinLock<PmmState>);

pub static PMM: Pmm = Pmm::new();

impl Pmm {
    const fn new() -> Self {
        Pmm(SpinLock::new(PmmState {
            bitmap: [0; BITMAP_WORDS],
            base: 0,
            pages: 0,
            free: 0,
        }))
    }

    // compute range, mark everything free
    pub fn init(&self, layout: &Layout) {
        let mut s = self.0.lock();
        assert!(s.pages == 0, "pmm initialized twice");
        let x = layout.stack_el1.end as u64;
        s.base = (x + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        s.pages = ((RAM_BASE + RAM_SIZE - s.base) / PAGE_SIZE) as usize;
        assert!(s.pages <= BITMAP_WORDS * 64);
        s.free = s.pages;
    }

    // physical addr of first page, or None
    pub fn alloc_pages(&self, count: usize) -> Option<u64> {
        let mut s = self.0.lock(); // exactly one state() call
        if count == 0 || count > s.free {
            // quick rejects
            return None;
        }

        let mut run_start = 0;
        let mut run_len = 0;
        for i in 0..s.pages {
            if s.is_set(i) {
                // used page breaks the run
                run_len = 0;
                run_start = i + 1;
            } else {
                run_len += 1;
                if run_len == count {
                    for j in run_start..run_start + count {
                        s.set(j, true);
                    }
                    s.free -= count;
                    let addr = s.base + run_start as u64 * PAGE_SIZE;
                    unsafe {
                        core::ptr::write_bytes(addr as *mut u8, 0, count * PAGE_SIZE as usize);
                    }
                    return Some(addr);
                }
            }
        }

        None
    }

    /// Allocate one page whose color is in `colors` (bit c set = color c allowed).
    pub fn alloc_page_colored(&self, colors: u32) -> Option<u64> {
        let mut s = self.0.lock();
        for i in 0..s.pages {
            if !s.is_set(i) {
                let addr = s.base + i as u64 * PAGE_SIZE;
                let color = color_of(addr);
                if colors & (1 << color) != 0 {
                    s.free -= 1;
                    s.set(i, true);
                    unsafe {
                        core::ptr::write_bytes(addr as *mut u8, 0, PAGE_SIZE as usize);
                    }
                    return Some(addr);
                }
            }
        }
        None
    }

    pub fn free_pages(&self, addr: u64, count: usize) {
        let mut s = self.0.lock();
        assert!(count > 0, "No pages to free.");
        assert!(addr.is_multiple_of(PAGE_SIZE), "Page is not aligned");
        assert!(addr >= s.base, "Address is below managed range.");
        let start = ((addr - s.base) / PAGE_SIZE) as usize;
        assert!(start + count <= s.pages, "Invalid index.");
        for i in start..start + count {
            assert!(s.is_set(i), "double free or freeing unallocated page");
        }
        for i in start..start + count {
            s.set(i, false);
        }
        s.free += count;
    }

    pub fn stats(&self) -> (usize, usize) {
        let s = self.0.lock();
        (s.pages, s.free)
    }
}

pub fn color_of(pa: u64) -> usize {
    ((pa / PAGE_SIZE) as usize) % CACHE_COLORS
}
