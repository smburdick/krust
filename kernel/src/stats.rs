use crate::read_sysreg;
use crate::sync::SpinLock;
use crate::uart::{UartWriter, UART_LOCK};
use core::fmt::{self, Write};

/// The histogram lives in the decoder crate so krust and the Linux bench
/// compute and print latency statistics identically.
pub use decoder::hist::Histogram;

/// Print a histogram on the UART (the text comes from `Histogram::report`
/// and `Histogram::dump`; this just routes it to the console).
pub trait Print {
    /// Summary: min, percentiles, max.
    fn print(&self, label: &str);
    /// Every non-empty bucket, as CSV, for plotting.
    fn print_buckets(&self, label: &str);
}

impl Print for Histogram {
    fn print(&self, label: &str) {
        let freq = read_sysreg!("CNTFRQ_EL0");
        let _guard = UART_LOCK.lock_irqsave(); // whole report in one piece
        let _ = self.report(&mut Crlf, label, freq);
    }

    fn print_buckets(&self, label: &str) {
        let freq = read_sysreg!("CNTFRQ_EL0");
        let _guard = UART_LOCK.lock_irqsave();
        let _ = self.dump(&mut Crlf, label, freq);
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
// Per-decode times for the `decode`, `decode1` and `stream` shell commands.
pub static DECODE: SpinLock<Histogram> = SpinLock::new(Histogram::new());
// Due-to-correction times for `stream`, and for `mstream` from when a
// syndrome was due to its correction being available in order.
pub static LATENCY: SpinLock<Histogram> = SpinLock::new(Histogram::new());
// `mstream`: from when a syndrome was due to its own decode finishing.
pub static DECODED: SpinLock<Histogram> = SpinLock::new(Histogram::new());
