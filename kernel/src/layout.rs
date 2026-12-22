use crate::println;
use core::ptr::addr_of;
pub use kcore::layout::{Layout, Region};

// Section boundaries defined in linker.ld (and the stack in boot.S).
// These are addresses with nothing stored at them: never read them,
// only take their address with addr_of!.
extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
    static _stack_bottom: u8;
    static _stack_top: u8;
    static __guard_start: u8;
    static __guard_end: u8;
    static _stack_el1_bottom: u8;
    static _stack_el1_top: u8;
}

// Taking the address of an extern static needed `unsafe` on older
// compilers; newer ones don't, so allow the block either way.
#[allow(unused_unsafe)]
pub fn layout() -> Layout {
    unsafe {
        Layout {
            text: Region {
                start: addr_of!(__text_start) as usize,
                end: addr_of!(__text_end) as usize,
            },
            rodata: Region {
                start: addr_of!(__rodata_start) as usize,
                end: addr_of!(__rodata_end) as usize,
            },
            data: Region {
                start: addr_of!(__data_start) as usize,
                end: addr_of!(__data_end) as usize,
            },
            bss: Region {
                start: addr_of!(__bss_start) as usize,
                end: addr_of!(__bss_end) as usize,
            },
            stack: Region {
                start: addr_of!(_stack_bottom) as usize,
                end: addr_of!(_stack_top) as usize,
            },
            guard: Region {
                start: addr_of!(__guard_start) as usize,
                end: addr_of!(__guard_end) as usize,
            },
            stack_el1: Region {
                start: addr_of!(_stack_el1_bottom) as usize,
                end: addr_of!(_stack_el1_top) as usize,
            },
        }
    }
}

/// Print every section's address range (the shell's `layout`).
pub fn print() {
    let l = layout();
    let rows = [
        (".text", l.text),
        (".rodata", l.rodata),
        (".data", l.data),
        (".bss", l.bss),
        ("guard", l.guard),
        ("stack", l.stack),
        ("exc stk", l.stack_el1),
    ];
    for (name, r) in rows {
        println!(
            "{:<8} {:#010x} - {:#010x}  ({:#x} bytes)",
            name,
            r.start,
            r.end,
            r.size()
        );
    }
}
