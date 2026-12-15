use crate::sync::SpinLock;
use crate::{println, read_sysreg};

const BUCKET_SZ: usize = 1024;

pub struct Histogram {
    buckets: [u32; BUCKET_SZ], // buckets[t] = number of samples that took t ticks
    overflow: u32,             // samples >= 1024 ticks
    count: u32,
    min: u64,
    max: u64,
}

impl Histogram {
    pub const fn new() -> Self {
        Self {
            buckets: [0; BUCKET_SZ],
            overflow: 0,
            count: 0,
            min: u64::MAX,
            max: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn record(&mut self, ticks: u64) {
        self.count += 1;
        self.min = self.min.min(ticks);
        self.max = self.max.max(ticks);
        if ticks < BUCKET_SZ as u64 {
            self.buckets[ticks as usize] += 1;
        } else {
            self.overflow += 1;
        }
    }

    pub fn percentile(&self, per_mille: u32) -> Option<u32> {
        if self.count == 0 {
            return None;
        }
        let target = (self.count as u64 * per_mille as u64 + 999) / 1000;
        let mut sum: u64 = 0;
        for (i, &c) in self.buckets.iter().enumerate() {
            sum += c as u64;
            if sum >= target {
                return Some(i as u32);
            }
        }
        None // the target sample is in the overflow (≥ 1024 ticks)
    }

    pub fn print(&self, label: &str) {
        if self.count == 0 {
            println!("{}: no samples", label);
            return;
        }
        let freq = read_sysreg!("CNTFRQ_EL0");
        let ns = |ticks: u64| ticks * 1_000_000_000 / freq;

        println!(
            "{}: {} samples, {} overflow (>= {} ticks)",
            label, self.count, self.overflow, BUCKET_SZ
        );
        println!("  min   {:>6} ticks  {:>9} ns", self.min, ns(self.min));
        for (name, per_mille) in [("p50", 500), ("p99", 990), ("p99.9", 999)] {
            match self.percentile(per_mille) {
                Some(t) => println!("  {:<5} {:>6} ticks  {:>9} ns", name, t, ns(t as u64)),
                None => println!(
                    "  {:<5} >{:>5} ticks  >{:>8} ns",
                    name,
                    BUCKET_SZ,
                    ns(BUCKET_SZ as u64)
                ),
            }
        }
        println!("  max   {:>6} ticks  {:>9} ns", self.max, ns(self.max));
    }
}

// Shared by the `ping` shell command (core 0 only). 8 KB total: too big for
// the stack, so they live here, behind locks.
pub static RTT: SpinLock<Histogram> = SpinLock::new(Histogram::new());
pub static ON_CORE1: SpinLock<Histogram> = SpinLock::new(Histogram::new());
// Per-decode times for the `decode` shell command.
pub static DECODE: SpinLock<Histogram> = SpinLock::new(Histogram::new());
