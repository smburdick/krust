use crate::board::{RAM_BASE, DEVICE_BASE};
use super::descriptor::*;
use core::cell::UnsafeCell;

pub(super) const PAGE_TABLE_LEN: usize = 512;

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

pub(super) const fn build_l1() -> [u64; PAGE_TABLE_LEN] {
    let mut t = [0u64; PAGE_TABLE_LEN]; // 0 = invalid
    t[0] = DEVICE_BASE | BLOCK | ATTR_IDX_DEVICE | AP_EL1_RW | SH_NONE | AF | PXN | UXN; // device block descriptor
    assert!(t[0] == 0x0060_0000_0000_0401);
    t[1] = RAM_BASE | BLOCK | ATTR_IDX_NORMAL | AP_EL1_RW | SH_INNER | AF | UXN; // ram block descriptor
    assert!(t[1] == 0x0040_0000_4000_0705);
    t
}
