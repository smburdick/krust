//! The interrupt controller: GICv2 or GICv3, whichever the machine has.
//!
//! QEMU `virt` gives krust a GICv2 by default (`gic-version=2`, as in
//! `make qemu`). Under Apple's hypervisor (`-accel hvf`) QEMU can only
//! emulate a GICv3, so krust drives both, chosen at boot by the
//! distributor's ID register.
//!
//! * GICv2: the distributor (GICD) routes interrupts to CPUs and the
//!   memory-mapped CPU interface (GICC) acknowledges and ends them.
//! * GICv3: the distributor routes shared interrupts (SPIs) by affinity,
//!   each CPU has a redistributor (GICR) for its private ones (SGIs and
//!   PPIs, such as the timer), and the CPU interface is system registers
//!   (ICC_*_EL1) instead of memory.
//!
//! krust only takes interrupts on core 0 (core 1 polls), so only core 0's
//! redistributor and CPU interface are set up.

use crate::board::{GICC_BASE, GICD_BASE, GICR_BASE, UART0_IRQ};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

pub const GICC_PMR: usize = 0x004;
pub const GICC_IAR: usize = 0x00C;
pub const GICC_EOIR: usize = 0x010;

pub const GICD_CTLR: usize = 0x000;
pub const GICD_IGROUPR: usize = 0x080;
pub const GICD_ISENABLER: usize = 0x100;
pub const GICD_IPRIORITYR: usize = 0x400;
pub const GICD_ITARGETSR: usize = 0x800;
pub const GICD_IROUTER: usize = 0x6000; // GICv3: 8 bytes per SPI
/// Peripheral ID 2: bits 7:4 are the architecture version. GICv2 has it
/// at 0xFE8 (its distributor is 4 KB); GICv3 at 0xFFE8, its 0xFE8 reads 0.
const GICD_PIDR2_V2: usize = 0xFE8;

// GICv3 redistributor: an RD frame, then an SGI frame for SGIs and PPIs.
const GICR_WAKER: usize = 0x014;
const GICR_SGI: usize = 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI + 0x080;
const GICR_ISENABLER0: usize = GICR_SGI + 0x100;
const GICR_IPRIORITYR: usize = GICR_SGI + 0x400;

static V3: AtomicBool = AtomicBool::new(false);

/// Whether the machine has a GICv3 (set by `init`).
pub fn is_v3() -> bool {
    V3.load(Ordering::Relaxed)
}

pub unsafe fn gicd_write(offset: usize, value: u32) {
    let reg = (GICD_BASE + offset) as *mut u32;
    write_volatile(reg, value);
}

unsafe fn gicd_write_byte(offset: usize, value: u8) {
    let reg = (GICD_BASE + offset) as *mut u8;
    write_volatile(reg, value);
}

pub unsafe fn gicc_write(offset: usize, value: u32) {
    let reg = (GICC_BASE + offset) as *mut u32;
    write_volatile(reg, value);
}

pub unsafe fn gicc_read(offset: usize) -> u32 {
    let reg = (GICC_BASE + offset) as *const u32;
    read_volatile(reg)
}

pub unsafe fn gicd_read(offset: usize) -> u32 {
    let reg = (GICD_BASE + offset) as *const u32;
    read_volatile(reg)
}

pub unsafe fn gicd_read_byte(offset: usize) -> u8 {
    let reg = (GICD_BASE + offset) as *const u8;
    read_volatile(reg)
}

// Core 0's redistributor (QEMU lays them out by CPU number, core 0 first).
unsafe fn gicr_write(offset: usize, value: u32) {
    write_volatile((GICR_BASE + offset) as *mut u32, value);
}

unsafe fn gicr_read(offset: usize) -> u32 {
    read_volatile((GICR_BASE + offset) as *const u32)
}

pub unsafe fn gicr_read_byte(offset: usize) -> u8 {
    read_volatile((GICR_BASE + offset) as *const u8)
}

unsafe fn gicr_write_byte(offset: usize, value: u8) {
    write_volatile((GICR_BASE + offset) as *mut u8, value);
}

/// Set up the GIC for core 0: the timer tick and the UART's receive
/// interrupt, both at priority 0x80. Returns the GIC version (2 or 3).
pub unsafe fn init() -> u32 {
    let v3 = (gicd_read(GICD_PIDR2_V2) >> 4) & 0xF != 2;
    V3.store(v3, Ordering::Relaxed);
    if v3 {
        init_v3();
        3
    } else {
        init_cpu_interface();
        init_distributor();
        2
    }
}

pub unsafe fn init_distributor() {
    // timer (PPI)
    set_priority(crate::timer::TIMER_IRQ, 0x80); // the tick (EL1 virtual timer)
    enable_interrupt(crate::timer::TIMER_IRQ);
    // UART (SPI)
    set_priority(UART0_IRQ, 0x80);
    set_target(UART0_IRQ, 0x01);
    enable_interrupt(UART0_IRQ);
    // enable interrupt forwarding -- set bit 0 of GICD_CTLR
    gicd_write(GICD_CTLR, 1);
}

/// GICv3, with one security state (QEMU virt's default: GICD_CTLR.DS = 1).
/// Everything goes in group 1, the group an OS at EL1 takes as IRQs.
unsafe fn init_v3() {
    // Distributor: affinity routing on (ARE, bit 4), then group 1 on
    // (bit 1), waiting out RWP (bit 31) after each change.
    let wait_rwp = || while gicd_read(GICD_CTLR) & (1 << 31) != 0 {};
    gicd_write(GICD_CTLR, 1 << 4);
    wait_rwp();
    gicd_write(GICD_CTLR, (1 << 4) | (1 << 1));
    wait_rwp();

    // The UART's SPI: group 1, priority, routed to core 0 (affinity 0.0.0.0).
    let n = UART0_IRQ as usize;
    gicd_write(
        GICD_IGROUPR + 4 * (n / 32),
        gicd_read(GICD_IGROUPR + 4 * (n / 32)) | 1 << (n % 32),
    );
    gicd_write_byte(GICD_IPRIORITYR + n, 0x80);
    write_volatile((GICD_BASE + GICD_IROUTER + 8 * n) as *mut u64, 0);
    gicd_write(GICD_ISENABLER + 4 * (n / 32), 1 << (n % 32));

    // Core 0's redistributor: wake it (clear ProcessorSleep, wait for
    // ChildrenAsleep to clear), then the timer's PPI.
    gicr_write(GICR_WAKER, gicr_read(GICR_WAKER) & !(1 << 1));
    while gicr_read(GICR_WAKER) & (1 << 2) != 0 {}
    let t = crate::timer::TIMER_IRQ as usize;
    gicr_write(GICR_IGROUPR0, gicr_read(GICR_IGROUPR0) | 1 << t);
    gicr_write_byte(GICR_IPRIORITYR + t, 0x80);
    gicr_write(GICR_ISENABLER0, 1 << t);

    // CPU interface: system registers on (ICC_SRE_EL1.SRE), all
    // priorities let through (ICC_PMR_EL1), no priority grouping
    // (ICC_BPR1_EL1), group 1 on (ICC_IGRPEN1_EL1).
    core::arch::asm!(
        "mrs {t}, S3_0_C12_C12_5", // ICC_SRE_EL1
        "orr {t}, {t}, #1",
        "msr S3_0_C12_C12_5, {t}",
        "isb",
        "msr S3_0_C4_C6_0, {pmr}", // ICC_PMR_EL1
        "msr S3_0_C12_C12_3, xzr", // ICC_BPR1_EL1
        "msr S3_0_C12_C12_7, {one}", // ICC_IGRPEN1_EL1
        "isb",
        t = out(reg) _,
        pmr = in(reg) 0xFFu64,
        one = in(reg) 1u64,
        options(nostack),
    );
}

/// Read back what `init` set, as a check; panics if it didn't take.
pub unsafe fn check() {
    let (t, u) = (crate::timer::TIMER_IRQ as usize, UART0_IRQ as usize);
    if is_v3() {
        assert_eq!(gicr_read_byte(GICR_IPRIORITYR + t), 0x80);
        assert_eq!(gicd_read_byte(GICD_IPRIORITYR + u), 0x80);
        assert_eq!(
            read_volatile((GICD_BASE + GICD_IROUTER + 8 * u) as *const u64),
            0
        );
    } else {
        assert_eq!(gicd_read_byte(GICD_IPRIORITYR + t), 0x80);
        assert_eq!(gicd_read_byte(GICD_IPRIORITYR + u), 0x80);
        assert_eq!(gicd_read_byte(GICD_ITARGETSR + t), 0x1);
        assert_eq!(gicd_read_byte(GICD_ITARGETSR + u), 0x1);
    }
}

pub unsafe fn enable_interrupt(id: u32) {
    let register_offset = GICD_ISENABLER + 4 * (id as usize / 32);
    let bit = 1u32 << (id % 32);
    gicd_write(register_offset, bit);
}

pub unsafe fn set_priority(id: u32, priority: u8) {
    let offset = GICD_IPRIORITYR + id as usize;
    gicd_write_byte(offset, priority);
}

pub unsafe fn init_cpu_interface() {
    gicc_write(GICC_PMR, 0xFF); // allow interrupts of all priorities
    gicc_write(0x000, 1); // enable interrupt signaling to the processor
}

/// Acknowledge the highest-priority pending interrupt; its ID (1020-1023:
/// none).
pub unsafe fn acknowledge_interrupt() -> u32 {
    if is_v3() {
        let iar: u64;
        core::arch::asm!("mrs {}, S3_0_C12_C12_0", out(reg) iar, options(nostack)); // ICC_IAR1_EL1
        (iar & 0xFF_FFFF) as u32
    } else {
        gicc_read(GICC_IAR) & 0x3FF
    }
}

pub unsafe fn end_interrupt(id: u32) {
    if is_v3() {
        core::arch::asm!("msr S3_0_C12_C12_1, {}", in(reg) id as u64, options(nostack));
    // ICC_EOIR1_EL1
    } else {
        gicc_write(GICC_EOIR, id);
    }
}

pub unsafe fn set_target(id: u32, cpu_mask: u8) {
    let offset = GICD_ITARGETSR + id as usize;
    gicd_write_byte(offset, cpu_mask);
}

// TODO(test, P2): nothing runs the GICv3 half of this file automatically:
// smoke.py boots with gic-version=2 only. Run it with 3 as well.
