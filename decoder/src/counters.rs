//! What the processor counted while the decoder worked: cache misses and the
//! like. The times say how long a window takes; these say why.
//!
//! Every ARMv8 core has a few counters that software can point at events. On
//! krust the kernel reads them itself (kernel/src/pmu.rs), on Linux through
//! `perf_event_open` (bench/src/sys.rs). Both count the events listed here, so
//! the two can be compared.
//!
//! They are read twice per batch of shots, not around every window: reading
//! them takes time, on Linux a system call, and would change what is measured.
//! So a count also takes in what a decoder core does between windows, which is
//! mostly waiting for rounds. To count decoding alone, make the period so short
//! that there is no waiting (100 ns, say). The report shows how many of the
//! windows waited for their decoder: near 100%, the decoder never waited.

use core::fmt;

/// The events, by their numbers in the ARM architecture, and what they mean.
/// Six, because a Cortex-A72 can count that many at once, besides its cycles.
pub const EVENTS: [(u32, &str); 6] = [
    (0x08, "instructions"),
    (0x03, "L1 data cache misses"),
    (0x17, "L2 cache misses"),
    (0x05, "data TLB misses"), // of the first level: 32 pages on an A72
    (0x10, "mispredicted branches"),
    (0x01, "L1 instruction cache misses"),
];

/// Cycles, and then each of `EVENTS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts(pub [u64; 1 + EVENTS.len()]);

impl Counts {
    /// `const`, so krust can keep one in a static.
    pub const ZERO: Counts = Counts([0; 1 + EVENTS.len()]);

    /// Add what was counted between two readings.
    pub fn add_since(&mut self, before: Counts, after: Counts) {
        for (sum, (a, b)) in self.0.iter_mut().zip(before.0.iter().zip(after.0)) {
            *sum += b - a;
        }
    }

    /// Add another core's counts.
    pub fn add(&mut self, other: Counts) {
        self.add_since(Counts::ZERO, other);
    }

    /// Print them per window, or nothing if nothing was counted.
    pub fn report(&self, w: &mut dyn fmt::Write, windows: u64) -> fmt::Result {
        if *self == Counts::ZERO || windows == 0 {
            return Ok(());
        }
        writeln!(w, "counted per window, waiting included:")?;
        let names = core::iter::once("cycles").chain(EVENTS.map(|(_, name)| name));
        for (name, n) in names.zip(self.0) {
            // Two decimals, without floating point: krust's kernel has none.
            let hundredths = (n as u128 * 100 + windows as u128 / 2) / windows as u128;
            writeln!(
                w,
                "  {name:<28} {:>8}.{:02}",
                hundredths / 100,
                hundredths % 100
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_and_averages() {
        let (a, b) = (Counts([10; 7]), Counts([20, 11, 10, 12, 1000, 10, 10]));
        let mut sum = Counts::ZERO;
        sum.add_since(a, b);
        assert_eq!(sum, Counts([10, 1, 0, 2, 990, 0, 0]));
        sum.add(sum);
        assert_eq!(sum, Counts([20, 2, 0, 4, 1980, 0, 0]));

        let mut s = std::string::String::new();
        sum.report(&mut s, 3).unwrap();
        let lines: std::vec::Vec<_> = s.lines().collect();
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[1], "  cycles                              6.67");
        assert_eq!(lines[3], "  L1 data cache misses                0.00");
        assert_eq!(lines[5], "  data TLB misses                   660.00");
    }

    #[test]
    fn nothing_counted_nothing_said() {
        let mut s = std::string::String::new();
        Counts::ZERO.report(&mut s, 100).unwrap();
        Counts([1; 7]).report(&mut s, 0).unwrap();
        assert_eq!(s, "");
    }
}
