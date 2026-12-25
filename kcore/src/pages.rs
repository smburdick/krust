//! The physical page allocator: which pages are free, and which to hand out.
//! The kernel's pmm.rs owns the one allocator, with a lock around it, and
//! zeroes the pages; nothing here touches the memory itself.
//!
//! **Colors.** Where an address lands in the L2 cache depends on some of its
//! low bits. The ones above the page offset are the page's color, so pages of
//! different colors never compete for the same cache sets.

use decoder::options::Layout;
use decoder::rng::XorShift64;

pub const PAGE_SIZE: u64 = 4096;

/// Tracks up to `WORDS * 64` pages, one bit each (1 = in use).
#[repr(C)]
pub struct PageAllocator<const WORDS: usize> {
    bitmap: [u64; WORDS], // Bit index i -> word i / 64, bit i % 64.
    base: u64,            // physical address of page 0 in bitmap
    pages: usize,         // how many pages are tracked
    free: usize,          // number of free pages
}

impl<const WORDS: usize> PageAllocator<WORDS> {
    /// No pages, until `init`. `const`, so it can live in a static.
    pub const fn new() -> Self {
        Self {
            bitmap: [0; WORDS],
            base: 0,
            pages: 0,
            free: 0,
        }
    }

    /// Manage the whole pages in `start..end`, all free to begin with.
    pub fn init(&mut self, start: u64, end: u64) {
        assert!(self.pages == 0, "pmm initialized twice");
        self.base = (start + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        self.pages = (end.saturating_sub(self.base) / PAGE_SIZE) as usize;
        assert!(self.pages <= WORDS * 64, "more pages than the bitmap holds");
        self.free = self.pages;
    }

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

    /// `count` pages in a row: the address of the first, or None if there's
    /// no such run (or `count` is 0).
    pub fn alloc(&mut self, count: usize) -> Option<u64> {
        if count == 0 || count > self.free {
            // quick rejects
            return None;
        }

        let mut run_start = 0;
        let mut run_len = 0;
        for i in 0..self.pages {
            if self.is_set(i) {
                // used page breaks the run
                run_len = 0;
                run_start = i + 1;
            } else {
                run_len += 1;
                if run_len == count {
                    for j in run_start..run_start + count {
                        self.set(j, true);
                    }
                    self.free -= count;
                    return Some(self.base + run_start as u64 * PAGE_SIZE);
                }
            }
        }
        None
    }

    /// One page whose color is in `mask` (bit c set = color c allowed), out
    /// of `colors` colors in all.
    pub fn alloc_colored(&mut self, mask: u32, colors: usize) -> Option<u64> {
        for word in 0..self.pages.div_ceil(64) {
            // Thousands of pages are asked for one by one. Don't look at each of those
            // before it again.
            if self.bitmap[word] == u64::MAX {
                continue;
            }
            for i in word * 64..(word * 64 + 64).min(self.pages) {
                let addr = self.base + i as u64 * PAGE_SIZE;
                if !self.is_set(i) && mask & (1 << color_of(addr, colors)) != 0 {
                    self.free -= 1;
                    self.set(i, true);
                    return Some(addr);
                }
            }
        }
        None
    }

    /// Give back `count` pages from `addr` on. Panics, changing nothing, if
    /// they aren't all pages it had handed out.
    pub fn free(&mut self, addr: u64, count: usize) {
        assert!(count > 0, "No pages to free.");
        assert!(addr.is_multiple_of(PAGE_SIZE), "Page is not aligned");
        assert!(addr >= self.base, "Address is below managed range.");
        let start = ((addr - self.base) / PAGE_SIZE) as usize;
        assert!(
            count <= self.pages && start <= self.pages - count,
            "Invalid index."
        );
        for i in start..start + count {
            assert!(self.is_set(i), "double free or freeing unallocated page");
        }
        for i in start..start + count {
            self.set(i, false);
        }
        self.free += count;
    }

    /// (pages tracked, pages free)
    pub fn stats(&self) -> (usize, usize) {
        (self.pages, self.free)
    }
}

impl<const WORDS: usize> Default for PageAllocator<WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

/// The colors for the pages of one table, first to last, in a `Layout` that is new on
/// every boot. Where a page lies matters only through its color: that decides which
/// sets of the L2 cache it uses.
pub struct Colors {
    layout: Layout,
    colors: usize,
    rng: XorShift64,
    /// `Shift`: the color of the next page.
    next: usize,
}

impl Colors {
    /// For table number `table` of the layout that `seed` stands for, with `colors`
    /// colors in all. The tables of a layout have nothing to do with each other.
    pub fn new(layout: Layout, seed: u64, table: usize, colors: usize) -> Self {
        // Seeds that are close together must not give layouts that are alike: mix the
        // bits (SplitMix64).
        let mut x = seed.wrapping_add((table as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let mut rng = XorShift64::new((x ^ (x >> 31)).max(1));
        let next = Self::draw(&mut rng, colors);
        Self {
            layout,
            colors,
            rng,
            next,
        }
    }

    /// The next page's color, as a mask for `alloc_colored`.
    pub fn next_mask(&mut self) -> u32 {
        let color = self.next;
        self.next = match self.layout {
            Layout::Shift => (color + 1) % self.colors,
            Layout::Scatter => Self::draw(&mut self.rng, self.colors),
        };
        1 << color
    }

    fn draw(rng: &mut XorShift64, colors: usize) -> usize {
        ((rng.next_u64() >> 32) as usize) % colors
    }
}

/// The color of the page at physical address `pa`, of `colors` in all.
pub fn color_of(pa: u64, colors: usize) -> usize {
    ((pa / PAGE_SIZE) as usize) % colors
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const BASE: u64 = 0x73_5000; // as on the Pi: color 5, not 0

    /// `n` free pages from BASE on.
    fn pages(n: u64) -> PageAllocator<16> {
        let mut a = PageAllocator::new();
        a.init(BASE, BASE + n * PAGE_SIZE);
        a
    }
    fn page(i: u64) -> u64 {
        BASE + i * PAGE_SIZE
    }

    #[test]
    fn init_keeps_only_whole_pages() {
        let mut a: PageAllocator<16> = PageAllocator::new();
        assert_eq!(a.alloc(1), None); // nothing before init
        a.init(0x1001, 0x5fff); // 0x2000, 0x3000 and 0x4000 are whole
        assert_eq!(a.stats(), (3, 3));
        assert_eq!(a.alloc(1), Some(0x2000));
        let mut a: PageAllocator<16> = PageAllocator::new();
        a.init(0x5001, 0x5002); // no room for any
        assert_eq!(a.stats(), (0, 0));
    }

    #[test]
    fn alloc_finds_a_run_between_used_pages() {
        let mut a = pages(100);
        assert_eq!(a.alloc(0), None);
        assert_eq!(a.alloc(10), Some(page(0)));
        assert_eq!(a.alloc(5), Some(page(10)));
        assert_eq!(a.alloc(10), Some(page(15)));
        a.free(page(10), 5); // a hole of 5
        assert_eq!(a.alloc(6), Some(page(25)), "too big for the hole");
        assert_eq!(a.alloc(5), Some(page(10)), "fits it exactly");
        assert_eq!(a.stats(), (100, 100 - 31));
        // 69 pages are left, in one run at the end
        assert_eq!(a.alloc(70), None);
        assert_eq!(a.alloc(69), Some(page(31)));
        assert_eq!(a.stats(), (100, 0));
        assert_eq!(a.alloc(1), None);
    }

    /// Enough free pages in all, but not in a row.
    #[test]
    fn a_run_must_be_in_one_piece() {
        let mut a = pages(9);
        a.alloc(9).unwrap();
        for i in [0, 1, 3, 4, 6, 7] {
            a.free(page(i), 1);
        }
        assert_eq!(a.stats(), (9, 6));
        assert_eq!(a.alloc(3), None);
        assert_eq!(a.alloc(2), Some(page(0)));
    }

    /// Thousands of random allocations and frees, against a plain set of
    /// pages: nothing is ever handed out twice, and the counts stay right.
    #[test]
    fn matches_a_simple_model() {
        let n = 200;
        let mut a = pages(n);
        let mut used: BTreeSet<u64> = BTreeSet::new();
        let mut held: Vec<(u64, u64)> = vec![]; // (address, count)
        let mut rng = decoder::rng::XorShift64::new(5);
        for _ in 0..20_000 {
            let r = rng.next_u64() >> 20;
            if r % 5 < 3 {
                let (got, count) = if r & 1 == 0 {
                    let count = 1 + r / 10 % 8;
                    (a.alloc(count as usize), count)
                } else {
                    let mask = (r / 10 % 0xffff) as u32 + 1;
                    let got = a.alloc_colored(mask, 16);
                    if let Some(p) = got {
                        assert_ne!(mask & (1 << color_of(p, 16)), 0, "wrong color");
                    }
                    (got, 1)
                };
                if let Some(p) = got {
                    for i in 0..count {
                        assert!(used.insert(p + i * PAGE_SIZE), "handed out twice");
                    }
                    assert!(p >= BASE && p + count * PAGE_SIZE <= page(n));
                    held.push((p, count));
                }
            } else if !held.is_empty() {
                let (p, count) = held.swap_remove(r as usize / 10 % held.len());
                a.free(p, count as usize);
                for i in 0..count {
                    used.remove(&(p + i * PAGE_SIZE));
                }
            }
            assert_eq!(a.stats(), (n as usize, n as usize - used.len()));
        }
    }

    /// The Pi's arenas: three cores, four colors each. Each core only gets
    /// its own colors, and when those run out it gets nothing, though there
    /// are plenty of others left.
    #[test]
    fn colors() {
        assert_eq!(color_of(0, 16), 0);
        assert_eq!(color_of(0x1fff, 16), 1); // the offset doesn't matter
        assert_eq!(color_of(0x1_0000, 16), 0); // 16 pages on: the same color
        assert_eq!(color_of(BASE, 16), 5);

        let mut a = pages(16 * 10); // 10 pages of every color
        for mask in [0x00f0u32, 0x0f00, 0xf000] {
            let mut got = BTreeSet::new();
            while let Some(p) = a.alloc_colored(mask, 16) {
                assert_ne!(mask & (1 << color_of(p, 16)), 0);
                assert!(got.insert(p));
            }
            assert_eq!(got.len(), 4 * 10, "every page of those colors, once");
        }
        assert_eq!(a.stats(), (160, 40)); // only colors 0 to 3 are left
        assert_eq!(a.alloc_colored(0, 16), None); // no color allowed
        assert!(a.alloc_colored(1, 16).is_some());
    }

    #[test]
    #[should_panic(expected = "double free")]
    fn double_free() {
        let mut a = pages(10);
        a.alloc(3).unwrap();
        a.free(page(0), 3);
        a.free(page(0), 3);
    }
    #[test]
    #[should_panic(expected = "double free")]
    fn free_too_many() {
        let mut a = pages(10);
        a.alloc(3).unwrap();
        a.free(page(0), 4); // the fourth was never handed out
    }
    #[test]
    #[should_panic(expected = "below managed range")]
    fn free_below() {
        pages(10).free(BASE - PAGE_SIZE, 1);
    }
    #[test]
    #[should_panic(expected = "Invalid index")]
    fn free_past_the_end() {
        let mut a = pages(10);
        a.alloc(10).unwrap();
        a.free(page(9), 2);
    }
    #[test]
    #[should_panic(expected = "Invalid index")]
    fn free_a_huge_count() {
        let mut a = pages(10);
        a.alloc(10).unwrap();
        a.free(page(1), usize::MAX); // must not wrap around
    }
    #[test]
    #[should_panic(expected = "not aligned")]
    fn free_unaligned() {
        pages(10).free(BASE + 1, 1);
    }
    #[test]
    #[should_panic(expected = "initialized twice")]
    fn init_twice() {
        pages(10).init(0, 0x1000);
    }
    #[test]
    #[should_panic(expected = "more pages than the bitmap")]
    fn too_many_pages() {
        pages(16 * 64 + 1);
    }

    /// Finding a page by skipping full words gives the same one as looking at every
    /// page, whatever is taken, up to the last page of a word that isn't all there.
    #[test]
    fn the_lowest_free_page_of_a_color() {
        let mut rng = XorShift64::new(5);
        for n in [1, 63, 64, 65, 200, 640] {
            let mut a = pages(n);
            let mut taken = std::collections::BTreeSet::new();
            loop {
                let mask = (rng.next_u64() >> 40) as u32 & 0xFFFF;
                let want = (0..n)
                    .map(|i| BASE + i * PAGE_SIZE)
                    .find(|p| !taken.contains(p) && mask & (1 << color_of(*p, 16)) != 0);
                assert_eq!(a.alloc_colored(mask, 16), want, "{n} pages, mask {mask:#x}");
                match want {
                    Some(p) => taken.insert(p),
                    None if taken.len() as u64 == n => break,
                    None => continue,
                };
                // now and then one comes back, and is the lowest again
                if rng.next_u64().is_multiple_of(5) {
                    let p = *taken.iter().nth(taken.len() / 2).unwrap();
                    a.free(p, 1);
                    taken.remove(&p);
                }
            }
            assert_eq!(a.stats(), (n as usize, 0));
        }
    }

    /// The first `n` colors drawn for a table.
    fn drawn(layout: Layout, seed: u64, table: usize, n: usize) -> Vec<u32> {
        let mut c = Colors::new(layout, seed, table, 16);
        (0..n).map(|_| c.next_mask().trailing_zeros()).collect()
    }

    /// Shifted: one color after the other, as in memory that is all in one piece, from a
    /// start that any color can be.
    #[test]
    fn a_shifted_table_stays_in_one_piece() {
        let mut starts = [0; 16];
        for seed in 0..1_600 {
            for table in 0..5 {
                let c = drawn(Layout::Shift, seed, table, 40);
                assert!(c.windows(2).all(|w| w[1] == (w[0] + 1) % 16), "{c:?}");
                starts[c[0] as usize] += 1;
            }
        }
        // 500 each if it were quite even
        assert!(starts.iter().all(|n| (400..600).contains(n)), "{starts:?}");
    }

    /// Scattered: every color equally often, and no page says anything about the next.
    #[test]
    fn a_scattered_table_is_all_over_the_place() {
        let c = drawn(Layout::Scatter, 7, 0, 64_000);
        let mut count = [0; 16];
        let mut step = [0; 16];
        for w in c.windows(2) {
            count[w[0] as usize] += 1;
            step[(w[1] + 16 - w[0]) as usize % 16] += 1;
        }
        for n in count.iter().chain(&step) {
            assert!((3_700..4_300).contains(n), "{count:?} {step:?}");
        }
    }

    /// The same seed is the same layout. Another seed, or another table, isn't, not even
    /// the next number.
    #[test]
    fn a_seed_stands_for_a_layout() {
        for layout in [Layout::Shift, Layout::Scatter] {
            let of = |seed, table| drawn(layout, seed, table, 20);
            assert_eq!(of(3, 1), of(3, 1));
            let same = (0..1_000).filter(|&s| of(s, 0) == of(s + 1, 0)).count();
            let twins = (0..1_000).filter(|&s| of(s, 0) == of(s, 1)).count();
            let most = if layout == Layout::Shift { 100 } else { 0 }; // 1 in 16 by chance
            assert!(same <= most && twins <= most, "{layout:?}: {same}, {twins}");
            for seed in [0, u64::MAX] {
                of(seed, 0); // no seed is a bad one
            }
        }
    }

    /// With an allocator: a table gets the colors that were drawn for it, no page twice.
    #[test]
    fn a_table_gets_its_colors() {
        for layout in [Layout::Shift, Layout::Scatter] {
            let mut a = pages(1_000);
            let mut seen = std::collections::BTreeSet::new();
            for table in 0..3 {
                let want = drawn(layout, 9, table, 200);
                let mut masks = Colors::new(layout, 9, table, 16);
                for color in want {
                    let p = a.alloc_colored(masks.next_mask(), 16).unwrap();
                    assert_eq!(color_of(p, 16), color as usize);
                    assert!(seen.insert(p));
                }
            }
        }
    }
}
