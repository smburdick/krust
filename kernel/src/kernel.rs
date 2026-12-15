#![no_std]
#![no_main]

use banner::print_banner;
use core::arch::asm;
use core::panic::PanicInfo;
use core::sync::atomic::Ordering;
use exception::*;
use gic::*;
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
mod pmm;
mod probe;
mod qec;
mod ringbuf;
mod shell;
mod smp;
mod stats;
mod sync;
mod timer;
mod uart;
mod utils;

#[unsafe(no_mangle)]
pub extern "C" fn kernel_main() -> () {
    // println!("Kernel booted.");
    mmu::init();
    println!("MMU initialized.");
    let st = mmu::read_state();
    assert!(
        st.flags.mmu && st.flags.dcache && st.flags.icache,
        "MMU/caches not enabled after mmu::init"
    );

    pmm::PMM.init(&layout::layout());
    println!("PMM initialized.");

    match smp::start_secondary() {
        Ok(()) => println!("SMP: core 1 online"),
        Err(e) => println!("SMP: {}", e),
    }

    unsafe {
        init_cpu_interface();
        init_distributor();
    }

    println!("GIC initialized.");

    // Ensure that GICD registers are properly set up
    unsafe {
        assert_eq!((gicd_read_byte(GICD_IPRIORITYR + 30) as u32), 0x80);
        assert_eq!((gicd_read_byte(GICD_IPRIORITYR + 33) as u32), 0x80);
        assert_eq!((gicd_read_byte(GICD_ITARGETSR + 30) as u32), 0x1);
        assert_eq!((gicd_read_byte(GICD_ITARGETSR + 33) as u32), 0x1);
    }

    start_physical_timer(timer_frequency());
    println!("Timer armed.");

    unsafe {
        enable_rx_interrupt();
    }
    unmask_irq();
    println!("Enabled interrupts.");

    let (major, minor) = crate::smp::psci_version();
    println!("SMP: using PSCI version {}.{}", major, minor);

    // print_banner();
    // println!("\n\n");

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
    }
    println!("{}", info);
    loop {
        unsafe {
            core::arch::asm!("wfe");
        }
    }
}
