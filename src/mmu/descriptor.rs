// Stage 1 translation table descriptor fields (4 KB granule).
// The same fields appear at every level, so L1 blocks, L2 blocks and
// L3 pages all build on these.

pub(super) const MT_DEVICE: u64 = 0;   // MAIR slot for device memory
pub(super) const MT_NORMAL: u64 = 1;   // MAIR slot for normal memory

pub(super) const BLOCK: u64 = 0b01;                        // bits 1:0   block descriptor (L1/L2)
pub(super) const ATTR_IDX_DEVICE: u64 = MT_DEVICE << 2;    // bits 4:2   MAIR index 0: Device-nGnRnE
pub(super) const ATTR_IDX_NORMAL: u64 = MT_NORMAL << 2;    // bits 4:2   MAIR index 1: Normal, write-back
pub(super) const AP_EL1_RW: u64 = 0b00 << 6;               // bits 7:6   EL1 read/write, EL0 no access
pub(super) const SH_NONE: u64 = 0b00 << 8;                 // bits 9:8   non-shareable (ignored for Device)
pub(super) const SH_INNER: u64 = 0b11 << 8;                // bits 9:8   inner shareable
pub(super) const AF: u64 = 1 << 10;                        // bit 10     access flag (must be set)
pub(super) const PXN: u64 = 1 << 53;                       // bit 53     no execution at EL1
pub(super) const UXN: u64 = 1 << 54;                       // bit 54     no execution at EL0

pub(super) const AP_EL1_RO: u64 = 0b10 << 6;                 // bits 7:6  EL1 read-only, EL0 no access
pub(super) const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000;     // bits 47:12 output address

pub(super) const KERNEL_TEXT: u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RO | UXN;
pub(super) const KERNEL_RO:   u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RO | PXN | UXN;
pub(super) const KERNEL_RW:   u64 = ATTR_IDX_NORMAL | SH_INNER | AF | AP_EL1_RW | PXN | UXN;
pub(super) const DEVICE:      u64 = ATTR_IDX_DEVICE | SH_NONE  | AF | AP_EL1_RW | PXN | UXN;

// Descriptor type bits (bits 1:0). TABLE and PAGE share a value: what 0b11
// means depends on the level. At L1/L2 it points to the next table; at L3 it
// is a page. At L3, 0b01 (BLOCK) is INVALID.
pub(super) const TABLE: u64 = 0b11;   // L1/L2: next-level table
pub(super) const PAGE: u64 = 0b11;    // L3: 4 KB page

const ALIGN_4K: u64 = 0xFFF;          // low 12 bits must be zero
const ALIGN_2M: u64 = 0x1F_FFFF;      // low 21 bits must be zero

/// L1/L2 entry pointing to the next-level table at `next` (4 KB aligned).
pub(super) const fn table_desc(next: u64) -> u64 {
    assert!(next & ALIGN_4K == 0, "table address not 4 KB aligned");
    (next & ADDR_MASK) | TABLE
}

/// L1/L2 block mapping `addr` with `attrs`. 2 MB alignment is required at L2;
/// a 1 GB-aligned L1 address satisfies it too.
pub(super) const fn block_desc(addr: u64, attrs: u64) -> u64 {
    assert!(addr & ALIGN_2M == 0, "block address not 2 MB aligned");
    (addr & ADDR_MASK) | attrs | BLOCK
}

/// L3 page mapping `addr` (4 KB aligned) with `attrs`.
pub(super) const fn page_desc(addr: u64, attrs: u64) -> u64 {
    assert!(addr & ALIGN_4K == 0, "page address not 4 KB aligned");
    (addr & ADDR_MASK) | attrs | PAGE
}

// Compile-time checks against hand-computed descriptors.
const _: () = assert!(page_desc(0x4008_0000, KERNEL_TEXT) == 0x0040_0000_4008_0787);
const _: () = assert!(page_desc(0x400a_3000, KERNEL_RO)   == 0x0060_0000_400a_3787);
const _: () = assert!(page_desc(0x400a_e000, KERNEL_RW)   == 0x0060_0000_400a_e707);
const _: () = assert!(block_desc(0x4020_0000, KERNEL_RW)  == 0x0060_0000_4020_0705);
const _: () = assert!(block_desc(0, DEVICE)               == 0x0060_0000_0000_0401);

