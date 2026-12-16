#[repr(C)]
pub struct ExceptionFrame {
    pub x: [u64; 31],
    pub sp: u64,
    pub elr: u64,
    pub spsr: u64,
    pub esr: u64,
}

use crate::gic::*;
use crate::probe::handle_fault;
use crate::timer::*;
use crate::uart::*;
use crate::{println, read_sysreg};
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

pub static GLOBAL_TICK_CTR: AtomicU64 = AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn exception_handler(frame: &mut ExceptionFrame) -> () {
    let ec = (frame.esr >> 26) & 0x3f;
    match ec {
        0x0 => {
            println!("Invalid instruction.");
        }
        0x25 => {
            // faulty address
            if handle_fault(frame.esr) {
                frame.elr += 4;
                return;
            }
            let far_el1: u64 = read_sysreg!("FAR_EL1");
            let guard = crate::layout::layout().guard;
            if guard.contains(far_el1 as usize) {
                println!("Kernel stack overflow.");
            } else {
                println!("Faulty address.");
            }
            println!(
                "FAR_EL1 = {:#010x}, ELR = {:#010x}, DFSC = {:#05x}",
                far_el1,
                frame.elr,
                frame.esr & 0x3F
            );
        }
        _ => {
            println!("Unexpected exception EC={:#x} ESR={:#x}", ec, frame.esr);
        }
    }
    unsafe {
        loop {
            asm!("wfe");
        }
    }
}

#[no_mangle]
pub extern "C" fn irq_handler_rs(_frame: &mut ExceptionFrame) {
    let id = unsafe { acknowledge_interrupt() };

    let _pending = unsafe { gicd_read(0x200) }; // GICD_ISPENDR0
    let _active = unsafe { gicd_read(0x300) }; // GICD_ISACTIVER0

    if id >= 1020 {
        return;
    }
    if id == 30 {
        start_physical_timer(62_500_000);
        GLOBAL_TICK_CTR.fetch_add(1, Ordering::Relaxed);
    } else if id == 33 {
        unsafe {
            while let Some(b) = try_read_byte() {
                RX.push(b);
            }
        }
    } else {
        println!("unexpected IRQ: {:#x}", id);
    }
    unsafe {
        end_interrupt(id);
    }
}

pub fn unmask_irq() {
    unsafe {
        asm!("msr DAIFClr, #2", options(nomem, nostack));
    }
}
