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

// Slot 2 must be unused by the identity map on every board.
const _: () = assert!((DEVICE_BASE >> L1_SHIFT) as usize != ARENA_SLOT);
const _: () = assert!((RAM_BASE >> L1_SHIFT) as usize != ARENA_SLOT);

static ARENA_L2: PageTable = PageTable::new();
static ARENA_L3: [[PageTable; TABLES_PER_CORE]; 3] =
    [const { [const { PageTable::new() }; TABLES_PER_CORE] }; 3];

/// With KRUST_LAYOUT, the experiment and its windows go here too, so that they can lie
/// anywhere: two tables of the same size, after the cores' arenas.
const SHARED_TABLES: usize = 2;
const TABLES_PER_SHARED: usize = if decoder::options::LAYOUT.is_some() {
    let (dem, windows) = (
        core::mem::size_of::<decoder::dem::Dem>(),
        core::mem::size_of::<decoder::window::Windows>(),
    );
    let most = if dem > windows { dem } else { windows };
    most.div_ceil(L2_BLOCK_SIZE as usize)
} else {
    0
};
static SHARED_L3: [[PageTable; TABLES_PER_SHARED]; SHARED_TABLES] =
    [const { [const { PageTable::new() }; TABLES_PER_SHARED] }; SHARED_TABLES];

// All of it has to fit in slot 2's one L2 table.
const _: () = assert!(3 * TABLES_PER_CORE + SHARED_TABLES * TABLES_PER_SHARED <= PAGE_TABLE_LEN);

/// Map `pages` pages, contiguously, at core `core`'s arena address, and return that
/// address. `colors` says for each page, first to last, which colors it may have. Call
/// at boot, before the other cores start: entries go from invalid to valid only, so no
/// TLB maintenance is needed. On failure the pages already allocated are leaked.
pub fn map_arena(core: usize, pages: usize, colors: impl FnMut() -> u32) -> Option<u64> {
    assert!((1..=3).contains(&core), "arenas are for decoder cores 1-3");
    map(
        (core - 1) * TABLES_PER_CORE,
        &ARENA_L3[core - 1],
        pages,
        colors,
    )
}

/// The same for shared table `table` (0 or 1), with KRUST_LAYOUT.
pub fn map_shared(table: usize, pages: usize, colors: impl FnMut() -> u32) -> Option<u64> {
    let slot = 3 * TABLES_PER_CORE + table * TABLES_PER_SHARED;
    map(slot, &SHARED_L3[table], pages, colors)
}

/// Fill `l3`, and hook it into the arenas' L2 table from entry `slot` on, 2 MB each.
fn map(
    slot: usize,
    l3: &'static [PageTable],
    pages: usize,
    mut colors: impl FnMut() -> u32,
) -> Option<u64> {
    assert!(
        pages <= l3.len() * PAGE_TABLE_LEN,
        "more pages than there are L3 tables for"
    );
    for j in 0..pages {
        let pa = PMM.alloc_page_colored(colors())?;
        l3[j / PAGE_TABLE_LEN].set(j % PAGE_TABLE_LEN, page_desc(pa, KERNEL_RW));
    }

    // Hook the tables together: L1 slot 2 -> ARENA_L2 -> these L3 tables, side by
    // side, so that the memory goes on from one into the next.
    for (t, table) in l3.iter().enumerate() {
        ARENA_L2.set(slot + t, table_desc(table.addr()));
    }
    L1_TABLE.set(ARENA_SLOT, table_desc(ARENA_L2.addr()));

    unsafe {
        asm!("dsb ishst", "isb"); // table writes visible to the walker, then refetch
    }
    Some(ARENA_BASE + slot as u64 * L2_BLOCK_SIZE)
}

// The shell's `tables` shows where each page really is, and smoke.py checks that.
//
// TODO(test, P3): with too few pages of a color, map_arena returns None and
// mstream still works, using WORKER_SCRATCH.
