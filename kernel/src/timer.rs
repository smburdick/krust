use crate::asm;
use crate::read_sysreg;

pub fn timer_frequency() -> u64 {
    read_sysreg!("CNTFRQ_EL0")
}

pub fn start_physical_timer(ticks: u64) {
    unsafe {
        // Mask the timer interrupt while configuring it
        asm!(
            "msr CNTP_CTL_EL0, {0}",
            in(reg) 2u64,
            options(nomem, nostack)
        );

        // Set the countdown
        asm!(
            "msr CNTP_TVAL_EL0, {0}",
            in(reg) ticks,
            options(nomem, nostack)
        );

        // Enable the timer and unmask its interrupt
        asm!(
            "msr CNTP_CTL_EL0, {0}",
            in(reg) 1u64,
            options(nomem, nostack)
        );
    }
}

pub fn stop_physical_timer() {
    unsafe {
        asm!(
            "msr CNTP_CTL_EL0, {0}",
            in(reg) 0u64,
            options(nomem, nostack)
        );
    }
}

pub fn read_physical_timer_control() -> u64 {
    read_sysreg!("CNTP_CTL_EL0")
}

/// Current virtual counter value, for timing. The isb makes sure every
/// instruction before this point has finished before the counter is read;
/// without it the CPU may read the counter early and under-measure.
pub fn now() -> u64 {
    unsafe {
        core::arch::asm!("isb", options(nostack));
    }
    read_sysreg!("CNTVCT_EL0")
}
