use core::arch::asm;
use crate::board::{RAM_BASE, DEVICE_BASE};
use crate::read_sysreg;

const PAGE_TABLE_LEN: usize = 512;

const MT_DEVICE: u64 = 0;   // MAIR slot for device memory
const MT_NORMAL: u64 = 1;   // MAIR slot for normal memory

// Stage 1 block descriptor fields (4 KB granule).
// Shared by every level, so later L2/L3 entries can reuse them.
const BLOCK: u64 = 0b01;                        // bits 1:0   block descriptor (L1/L2)
const ATTR_IDX_DEVICE: u64 = MT_DEVICE << 2;    // bits 4:2   MAIR index 0: Device-nGnRnE
const ATTR_IDX_NORMAL: u64 = MT_NORMAL << 2;    // bits 4:2   MAIR index 1: Normal, write-back
const AP_EL1_RW: u64 = 0b00 << 6;               // bits 7:6   EL1 read/write, EL0 no access
const SH_NONE: u64 = 0b00 << 8;                 // bits 9:8   non-shareable (ignored for Device)
const SH_INNER: u64 = 0b11 << 8;                // bits 9:8   inner shareable
const AF: u64 = 1 << 10;                        // bit 10     access flag (must be set)
const PXN: u64 = 1 << 53;                       // bit 53     no execution at EL1
const UXN: u64 = 1 << 54;                       // bit 54     no execution at EL0


const MAIR_DEVICE_NGNRNE: u64 = 0x0; //
const MAIR_NORMAL_WB: u64 = 0xFF;
const MAIR_VALUE: u64 = (MAIR_DEVICE_NGNRNE << (8 * MT_DEVICE)) | (MAIR_NORMAL_WB << (8 * MT_NORMAL));
const _: () = assert!(MAIR_VALUE == 0xFF00);

const T0SZ: u64 = 25; // VA size
const IRGN0_WB: u64 = 0b01 << 8; // HW table walks use WB inner cache
const ORGN0_WB: u64 = 0b01 << 10; // same, outer cache
const SH0_INNER: u64 = 0b11 << 12; // table walks are inner shareable
const TG0_4K: u64 = 0b00 << 14; // 4 KB granule for TTBR0
const T1SZ: u64 = 25 << 16; // VA size for TTBR1
const EPD1: u64 = 1 << 23; // disable walks through TTBR1
const TCR_STATIC: u64 = T0SZ | IRGN0_WB | ORGN0_WB | SH0_INNER | TG0_4K | T1SZ | EPD1;
const _: () = assert!(TCR_STATIC == 0x0099_3519);

// SCTLR_EL1 bits
const SCTLR_M: u64 = 1 << 0;   // MMU enable
const SCTLR_C: u64 = 1 << 2;   // data cache enable
const SCTLR_I: u64 = 1 << 12;  // instruction cache enable


#[repr(C, align(4096))]
struct PageTable([u64; PAGE_TABLE_LEN]);

static L1_TABLE: PageTable = PageTable(build_l1());

pub struct MmuState {
    pub mmu_on: bool,
    pub d_cache_on: bool,
    pub i_cache_on: bool,
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub mair: u64,
}

pub fn read_state() -> MmuState {
    let sctlr = read_sysreg!("SCTLR_EL1");
    MmuState {
        mmu_on: sctlr & SCTLR_M != 0,
        d_cache_on: sctlr & SCTLR_C != 0,
        i_cache_on: sctlr & SCTLR_I != 0,
        sctlr: sctlr,
        tcr: read_sysreg!("TCR_EL1"),
        ttbr0: read_sysreg!("TTBR0_EL1"),
        mair: read_sysreg!("MAIR_EL1")
    }
}

const fn build_l1() -> [u64; PAGE_TABLE_LEN] {
    let mut t = [0u64; PAGE_TABLE_LEN]; // 0 = invalid
    t[0] = DEVICE_BASE | BLOCK | ATTR_IDX_DEVICE | AP_EL1_RW | SH_NONE | AF | PXN | UXN; // device block descriptor
    assert!(t[0] == 0x0060_0000_0000_0401);
    t[1] = RAM_BASE | BLOCK | ATTR_IDX_NORMAL | AP_EL1_RW | SH_INNER | AF | UXN; // ram block descriptor
    assert!(t[1] == 0x0040_0000_4000_0705);

    t
}

pub fn init() {
    unsafe {
        let mmfr0: u64 = read_sysreg!("ID_AA64MMFR0_EL1");
        let ips = (mmfr0 & 0xF) << 32;
        asm!("msr MAIR_EL1, {}", in(reg) MAIR_VALUE, options(nomem, nostack));
        asm!("msr TCR_EL1, {}", in(reg) TCR_STATIC | ips, options(nomem, nostack));
        // use page tables
        let table_addr = &L1_TABLE as *const PageTable as u64;
        asm!(
            "msr TTBR0_EL1, {ttbr}",           // where the walk starts
            "isb",                             // MAIR/TCR/TTBR0 take effect
            "tlbi vmalle1",                    // invalidate all EL1 cached translations
            "dsb ish",                         // wait for the invalidate to complete
            "isb",                             // ...and for later instructions to see it
            "mrs {tmp}, SCTLR_EL1",
            "orr {tmp}, {tmp}, {bits}",        // set M, C, I
            "msr SCTLR_EL1, {tmp}",
            "isb",                             // from here on, everything is translated
            ttbr = in(reg) table_addr,
            bits = in(reg) SCTLR_M | SCTLR_C | SCTLR_I,
            tmp = out(reg) _,
            options(nostack),
        );
    }
}
