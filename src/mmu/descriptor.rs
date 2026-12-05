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
