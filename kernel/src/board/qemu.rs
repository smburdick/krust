pub const UART_BASE: usize = 0x0900_0000; // QEMU VIRT_UART PL011 device

pub const GICD_BASE: usize = 0x800_0000;
pub const GICC_BASE: usize = 0x801_0000; // GICv2 CPU interface
pub const GICR_BASE: usize = 0x80A_0000; // GICv3 redistributors (core 0 first)

pub const DEVICE_BASE: u64 = 0x0000_0000; // first GB: flash, GIC, UART
pub const RAM_BASE: u64 = 0x4000_0000; // second GB: RAM
pub const RAM_SIZE: u64 = if decoder::LARGE { 512 } else { 128 } * 1024 * 1024;

pub const UART0_IRQ: u32 = 33;

pub const PAGE_SIZE: u64 = 4 * 1024; // L3 entry

// QEMU models no cache; same geometry as the Pi so the allocator is tested the same way
pub const L2_SIZE: u64 = 1024 * 1024; // 1 MB, shared by all cores
pub const L2_WAYS: u64 = 16;

pub const UART_CLOCK_HZ: u32 = 24_000_000;
