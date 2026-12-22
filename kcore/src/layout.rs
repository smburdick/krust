//! Where the kernel's sections are. The kernel's layout.rs fills these in
//! from the linker's symbols.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_is_half_open() {
        let r = Region {
            start: 0x1000,
            end: 0x3000,
        };
        assert_eq!(r.size(), 0x2000);
        assert!(!r.contains(0xfff) && r.contains(0x1000));
        assert!(r.contains(0x2fff) && !r.contains(0x3000));
        let empty = Region { start: 8, end: 8 };
        assert!(!empty.contains(8));
    }
}
