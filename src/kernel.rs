
#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::arch::asm;

mod uart;
mod exception;
mod gic;
mod timer;
mod ringbuf;
mod shell;
mod utils;
mod probe;
mod mmu;
mod board;
mod layout;
mod banner;

use uart::*;
use gic::*;
use timer::*;
use exception::*;
use shell::*;
use banner::print_banner;


#[unsafe(no_mangle)]
pub extern "C" fn kernel_main() -> () {

    // println!("Kernel booted.");
    mmu::init();
    println!("MMU initialized.");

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
