use crate::println;
use core::ptr::addr_of;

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

/// A half-open address range: [start, end).
#[derive(Clone, Copy)]
pub struct Region {
    pub start: usize,
    pub end: usize,
}

impl Region {
    pub fn size(&self) -> usize {
        self.end - self.start
    }
    pub fn contains(&self, addr: usize) -> bool {
        self.start <= addr && addr < self.end
    }
}

pub struct Layout {
    pub text: Region,
    pub rodata: Region,
    pub data: Region,
    pub bss: Region,
    pub stack: Region,
    pub guard: Region,
    pub stack_el1: Region, // exception stack (SP_EL1)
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

impl Layout {
    pub fn print(&self) {
        let rows = [
            (".text", self.text),
            (".rodata", self.rodata),
            (".data", self.data),
            (".bss", self.bss),
            ("guard", self.guard),
            ("stack", self.stack),
            ("exc stk", self.stack_el1),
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
}
