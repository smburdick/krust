use crate::board::PAGE_SIZE;
use crate::jobs;
use crate::jobs::run;
use crate::jobs::JobResult;
use crate::pmm::PMM;
use crate::read_sysreg;
use crate::timer::now;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// PSCI function IDs (Arm DEN 0022). The 0xC4... IDs are the 64-bit
// (SMC64/HVC64) calling convention; 0x84... are 32-bit and take no
// 64-bit arguments. The Pi 4 has no PSCI: see reboot.rs.
#[cfg(feature = "qemu")]
pub const PSCI_VERSION: u32 = 0x8400_0000;
#[cfg(feature = "qemu")]
pub const PSCI_CPU_ON: u32 = 0xC400_0003;
#[cfg(feature = "qemu")]
pub const PSCI_SYSTEM_RESET: u32 = 0x8400_0009;

/// Cores krust brings up at most: core 0 (the shell), core 1 (jobs:
/// decode1, stream) and cores 2 and 3 (more decoders, for mstream).
pub const MAX_CORES: usize = 4;

#[repr(C)]
pub struct SecondaryBoot {
    pub main_stack_top: u64, // offset 0  → becomes SP_EL0
    pub exc_stack_top: u64,  // offset 8  → becomes SP_EL1
}

// Filled by core 0 before CPU_ON; read by _secondary_start (assembly).
// One per secondary core (index core - 1), so each keeps its own stacks.
struct BootCell(UnsafeCell<SecondaryBoot>);
unsafe impl Sync for BootCell {} // safety: written once by core 0 *before* CPU_ON, then only read by that core
#[unsafe(no_mangle)]
static SECONDARY_BOOT: [BootCell; MAX_CORES - 1] = [const {
    BootCell(UnsafeCell::new(SecondaryBoot {
        main_stack_top: 0,
        exc_stack_top: 0,
    }))
}; MAX_CORES - 1];

// Written by each secondary core about itself, read by core 0.
static ALIVE: [AtomicBool; MAX_CORES] = [const { AtomicBool::new(false) }; MAX_CORES];
static MPIDR: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
static SCTLR: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];

/// Make a PSCI call through the HVC conduit (QEMU `virt`: method = "hvc").
///
/// Register convention, fixed by the PSCI spec:
///   w0 = function ID, x1..x3 = arguments, x0 = return value.
/// Negative return values are errors (e.g. -2 invalid parameters,
/// -4 already on, -9 invalid address).
#[cfg(feature = "qemu")]
pub fn psci_call(fid: u32, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "hvc #0",
            // Pin each value to the register PSCI expects.
            inlateout("x0") fid as u64 => ret,   // in: function ID, out: result
            inlateout("x1") a1 => _,             // firmware may clobber x1-x3,
            inlateout("x2") a2 => _,             // so tell the compiler they're
            inlateout("x3") a3 => _,             // garbage afterwards
            // SMCCC v1.0 lets the firmware corrupt x4-x17 too.
            out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _,
            out("x12") _, out("x13") _, out("x14") _, out("x15") _,
            out("x16") _, out("x17") _,
            options(nostack),
        );
    }
    ret
}

/// PSCI version: major in bits 31:16, minor in bits 15:0.
#[cfg(feature = "qemu")]
pub fn psci_version() -> (u32, u32) {
    let v = psci_call(PSCI_VERSION, 0, 0, 0) as u32;
    (v >> 16, v & 0xFFFF)
}

#[no_mangle]
pub extern "C" fn secondary_main() -> ! {
    crate::mmu::enable();
    let mpidr = read_sysreg!("MPIDR_EL1");
    let core = (mpidr & 0xff) as usize;
    // The secondary cores' job is to run with no interrupts at all (the
    // decode1 and stream experiments depend on it). PSCI CPU_ON starts them
    // with DAIF masked and nothing here unmasks it; make that a checked
    // fact, not an assumption.
    assert!(
        read_sysreg!("DAIF") & (1 << 7) != 0,
        "secondary core started with IRQs unmasked"
    );
    MPIDR[core].store(mpidr, Ordering::Relaxed);
    SCTLR[core].store(read_sysreg!("SCTLR_EL1"), Ordering::Relaxed);
    ALIVE[core].store(true, Ordering::Release);
    if core != 1 {
        // Cores 2 and 3: extra decoders, waiting for an mstream run.
        crate::qec::worker_loop(core);
    }
    // Core 1: the job queue (decode1, stream, and mstream's first decoder).
    loop {
        if let Some(job) = jobs::JOBS.pop() {
            let start = now();
            let value = run(job.kind);
            let end = now();
            let r = JobResult {
                id: job.id,
                start,
                end,
                value,
            };
            while !jobs::RESULTS.push(r) {
                core::hint::spin_loop();
            } // results full: wait for core 0
        } else {
            core::hint::spin_loop();
        }
    }
}

extern "C" {
    fn _secondary_start();
    #[cfg(feature = "pi4")]
    fn _secondary_spin_start();
}

#[cfg(feature = "qemu")]
fn wake(core: usize, boot: u64) -> Result<(), &'static str> {
    let entry = _secondary_start as *const () as usize as u64;
    match psci_call(PSCI_CPU_ON, core as u64, entry, boot) {
        0 => Ok(()),
        -2 => Err("no such core"),
        -4 => Err("Already on."),
        -9 => Err("Invalid address."),
        _ => Err("psci_call: ret != 0"),
    }
}

#[cfg(feature = "pi4")]
fn wake(core: usize, boot: u64) -> Result<(), &'static str> {
    let entry = _secondary_spin_start as *const () as usize as u64;
    let slot = (0xE0 + 8 * (core - 1)) as *mut u64; // core 1 → 0xE0, 2 → 0xE8, 3 → 0xF0
    unsafe {
        core::ptr::write_volatile(slot, entry);
        asm!("dc cvac, {}", in(reg) slot); // push the slot out to RAM
        asm!("dc cvac, {}", in(reg) boot); // and the SecondaryBoot
        asm!("dsb sy"); // wait until both writes are in RAM
        asm!("sev"); // then wake the parked cores
    }
    Ok(())
}

/// Start secondary core `core` (its MPIDR affinity 0 on QEMU virt) and wait
/// up to a second for it to check in. Err(-2) from PSCI means there is no
/// such core.
fn start_core(core: usize) -> Result<(), &'static str> {
    let main = PMM.alloc_pages(4);
    let exc = PMM.alloc_pages(2);
    if main.is_none() || exc.is_none() {
        return Err("out of memory");
    }
    let boot = &SECONDARY_BOOT[core - 1];
    unsafe {
        *boot.0.get() = SecondaryBoot {
            main_stack_top: main.unwrap() + 4 * PAGE_SIZE,
            exc_stack_top: exc.unwrap() + 2 * PAGE_SIZE,
        };
    }

    wake(core, boot.0.get() as u64)?;

    let freq = read_sysreg!("CNTFRQ_EL0");
    let deadline = read_sysreg!("CNTVCT_EL0") + freq;
    while !ALIVE[core].load(Ordering::Acquire) {
        if read_sysreg!("CNTVCT_EL0") > deadline {
            return Err("core did not come up");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Start core 1 (required) and then cores 2 and 3 if the machine has them
/// (QEMU `-smp 4`). Returns how many cores are online, core 0 included.
pub fn start_secondaries() -> Result<usize, &'static str> {
    start_core(1)?;
    let mut online = 2;
    while online < MAX_CORES && start_core(online).is_ok() {
        online += 1;
    }
    Ok(online)
}

/// Cores online, core 0 included.
pub fn online() -> usize {
    1 + (1..MAX_CORES)
        .filter(|&c| ALIVE[c].load(Ordering::Acquire))
        .count()
}

/// A secondary core's MPIDR and SCTLR, if it's online.
pub fn core_info(core: usize) -> Option<(u64, u64)> {
    // Acquire on the flag pairs with the core's Release store, so the
    // values it wrote before setting the flag are visible; they can load
    // Relaxed.
    if ALIVE[core].load(Ordering::Acquire) {
        return Some((
            MPIDR[core].load(Ordering::Relaxed),
            SCTLR[core].load(Ordering::Relaxed),
        ));
    }
    None
}

// TODO(test, P3): boot with 1, 2 and 3 cores. start_secondaries needs core 1
// but should shrug off a missing 2 or 3, and mstream should refuse more decoder
// cores than there are.
