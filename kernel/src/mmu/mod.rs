mod descriptor;
mod table;

use crate::read_sysreg;
use core::arch::asm;
use descriptor::{ADDR_MASK, MT_DEVICE, MT_NORMAL};
use table::{build_l1, build_tables, PageTable, L1_TABLE, PAGE_TABLE_LEN};

const MAIR_DEVICE_NGNRNE: u64 = 0x0;
const MAIR_NORMAL_WB: u64 = 0xFF;
const MAIR_VALUE: u64 =
    (MAIR_DEVICE_NGNRNE << (8 * MT_DEVICE)) | (MAIR_NORMAL_WB << (8 * MT_NORMAL));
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
const SCTLR_M: u64 = 1 << 0; // MMU enable
const SCTLR_C: u64 = 1 << 2; // data cache enable
const SCTLR_I: u64 = 1 << 12; // instruction cache enable

pub struct MmuState {
    pub flags: SctlrFlags,
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub mair: u64,
}

pub fn read_state() -> MmuState {
    let sctlr = read_sysreg!("SCTLR_EL1");
    MmuState {
        flags: SctlrFlags::from_raw(sctlr),
        sctlr: sctlr,
        tcr: read_sysreg!("TCR_EL1"),
        ttbr0: read_sysreg!("TTBR0_EL1"),
        mair: read_sysreg!("MAIR_EL1"),
    }
}

pub struct Translation {
    pub pa: u64,  // physical address the VA maps to
    pub attr: u8, // MAIR attribute byte: 0xFF = Normal WB, 0x00 = Device
    pub sh: u8,   // shareability: 0b00 non, 0b10 outer, 0b11 inner
}

pub enum Access {
    Read,
    Write,
}

pub fn translate(va: u64, access: Access) -> Result<Translation, u8> {
    // Err = fault status
    let par: u64;
    unsafe {
        match access {
            // at + isb + mrs in one block: PAR_EL1 is a single shared
            // register, so nothing may run between writing and reading it.
            Access::Read => asm!(
                "at s1e1r, {va}",
                "isb",
                "mrs {par}, PAR_EL1",
                va = in(reg) va,
                par = out(reg) par,
                options(nostack),
            ),
            Access::Write => asm!(
                "at s1e1w, {va}",
                "isb",
                "mrs {par}, PAR_EL1",
                va = in(reg) va,
                par = out(reg) par,
                options(nostack),
            ),
        }
    }
    if (par & 0x1) == 0x1 {
        // failure
        Err(((par >> 1) & 0x3F) as u8)
    } else {
        Ok(Translation {
            pa: (par & ADDR_MASK) | (va & 0xFFF), // PAR gives the page; offset comes from the VA
            attr: (par >> 56) as u8,
            sh: ((par >> 7) & 0b11) as u8,
        })
    }
}

pub fn init() {
    unsafe {
        build_tables(&crate::layout::layout());
        asm!("dsb ishst"); // table writes complete before the walker can see them
    }
    enable();
}

pub fn enable() {
    unsafe {
        let mmfr0: u64 = read_sysreg!("ID_AA64MMFR0_EL1");
        let ips = (mmfr0 & 0xF) << 32;
        asm!("msr MAIR_EL1, {}", in(reg) MAIR_VALUE, options(nomem, nostack));
        asm!("msr TCR_EL1, {}", in(reg) TCR_STATIC | ips, options(nomem, nostack));
        // use page tables
        let table_addr = L1_TABLE.addr() as u64;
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

pub struct SctlrFlags {
    pub mmu: bool,
    pub dcache: bool,
    pub icache: bool,
}

impl SctlrFlags {
    pub fn from_raw(sctlr: u64) -> Self {
        Self {
            mmu: sctlr & SCTLR_M != 0,
            dcache: sctlr & SCTLR_C != 0,
            icache: sctlr & SCTLR_I != 0,
        }
    }
}

impl core::fmt::Display for SctlrFlags {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let on = |b: bool| if b { "on" } else { "off" };
        write!(
            f,
            "MMU={} D-cache={} I-cache={}",
            on(self.mmu),
            on(self.dcache),
            on(self.icache)
        )
    }
}
