//! Restarting the machine, so a script can go from krust back to Linux
//! without anyone pulling the plug (see bench/batch.py).

/// QEMU: ask the firmware, as `smp` does to start cores.
#[cfg(feature = "qemu")]
fn reset() {
    crate::smp::psci_call(crate::smp::PSCI_SYSTEM_RESET, 0, 0, 0);
}

/// Pi 4: there is no PSCI, so let the power manager's watchdog expire. This
/// is how Linux restarts the board (drivers/watchdog/bcm2835_wdt.c).
///
/// `reboot '0 tryboot'` applies to one boot only, so a Pi that was sent to
/// krust that way comes back up with its usual config.txt.
#[cfg(feature = "pi4")]
fn reset() {
    use crate::board::PM_BASE;
    const RSTC: usize = PM_BASE + 0x1c; // reset control
    const WDOG: usize = PM_BASE + 0x24; // time left, in units of about 15 us
    const PASSWORD: u32 = 0x5a << 24; // writes without it are ignored
    const WRCFG_MASK: u32 = 0x30; // what to do when the time is up:
    const WRCFG_FULL_RESET: u32 = 0x20; // reset the whole chip

    // Safety: both are registers of the power manager, inside the device
    // memory that mmu::init maps, and nothing else in krust uses them.
    unsafe {
        core::ptr::write_volatile(WDOG as *mut u32, PASSWORD | 10);
        let rstc = core::ptr::read_volatile(RSTC as *const u32);
        core::ptr::write_volatile(
            RSTC as *mut u32,
            PASSWORD | (rstc & !WRCFG_MASK) | WRCFG_FULL_RESET,
        );
    }
}

/// Restart the machine. Does not return; if the reset never comes, stops.
pub fn reboot() -> ! {
    crate::uart::flush(); // or the last line printed is cut off
    reset();
    loop {
        unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
    }
}
