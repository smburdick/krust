pub const UART_BASE: usize = 0xFE20_1000; // PL011 UART0

pub const GICD_BASE: usize = 0xFF84_1000; // GIC-400 distributor
pub const GICC_BASE: usize = 0xFF84_2000; // GIC-400 CPU interface
pub const GICR_BASE: usize = 0; // Unused on Pi4.

pub const PM_BASE: usize = 0xFE10_0000; // power manager: watchdog and reset

pub const DEVICE_BASE: u64 = 0xC000_0000; // fourth GB: flash, GIC, UART
pub const RAM_BASE: u64 = 0x0;
pub const RAM_SIZE: u64 = if decoder::LARGE { 512 } else { 128 } * 1024 * 1024;

pub const UART0_IRQ: u32 = 153;

pub const PAGE_SIZE: u64 = 4 * 1024; // L3 entry

pub const L2_SIZE: u64 = 1024 * 1024; // 1 MB, shared by all cores
pub const L2_WAYS: u64 = 16;

pub const UART_CLOCK_HZ: u32 = 48_000_000;
