// The kernel has no unit tests, because it only builds for the bare-metal
// target. Its plain logic is in the kcore crate instead, which does: see
// kcore/src/lib.rs. What needs a running kernel is tested by kernel/smoke.py.
//
// Missing tests are marked: grep -rnI "TODO(test" --exclude-dir=target --exclude-dir=.venv .

#![no_std]
#![no_main]

use core::arch::asm;
use core::panic::PanicInfo;
use exception::*;
use shell::*;
use timer::*;
use uart::*;

mod banner;
mod board;
mod exception;
mod gic;
mod jobs;
mod layout;
mod mmu;
mod noise;
mod pmm;
mod pmu;
mod probe;
mod qec;
mod reboot;
mod shell;
mod smp;
mod stats;
mod sync;
mod timer;
mod uart;
mod utils;

#[unsafe(no_mangle)]
pub extern "C" fn kernel_main() {
    uart::init();
    mmu::init();
    println!("UART and MMU initialized.");
    let st = mmu::read_state();
    assert!(
        st.flags.mmu && st.flags.dcache && st.flags.icache,
        "MMU/caches not enabled after mmu::init"
    );

    pmm::PMM.init(&layout::layout());
    println!("PMM initialized.");

    let pages = core::mem::size_of::<decoder::sim::Scratch>().div_ceil(4096);
    // Which of the 16 page colors each decoder core's working memory may have. By
    // default all of them, so the cores compete for the whole L2, as they do on
    // Linux. `make COLORS=1` gives each core a quarter of it.
    let colors = if decoder::options::COLORS {
        [(1, 0x00F0), (2, 0x0F00), (3, 0xF000)]
    } else {
        [(1, 0xFFFF), (2, 0xFFFF), (3, 0xFFFF)]
    };
    for (core, colors) in colors {
        match mmu::map_arena(core, colors, pages) {
            Some(va) => {
                qec::use_arena(core, va);
                println!("arena: core {} at {:#x}, {} pages", core, va, pages);
            }
            None => println!("arena: core {} failed (out of colored pages)", core),
        }
    }

    match smp::start_secondaries() {
        Ok(2) => println!("SMP: core 1 online"),
        Ok(n) => println!("SMP: cores 1-{} online", n - 1),
        Err(e) => println!("SMP: {}", e),
    }

    let version = unsafe { gic::init() };
    println!("GICv{} initialized.", version);

    // Ensure that the GIC registers are properly set up
    unsafe { gic::check() };

    start_timer(timer_frequency());
    println!("Timer armed.");

    unsafe {
        enable_rx_interrupt();
    }
    unmask_irq();
    println!("Enabled interrupts.");

    #[cfg(not(feature = "pi4"))]
    {
        let (major, minor) = crate::smp::psci_version();
        println!("SMP: using PSCI version {}.{}", major, minor);
    }

    println!();
    banner::print_banner(version);
    println!();

    let mut shell = Shell::new();
    shell.prompt();
    loop {
        unsafe {
            asm!("wfi");
        }
        while let Some(b) = RX.pop() {
            shell.handle_byte(b);
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // mask interrupts
    unsafe {
        asm!("msr DAIFSet, #0xf");
        // The panic may have come from the middle of a print: without this, the
        // message below would wait for that print to finish.
        UART_LOCK.break_open();
    }
    println!("{}", info);
    loop {
        unsafe {
            core::arch::asm!("wfe");
        }
    }
}
