use crate::board::{DEVICE_BASE, RAM_BASE};
use crate::mmu::table::{PageTable, L1_SHIFT, L1_TABLE, L2_BLOCK_SIZE, PAGE_TABLE_LEN};
use crate::pmm::PMM;
use core::arch::asm;
use kcore::paging::{page_desc, table_desc, KERNEL_RW};

const ARENA_SLOT: usize = 2; // L1 slot 2: virtual 0x8000_0000..0xBFFF_FFFF
const ARENA_BASE: u64 = (ARENA_SLOT as u64) << L1_SHIFT;
/// L3 tables (so L2 entries, of 2 MB each) per core: enough for a decoder's working
/// memory. Two for the usual 3.3 MB, 14 if `decoder::LARGE`.
const TABLES_PER_CORE: usize =
    core::mem::size_of::<decoder::sim::Scratch>().div_ceil(L2_BLOCK_SIZE as usize);
const ARENA_STRIDE: u64 = TABLES_PER_CORE as u64 * L2_BLOCK_SIZE;

// Slot 2 must be unused by the identity map on every board.
const _: () = assert!((DEVICE_BASE >> L1_SHIFT) as usize != ARENA_SLOT);
const _: () = assert!((RAM_BASE >> L1_SHIFT) as usize != ARENA_SLOT);

static ARENA_L2: PageTable = PageTable::new();
static ARENA_L3: [[PageTable; TABLES_PER_CORE]; 3] =
    [const { [const { PageTable::new() }; TABLES_PER_CORE] }; 3];

/// Map `pages` pages of the given colors, contiguously, at core `core`'s
/// arena address, and return that address. Call at boot, before the other
/// cores start: entries go from invalid to valid only, so no TLB maintenance
/// is needed. On failure the pages already allocated are leaked.
pub fn map_arena(core: usize, colors: u32, pages: usize) -> Option<u64> {
    assert!((1..=3).contains(&core), "arenas are for decoder cores 1-3");
    assert!(
        pages <= TABLES_PER_CORE * PAGE_TABLE_LEN,
        "more than a core's L3 tables can map (TABLES_PER_CORE)"
    );

    let l3 = &ARENA_L3[core - 1];
    for j in 0..pages {
        let pa = PMM.alloc_page_colored(colors)?;
        l3[j / PAGE_TABLE_LEN].set(j % PAGE_TABLE_LEN, page_desc(pa, KERNEL_RW));
    }

    // Hook the tables together: L1 slot 2 -> ARENA_L2 -> this core's L3 tables,
    // side by side, so that the arena goes on from one into the next.
    for (t, table) in l3.iter().enumerate() {
        ARENA_L2.set((core - 1) * TABLES_PER_CORE + t, table_desc(table.addr()));
    }
    L1_TABLE.set(ARENA_SLOT, table_desc(ARENA_L2.addr()));

    unsafe {
        asm!("dsb ishst", "isb"); // table writes visible to the walker, then refetch
    }
    Some(ARENA_BASE + (core as u64 - 1) * ARENA_STRIDE)
}

// TODO(test, P1): check each whole arena, page by page: translate every page
// and confirm that its color is in that core's mask, and that no physical page
// appears twice, within an arena or across them. The paper will say that the
// decoder cores share no L2 cache sets; so far that was only checked with `at`
// on a few addresses. (A shell command could do it, and smoke.py run it.)
//
// TODO(test, P3): with too few pages of a color, map_arena returns None and
// mstream still works, using WORKER_SCRATCH.
