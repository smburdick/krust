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
// 64-bit arguments.
pub const PSCI_VERSION: u32 = 0x8400_0000;
pub const PSCI_CPU_ON: u32 = 0xC400_0003;

#[repr(C)]
pub struct SecondaryBoot {
    pub main_stack_top: u64, // offset 0  → becomes SP_EL0
    pub exc_stack_top: u64,  // offset 8  → becomes SP_EL1
}

// Filled by core 0 before CPU_ON; read by _secondary_start (assembly).
struct BootCell(UnsafeCell<SecondaryBoot>);
unsafe impl Sync for BootCell {} // safety: written once by core 0 *before* CPU_ON, then only read by core 1
static SECONDARY_BOOT: BootCell = BootCell(UnsafeCell::new(SecondaryBoot {
    main_stack_top: 0,
    exc_stack_top: 0,
}));

// Written by core 1, read by core 0.
static CORE1_ALIVE: AtomicBool = AtomicBool::new(false);
static CORE1_MPIDR: AtomicU64 = AtomicU64::new(0);
static CORE1_SCTLR: AtomicU64 = AtomicU64::new(0);

/// Make a PSCI call through the HVC conduit (QEMU `virt`: method = "hvc").
///
/// Register convention, fixed by the PSCI spec:
///   w0 = function ID, x1..x3 = arguments, x0 = return value.
/// Negative return values are errors (e.g. -2 invalid parameters,
/// -4 already on, -9 invalid address).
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
pub fn psci_version() -> (u32, u32) {
    let v = psci_call(PSCI_VERSION, 0, 0, 0) as u32;
    (v >> 16, v & 0xFFFF)
}

#[no_mangle]
pub extern "C" fn secondary_main() -> ! {
    crate::mmu::enable();
    // Core 1's job is to run with no interrupts at all (the decode1
    // experiment depends on it). PSCI CPU_ON starts it with DAIF masked and
    // nothing here unmasks it; make that a checked fact, not an assumption.
    assert!(
        read_sysreg!("DAIF") & (1 << 7) != 0,
        "core 1 started with IRQs unmasked"
    );
    CORE1_MPIDR.store(read_sysreg!("MPIDR_EL1"), Ordering::Relaxed);
    CORE1_SCTLR.store(read_sysreg!("SCTLR_EL1"), Ordering::Relaxed);
    CORE1_ALIVE.store(true, Ordering::Release);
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
}

pub fn start_secondary() -> Result<(), &'static str> {
    let main = PMM.alloc_pages(4);
    let exc = PMM.alloc_pages(2);
    if main.is_none() || exc.is_none() {
        return Err("out of memory");
    }

    unsafe {
        *SECONDARY_BOOT.0.get() = SecondaryBoot {
            main_stack_top: main.unwrap() + 4 * PAGE_SIZE,
            exc_stack_top: exc.unwrap() + 2 * PAGE_SIZE,
        };
    }

    let entry = _secondary_start as *const () as usize as u64;
    let ret = psci_call(PSCI_CPU_ON, 1, entry, SECONDARY_BOOT.0.get() as u64);

    if ret != 0 {
        match ret {
            -2 => return Err("Invalid params."),
            -4 => return Err("Already on."),
            -9 => return Err("Invalid address."),
            _ => return Err("psci_call: ret != 0"),
        }
    }

    let freq = read_sysreg!("CNTFRQ_EL0");
    let deadline = read_sysreg!("CNTVCT_EL0") + freq;
    while !CORE1_ALIVE.load(Ordering::Acquire) {
        if read_sysreg!("CNTVCT_EL0") > deadline {
            return Err("core 1 did not come up");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

pub fn core1_info() -> Option<(u64, u64)> {
    // Acquire on the flag pairs with core 1's Release store, so the values
    // it wrote before setting the flag are visible; they can load Relaxed.
    if CORE1_ALIVE.load(Ordering::Acquire) {
        return Some((
            CORE1_MPIDR.load(Ordering::Relaxed),
            CORE1_SCTLR.load(Ordering::Relaxed),
        ));
    }
    return None;
}
