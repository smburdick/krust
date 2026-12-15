use crate::read_sysreg;
use crate::sync::SpinLock;
use crate::uart::{UartWriter, UART_LOCK};
use core::fmt::{self, Write};

/// The histogram lives in the decoder crate so krust and the Linux bench
/// compute and print latency statistics identically.
pub use decoder::hist::Histogram;

/// Print a histogram report on the UART (the text comes from
/// `Histogram::report`; this just routes it to the console).
pub trait Print {
    fn print(&self, label: &str);
}

impl Print for Histogram {
    fn print(&self, label: &str) {
        let freq = read_sysreg!("CNTFRQ_EL0");
        let _guard = UART_LOCK.lock_irqsave(); // whole report in one piece
        let _ = self.report(&mut Crlf, label, freq);
    }
}

/// UART writer that turns "\n" into "\r\n" (the report uses plain "\n").
struct Crlf;

impl Write for Crlf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                UartWriter.write_str("\r\n")?;
            }
            UartWriter.write_str(line)?;
        }
        Ok(())
    }
}

// Shared by the `ping` shell command (core 0 only). 8 KB total: too big for
// the stack, so they live here, behind locks.
pub static RTT: SpinLock<Histogram> = SpinLock::new(Histogram::new());
pub static ON_CORE1: SpinLock<Histogram> = SpinLock::new(Histogram::new());
// Per-decode times for the `decode` shell command.
pub static DECODE: SpinLock<Histogram> = SpinLock::new(Histogram::new());
