use crate::board::{UART_BASE, UART_CLOCK_HZ};
use crate::ringbuf::RingBuffer;
use crate::sync::SpinLock;
use core::fmt::{self, Write};
use core::hint::spin_loop;
use core::ptr::{read_volatile, write_volatile};

const UART_DR: *mut u32 = UART_BASE as *mut u32; // data reg
const UART_FR: *const u32 = (UART_BASE + 0x18) as *const u32; // flag reg

const UART_FR_TXFF: u32 = 1 << 5; // indication that fifo is full

const UART_IBRD: *mut u32 = (UART_BASE + 0x24) as *mut u32; // integer baud divisor
const UART_FBRD: *mut u32 = (UART_BASE + 0x28) as *mut u32; // fractional divisor, in 64ths
const UART_LCRH: *mut u32 = (UART_BASE + 0x2C) as *mut u32; // line control
const UART_CR: *mut u32 = (UART_BASE + 0x30) as *mut u32; // control
const UART_ICR: *mut u32 = (UART_BASE + 0x44) as *mut u32; // interrupt clear

const UART_FR_BUSY: u32 = 1 << 3; // still transmitting
const LCRH_8N1_FIFO: u32 = (0b11 << 5) | (1 << 4); // 8 data bits, FIFOs on (0x70)
const CR_ENABLE: u32 = (1 << 9) | (1 << 8) | 1; // RX on, TX on, UART on (0x301)
const ICR_ALL: u32 = 0x7FF; // clear every interrupt

const BAUD: u32 = 115_200;

/// PL011 divisors for `baud` from a `clock` Hz UART clock:
/// clock / (16 * baud), as (integer part, fraction in 64ths), rounded.
/// Pi 4 (48 MHz, 115200 baud): (26, 3).
const fn baud_divisors(clock: u32, baud: u32) -> (u32, u32) {
    let div64 = (4 * clock as u64 + baud as u64 / 2) / baud as u64;
    ((div64 >> 6) as u32, (div64 & 63) as u32)
}
const _: () = assert!(baud_divisors(48_000_000, 115_200).0 == 26);
const _: () = assert!(baud_divisors(48_000_000, 115_200).1 == 3);

const UARTIMSC: *mut u32 = (UART_BASE + 0x38) as *mut u32;
const RXIM: u32 = 1 << 4; // RX FIFO reached its trigger level
const RTIM: u32 = 1 << 6; // bytes waiting, line gone quiet
const RXFE: u32 = 1 << 4;

pub static UART_LOCK: SpinLock<()> = SpinLock::new(());
pub static RX: RingBuffer<u8, 256> = RingBuffer::new();

pub struct UartWriter;

impl Write for UartWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str_raw(s);
        Ok(())
    }
}

fn write_byte_raw(byte: u8) {
    unsafe {
        while read_volatile(UART_FR) & UART_FR_TXFF != 0 {
            spin_loop();
        }
        write_volatile(UART_DR, byte as u32);
    }
}

fn write_str_raw(message: &str) {
    for byte in message.bytes() {
        write_byte_raw(byte);
    }
}

/// Configure the UART: 115200 baud, 8 data bits, no parity, 1 stop bit,
/// FIFOs on. Call first thing in kernel_main, before anything prints. Works
/// with the MMU off (device registers need no mapping then).
pub fn init() {
    let (ibrd, fbrd) = baud_divisors(UART_CLOCK_HZ, BAUD);
    unsafe {
        while read_volatile(UART_FR) & UART_FR_BUSY != 0 {
            spin_loop();
        }
        // The speed can't change while it's running.
        write_volatile(UART_CR, 0);
        // clear pending interrupts.
        write_volatile(UART_ICR, ICR_ALL);

        write_volatile(UART_IBRD, ibrd);
        write_volatile(UART_FBRD, fbrd);
        write_volatile(UART_LCRH, LCRH_8N1_FIFO);
        write_volatile(UART_CR, CR_ENABLE);
    }
}

pub unsafe fn enable_rx_interrupt() {
    let mut reg: u32 = read_volatile(UARTIMSC);
    reg |= RXIM | RTIM;
    write_volatile(UARTIMSC, reg);
}

pub unsafe fn try_read_byte() -> Option<u8> {
    let val = read_volatile(UART_FR);
    if val & RXFE != 0 {
        return None;
    }
    Some((read_volatile(UART_DR) & 0xFF) as u8)
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _guard = $crate::uart::UART_LOCK.lock_irqsave();
        let _ = write!($crate::uart::UartWriter, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => {{
        $crate::print!("\r\n");
    }};
    ($($arg:tt)*) => {{
        $crate::print!("{}\r\n", format_args!($($arg)*));
    }};
}
