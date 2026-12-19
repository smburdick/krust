use crate::asm;
use crate::read_sysreg;

/// The tick's interrupt: the EL1 virtual timer, PPI 11 (INTID 27). Virtual
/// rather than physical because that's the timer a hypervisor runs
/// natively: under Apple's (QEMU with -accel hvf) the physical one is
/// emulated, or ignored by older QEMU. Linux and FreeRTOS use it too.
pub const TIMER_IRQ: u32 = 27;

pub fn timer_frequency() -> u64 {
    read_sysreg!("CNTFRQ_EL0")
}

/// Fire TIMER_IRQ `ticks` counter ticks from now.
pub fn start_timer(ticks: u64) {
    unsafe {
        // Mask the timer interrupt while configuring it
        asm!(
            "msr CNTV_CTL_EL0, {0}",
            in(reg) 2u64,
            options(nomem, nostack)
        );

        // Set the countdown
        asm!(
            "msr CNTV_TVAL_EL0, {0}",
            in(reg) ticks,
            options(nomem, nostack)
        );

        // Enable the timer and unmask its interrupt
        asm!(
            "msr CNTV_CTL_EL0, {0}",
            in(reg) 1u64,
            options(nomem, nostack)
        );
    }
}

#[allow(dead_code)]
pub fn stop_timer() {
    unsafe {
        asm!(
            "msr CNTV_CTL_EL0, {0}",
            in(reg) 0u64,
            options(nomem, nostack)
        );
    }
}

#[allow(dead_code)]
pub fn read_timer_control() -> u64 {
    read_sysreg!("CNTV_CTL_EL0")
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
