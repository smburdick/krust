//! The processor's event counters (its PMU, performance monitoring unit): how
//! many cache misses, mispredicted branches and so on a core has had. Every core
//! has its own set, which only it can read.
//!
//! decoder/src/counters.rs says which events are counted, and when. The bench
//! counts the same ones on Linux.

use crate::read_sysreg;
use core::arch::asm;
use decoder::counters::{Counts, EVENTS};

macro_rules! write_sysreg {
    ($reg:literal, $value:expr) => {
        // Safety: only used below, on registers that do nothing but count
        unsafe { asm!(concat!("msr ", $reg, ", {}"), in(reg) $value as u64, options(nostack)) }
    };
}

// PMCR_EL0, the control register
const E: u64 = 1 << 0; // count at all
const P: u64 = 1 << 1; // set the event counters to 0
const C: u64 = 1 << 2; // set the cycle counter to 0
const LC: u64 = 1 << 6; // the cycle counter has 64 bits, not 32
/// The cycle counter's bit in PMCNTENSET_EL0. Bits 0 to 5 are the events'.
const CYCLES: u64 = 1 << 31;

/// Whether this machine can count every event in `EVENTS` at once. It says
/// nothing about whether it knows what they are: QEMU counts cycles, and leaves
/// most of the others at 0.
pub fn available() -> bool {
    let version = (read_sysreg!("ID_AA64DFR0_EL1") >> 8) & 0xF;
    // 0: no PMU, and no PMCR_EL0 to read; 0xF: one that isn't ARM's
    version != 0 && version != 0xF && {
        let counters = (read_sysreg!("PMCR_EL0") >> 11) & 0x1F;
        counters as usize >= EVENTS.len()
    }
}

/// This core's counters, running.
pub struct Pmu {
    last: [u32; EVENTS.len()],
    total: Counts,
}

impl Pmu {
    /// Point this core's counters at the events and start them. Everything is
    /// counted: this kernel has no user mode to tell apart from its own.
    pub fn start() -> Self {
        write_sysreg!("PMCR_EL0", P | C | LC); // stop, and back to 0
        write_sysreg!("PMCCFILTR_EL0", 0); // cycles: at every level
        write_sysreg!("PMEVTYPER0_EL0", EVENTS[0].0);
        write_sysreg!("PMEVTYPER1_EL0", EVENTS[1].0);
        write_sysreg!("PMEVTYPER2_EL0", EVENTS[2].0);
        write_sysreg!("PMEVTYPER3_EL0", EVENTS[3].0);
        write_sysreg!("PMEVTYPER4_EL0", EVENTS[4].0);
        write_sysreg!("PMEVTYPER5_EL0", EVENTS[5].0);
        write_sysreg!("PMCNTENSET_EL0", CYCLES | 0x3F);
        write_sysreg!("PMCR_EL0", E | LC); // go
        Self {
            last: [0; EVENTS.len()],
            total: Counts::ZERO,
        }
    }

    /// The counts since `start`. The event counters have only 32 bits, so this
    /// must be called before one of them has gone all the way round since the
    /// last call: 4 billion instructions, a second or so of flat-out work.
    pub fn read(&mut self) -> Counts {
        // isb: finish what came before, so that it is counted
        unsafe { asm!("isb", options(nostack)) };
        let now = [
            read_sysreg!("PMEVCNTR0_EL0"),
            read_sysreg!("PMEVCNTR1_EL0"),
            read_sysreg!("PMEVCNTR2_EL0"),
            read_sysreg!("PMEVCNTR3_EL0"),
            read_sysreg!("PMEVCNTR4_EL0"),
            read_sysreg!("PMEVCNTR5_EL0"),
        ];
        self.total.0[0] = read_sysreg!("PMCCNTR_EL0");
        for (i, now) in now.into_iter().enumerate() {
            let now = now as u32;
            self.total.0[1 + i] += now.wrapping_sub(self.last[i]) as u64;
            self.last[i] = now;
        }
        self.total
    }
}

/// Stop them again, so that the next run is timed without.
impl Drop for Pmu {
    fn drop(&mut self) {
        write_sysreg!("PMCR_EL0", LC);
        write_sysreg!("PMCNTENCLR_EL0", CYCLES | 0x3F);
    }
}
