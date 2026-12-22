//! Page-table entries: their format, and which permissions each page of the
//! kernel gets. The tables themselves, and the registers that point to them,
//! are in the kernel's mmu.

use crate::layout::Layout;

// Stage 1 translation table descriptor fields (4 KB granule).
// The same fields appear at every level, so L1 blocks, L2 blocks and
// L3 pages all build on these.

pub const MT_DEVICE: u64 = 0; // MAIR slot for device memory
pub const MT_NORMAL: u64 = 1; // MAIR slot for normal memory

pub const BLOCK: u64 = 0b01; // bits 1:0   block descriptor (L1/L2)
pub const ATTR_IDX_DEVICE: u64 = MT_DEVICE << 2; // bits 4:2   MAIR index 0: Device-nGnRnE
pub const ATTR_IDX_NORMAL: u64 = MT_NORMAL << 2; // bits 4:2   MAIR index 1: Normal, write-back
pub const AP_EL1_RW: u64 = 0b00 << 6; // bits 7:6   EL1 read/write, EL0 no access
pub const SH_NONE: u64 = 0b00 << 8; // bits 9:8   non-shareable (ignored for Device)
pub const SH_INNER: u64 = 0b11 << 8; // bits 9:8   inner shareable
pub const AF: u64 = 1 << 10; // bit 10     access flag (must be set)
pub const PXN: u64 = 1 << 53; // bit 53     no execution at EL1
pub const UXN: u64 = 1 << 54; // bit 54     no execution at EL0

pub const AP_EL1_RO: u64 = 0b10 << 6; // bits 7:6  EL1 read-only, EL0 no access
pub const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000; // bits 47:12 output address

pub const KERNEL_TEXT: u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RO | UXN;
pub const KERNEL_RO: u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RO | PXN | UXN;
pub const KERNEL_RW: u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RW | PXN | UXN;
pub const DEVICE: u64 = ATTR_IDX_DEVICE | SH_NONE | AF | AP_EL1_RW | PXN | UXN;

// Descriptor type bits (bits 1:0). TABLE and PAGE share a value: what 0b11
// means depends on the level. At L1/L2 it points to the next table; at L3 it
// is a page. At L3, 0b01 (BLOCK) is INVALID.
pub const TABLE: u64 = 0b11; // L1/L2: next-level table
pub const PAGE: u64 = 0b11; // L3: 4 KB page

const ALIGN_4K: u64 = 0xFFF; // low 12 bits must be zero
const ALIGN_2M: u64 = 0x1F_FFFF; // low 21 bits must be zero

/// L1/L2 entry pointing to the next-level table at `next` (4 KB aligned).
pub const fn table_desc(next: u64) -> u64 {
    assert!(next & ALIGN_4K == 0, "table address not 4 KB aligned");
    (next & ADDR_MASK) | TABLE
}

/// L1/L2 block mapping `addr` with `attrs`. 2 MB alignment is required at L2;
/// a 1 GB-aligned L1 address satisfies it too.
pub const fn block_desc(addr: u64, attrs: u64) -> u64 {
    assert!(addr & ALIGN_2M == 0, "block address not 2 MB aligned");
    (addr & ADDR_MASK) | attrs | BLOCK
}

/// L3 page mapping `addr` (4 KB aligned) with `attrs`.
pub const fn page_desc(addr: u64, attrs: u64) -> u64 {
    assert!(addr & ALIGN_4K == 0, "page address not 4 KB aligned");
    (addr & ADDR_MASK) | attrs | PAGE
}

// Compile-time checks against hand-computed descriptors.
const _: () = assert!(page_desc(0x4008_0000, KERNEL_TEXT) == 0x0040_0000_4008_0787);
const _: () = assert!(page_desc(0x400a_3000, KERNEL_RO) == 0x0060_0000_400a_3787);
const _: () = assert!(page_desc(0x400a_e000, KERNEL_RW) == 0x0060_0000_400a_e707);
const _: () = assert!(block_desc(0x4020_0000, KERNEL_RW) == 0x0060_0000_4020_0705);
const _: () = assert!(block_desc(0, DEVICE) == 0x0060_0000_0000_0401);

/// The attributes of the page at physical address `pa`, or None to leave it
/// unmapped. No page is both writable and executable.
pub fn attrs_for(pa: u64, l: &Layout) -> Option<u64> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Region;

    const P: usize = 4096;

    /// What a page's attributes allow at EL1.
    fn writable(a: u64) -> bool {
        a & (0b10 << 6) == 0 // AP[2] = 0
    }
    fn executable(a: u64) -> bool {
        a & PXN == 0
    }

    /// A small kernel at 0x80000 (as on the Pi), sections in linker.ld's
    /// order: 3 pages of .text, 2 .rodata, 1 .data, 4 .bss, the guard page,
    /// 4 of stack and 2 of exception stack.
    fn layout() -> Layout {
        let mut at = 0x80000;
        let mut next = |pages: usize| {
            let start = at;
            at += pages * P;
            Region { start, end: at }
        };
        Layout {
            text: next(3),
            rodata: next(2),
            data: next(1),
            bss: next(4),
            guard: next(1),
            stack: next(4),
            stack_el1: next(2),
        }
    }

    /// The first and last page of every section, and the pages just outside:
    /// (writable, executable), or None if unmapped.
    #[test]
    fn permissions() {
        let l = layout();
        let at = |a: usize| attrs_for(a as u64, &l).map(|a| (writable(a), executable(a)));
        let (rw, ro, rx) = (
            Some((true, false)),
            Some((false, false)),
            Some((false, true)),
        );
        for (region, want) in [
            (l.text, rx),
            (l.rodata, ro),
            (l.data, rw),
            (l.bss, rw),
            (l.guard, None),
            (l.stack, rw),
            (l.stack_el1, rw),
        ] {
            assert_eq!(at(region.start), want);
            assert_eq!(at(region.end - P), want);
        }
        assert_eq!(at(l.text.start - P), rw); // free RAM on both sides
        assert_eq!(at(l.stack_el1.end), rw);
    }

    /// Writable or executable, never both; and nothing is for EL0.
    #[test]
    fn write_xor_execute() {
        for a in [KERNEL_TEXT, KERNEL_RO, KERNEL_RW, DEVICE] {
            assert!(!(writable(a) && executable(a)), "{a:#x}");
            assert_ne!(a & UXN, 0, "EL0 may never execute");
            assert_eq!(a & (0b01 << 6), 0, "EL0 may never read or write"); // AP[1]
            assert_ne!(a & AF, 0, "without AF the first access faults");
        }
        assert_eq!(DEVICE & (0b111 << 2), ATTR_IDX_DEVICE);
        assert_eq!(KERNEL_RW & (0b111 << 2), ATTR_IDX_NORMAL);
        assert_eq!(
            KERNEL_RW & SH_INNER,
            SH_INNER,
            "cores must see each other's writes"
        );
    }

    /// An address goes in and comes out unchanged, next to the attributes.
    #[test]
    fn descriptors_keep_the_address() {
        for pa in [0u64, 0x8_0000, 0x3b3f_f000, 0xffff_ffff_f000] {
            assert_eq!(page_desc(pa, KERNEL_RW) & ADDR_MASK, pa);
            assert_eq!(page_desc(pa, KERNEL_RW) & 0b11, PAGE);
            assert_eq!(table_desc(pa), pa | TABLE);
        }
        assert_eq!(block_desc(0xC000_0000, DEVICE) & 0b11, BLOCK);
    }

    #[test]
    #[should_panic(expected = "not 4 KB aligned")]
    fn unaligned_page() {
        page_desc(0x1800, KERNEL_RW);
    }
    #[test]
    #[should_panic(expected = "not 2 MB aligned")]
    fn unaligned_block() {
        block_desc(0x10_0000, KERNEL_RW);
    }
}
