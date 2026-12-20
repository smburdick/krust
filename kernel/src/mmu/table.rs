use super::descriptor::*;
use crate::board::{DEVICE_BASE, PAGE_SIZE, RAM_BASE, RAM_SIZE};
use crate::layout::Layout;
use core::cell::UnsafeCell;

pub(super) const PAGE_TABLE_LEN: usize = 512;
pub(super) const L2_BLOCK_SIZE: u64 = 2 * 1024 * 1024; // L2 entry
pub(super) const L1_SHIFT: u32 = 30; // each L1 entry covers 1 GB

#[repr(C, align(4096))]
pub(super) struct PageTable(UnsafeCell<[u64; PAGE_TABLE_LEN]>);

// Safety: tables are written only during boot, on one core,
// before MMU is enabled, and never modified afterwards.
unsafe impl Sync for PageTable {}

impl PageTable {
    pub(super) const fn new() -> Self {
        Self(UnsafeCell::new([0; PAGE_TABLE_LEN]))
    }

    pub(super) fn set(&self, index: usize, desc: u64) {
        unsafe {
            (*self.0.get())[index] = desc;
        }
    }

    pub(super) fn addr(&self) -> u64 {
        self.0.get() as u64
    }
}

pub(super) static L1_TABLE: PageTable = PageTable::new();
pub(super) static L2_TABLE: PageTable = PageTable::new();
pub(super) static L3_TABLE: PageTable = PageTable::new();

pub(super) fn build_tables(l: &Layout) {
    assert!(
        (l.stack_el1.end as u64) <= RAM_BASE + L2_BLOCK_SIZE,
        "kernel image exceeds the first 2 MB covered by L3"
    );
    L1_TABLE.set(
        (DEVICE_BASE >> L1_SHIFT) as usize,
        block_desc(DEVICE_BASE, DEVICE),
    );
    L1_TABLE.set((RAM_BASE >> L1_SHIFT) as usize, table_desc(L2_TABLE.addr()));
    L2_TABLE.set(0, table_desc(L3_TABLE.addr()));
    for i in 1..(RAM_SIZE / L2_BLOCK_SIZE) as usize {
        L2_TABLE.set(
            i,
            block_desc(RAM_BASE + i as u64 * L2_BLOCK_SIZE, KERNEL_RW),
        );
    }
    for i in 0..PAGE_TABLE_LEN {
        let pa = RAM_BASE + i as u64 * PAGE_SIZE;
        match attrs_for(pa, l) {
            Some(a) => L3_TABLE.set(i, page_desc(pa, a)),
            None => L3_TABLE.set(i, 0),
        }
    }
}

fn attrs_for(pa: u64, l: &Layout) -> Option<u64> {
    let a = pa as usize;
    if l.text.contains(a) {
        Some(KERNEL_TEXT)
    } else if l.rodata.contains(a) {
        Some(KERNEL_RO)
    } else if l.guard.contains(a) {
        None // guard page: leave unmapped
    } else {
        Some(KERNEL_RW) // .data, .bss, stack, free RAM
    }
}
