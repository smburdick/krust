use core::ptr::{read_volatile, write_volatile};
use core::hint::spin_loop;
use core::fmt::{self, Write};
use crate::ringbuf::RingBuffer;
use crate::board::UART_BASE;
use crate::sync::SpinLock;

const UART_DR: *mut u32 = UART_BASE as *mut u32; // data reg
const UART_FR: *const u32 = (UART_BASE + 0x18) as *const u32; // flag reg

const UART_FR_TXFF: u32 = 1 << 5; // indication that fifo is full

const UARTIMSC: *mut u32 = (UART_BASE + 0x38) as *mut u32;
const RXIM: u32 = 1 << 4;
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

pub unsafe fn enable_rx_interrupt() {
    let mut reg: u32 = read_volatile(UARTIMSC);
    reg = reg | (RXIM as u32);
    write_volatile(UARTIMSC, reg);
}

pub unsafe fn try_read_byte() -> Option<u8> {
    let val = read_volatile(UART_FR);
    if val & RXFE != 0 {
        return None;
    }
    return Some((read_volatile(UART_DR) & 0xFF) as u8);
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
