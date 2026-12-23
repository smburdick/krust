//! Latency histogram, shared by krust and the Linux bench so both compute
//! percentiles the same way and print identical reports.
//!
//! Durations are in counter ticks. Below `EXACT` ticks every value has its
//! own bucket. Above, buckets are logarithmic: each power of two is split
//! into `SUB` buckets, so a value is known to within 1/SUB (1.6%) all the way
//! up to 2^64. min and max are always exact. (The same idea as
//! HdrHistogram: fixed memory, bounded relative error, any range.)

use core::fmt;

/// Values below this are recorded exactly (~16 us at QEMU's 62.5 MHz).
pub const EXACT: u64 = 1024;
const EXACT_BITS: u32 = 10; // EXACT = 2^10
const SUB_BITS: u32 = 6;
const SUB: usize = 1 << SUB_BITS; // buckets per power of two above EXACT
const BUCKETS: usize = EXACT as usize + (64 - EXACT_BITS as usize) * SUB;

pub struct Histogram {
    buckets: [u32; BUCKETS],
    count: u32,
    above_exact: u32, // samples >= EXACT ticks
    min: u64,
    max: u64,
}

/// Bucket index for a value.
fn bucket(t: u64) -> usize {
    if t < EXACT {
        return t as usize;
    }
    let e = 63 - t.leading_zeros(); // t is in [2^e, 2^(e+1)), e >= 10
    let sub = (t >> (e - SUB_BITS)) as usize & (SUB - 1); // next 6 bits
    EXACT as usize + (e - EXACT_BITS) as usize * SUB + sub
}

/// Smallest value that lands in bucket `i`.
fn bucket_min(i: usize) -> u64 {
    if i < EXACT as usize {
        return i as u64;
    }
    let k = i - EXACT as usize;
    let e = EXACT_BITS + (k / SUB) as u32;
    let sub = (k % SUB) as u64;
    (SUB as u64 + sub) << (e - SUB_BITS)
}

/// Largest value that lands in bucket `i` (what percentiles report, so a
/// percentile above EXACT is an upper bound, at most 1.6% high).
fn bucket_max(i: usize) -> u64 {
    if i < EXACT as usize {
        return i as u64;
    }
    let e = EXACT_BITS + ((i - EXACT as usize) / SUB) as u32;
    bucket_min(i) + ((1u64 << (e - SUB_BITS)) - 1)
}

impl Histogram {
    pub const fn new() -> Self {
        Self {
            buckets: [0; BUCKETS],
            count: 0,
            above_exact: 0,
            min: u64::MAX,
            max: 0,
        }
    }

    /// Clear in place. (Not `*self = Self::new()`: that builds an 18 KB
    /// temporary on the stack and copies it over, which overflowed krust's
    /// 16 KB stack.)
    pub fn reset(&mut self) {
        self.buckets.fill(0);
        self.count = 0;
        self.above_exact = 0;
        self.min = u64::MAX;
        self.max = 0;
    }

    pub fn record(&mut self, ticks: u64) {
        self.count += 1;
        self.min = self.min.min(ticks);
        self.max = self.max.max(ticks);
        if ticks >= EXACT {
            self.above_exact += 1;
        }
        self.buckets[bucket(ticks)] += 1;
    }

    /// Add all of another histogram's samples, as if they had been recorded
    /// here: decoder cores each keep their own and put them together at the end.
    pub fn merge(&mut self, other: &Histogram) {
        for (a, b) in self.buckets.iter_mut().zip(&other.buckets) {
            *a += b;
        }
        self.count += other.count;
        self.above_exact += other.above_exact;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// Samples that took >= EXACT ticks.
    pub fn above_exact(&self) -> u32 {
        self.above_exact
    }

    pub fn min(&self) -> Option<u64> {
        (self.count > 0).then_some(self.min)
    }

    pub fn max(&self) -> Option<u64> {
        (self.count > 0).then_some(self.max)
    }

    /// Smallest t such that at least `per_100k`/100000 of the samples took
    /// <= t ticks (exact below EXACT; above, an upper bound within 1.6%,
    /// and never more than max). None if there are no samples.
    pub fn percentile(&self, per_100k: u32) -> Option<u64> {
        if self.count == 0 {
            return None;
        }
        let target = (self.count as u64 * per_100k as u64)
            .div_ceil(100_000)
            .max(1);
        let mut sum: u64 = 0;
        for (i, &c) in self.buckets.iter().enumerate() {
            sum += c as u64;
            if sum >= target {
                return Some(bucket_max(i).min(self.max));
            }
        }
        Some(self.max)
    }

    /// Write the standard report: count, min, p50, p99, p99.9, p99.99, max,
    /// in ticks and in nanoseconds (`freq` = counter frequency in Hz).
    /// Values marked `~` are from log buckets (upper bounds, within 1.6%).
    pub fn report(&self, w: &mut dyn fmt::Write, label: &str, freq: u64) -> fmt::Result {
        if self.count == 0 {
            return writeln!(w, "{}: no samples", label);
        }
        let freq = freq.max(1) as u128;
        let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq) as u64;
        let line = |w: &mut dyn fmt::Write, name: &str, t: u64, exact: bool| {
            let mark = if exact { ' ' } else { '~' };
            writeln!(
                w,
                "  {:<6} {}{:>8} ticks  {}{:>10} ns",
                name,
                mark,
                t,
                mark,
                ns(t)
            )
        };

        writeln!(
            w,
            "{}: {} samples, {} >= {} ticks",
            label, self.count, self.above_exact, EXACT
        )?;
        line(w, "min", self.min, true)?;
        for (name, per_100k) in [
            ("p50", 50_000),
            ("p99", 99_000),
            ("p99.9", 99_900),
            ("p99.99", 99_990),
        ] {
            let t = self.percentile(per_100k).unwrap_or(0);
            line(w, name, t, t < EXACT || t == self.max)?;
        }
        line(w, "max", self.max, true)
    }

    /// Write the whole distribution, for plotting: one CSV line per
    /// non-empty bucket, `lo,hi,count`, where every sample in the bucket
    /// took between lo and hi ticks inclusive (lo == hi below EXACT).
    /// Framed by a header and an `end histogram` line so the block can be
    /// cut out of a longer console log.
    pub fn dump(&self, w: &mut dyn fmt::Write, label: &str, freq: u64) -> fmt::Result {
        writeln!(
            w,
            "histogram {}: {} samples, counter {} Hz",
            label, self.count, freq
        )?;
        writeln!(w, "lo_ticks,hi_ticks,count")?;
        for (i, &c) in self.buckets.iter().enumerate() {
            if c > 0 {
                writeln!(w, "{},{},{}", bucket_min(i), bucket_max(i), c)?;
            }
        }
        writeln!(w, "end histogram")
    }
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_consistent() {
        // every value lands in a bucket whose range contains it, with the
        // promised relative error, and bucket indices never go backwards
        let mut last = 0;
        let mut t = 0u64;
        while t < u64::MAX / 3 {
            let i = bucket(t);
            assert!(i < BUCKETS);
            assert!(i >= last);
            last = i;
            let hi = bucket_max(i);
            assert!(hi >= t, "t={t} bucket_max={hi}");
            assert!(bucket_min(i) <= t, "t={t} bucket_min={}", bucket_min(i));
            if t >= EXACT {
                assert!(
                    (hi - t) as f64 / t as f64 <= 1.0 / SUB as f64,
                    "t={t} hi={hi}"
                );
            } else {
                assert_eq!(hi, t);
            }
            t = if t < 5000 { t + 1 } else { t + t / 97 + 1 };
        }
        assert_eq!(bucket(u64::MAX), BUCKETS - 1);
    }

    #[test]
    fn buckets_tile_the_range() {
        // consecutive buckets are adjacent, with no gaps or overlaps, from 0
        // to u64::MAX, and each bucket's bounds map back to it
        assert_eq!(bucket_min(0), 0);
        for i in 0..BUCKETS {
            assert!(bucket_min(i) <= bucket_max(i));
            assert_eq!(bucket(bucket_min(i)), i);
            assert_eq!(bucket(bucket_max(i)), i);
            if i + 1 < BUCKETS {
                assert_eq!(bucket_max(i) + 1, bucket_min(i + 1), "bucket {i}");
            }
        }
        assert_eq!(bucket_max(BUCKETS - 1), u64::MAX);
    }

    #[test]
    fn dump_format() {
        let mut h = Histogram::new();
        for t in [125, 125, 312, 40_000, 40_100] {
            h.record(t);
        }
        let mut s = String::new();
        h.dump(&mut s, "decode", 62_500_000).unwrap();
        // 40000 and 40100 share a 512-tick bucket: [39936, 40447]
        assert_eq!(
            s,
            "histogram decode: 5 samples, counter 62500000 Hz\n\
             lo_ticks,hi_ticks,count\n\
             125,125,2\n\
             312,312,1\n\
             39936,40447,2\n\
             end histogram\n"
        );
        // counts in the dump always add up to the sample count
        let mut h = Histogram::new();
        let mut t = 1u64;
        for _ in 0..10_000 {
            t = t
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            h.record(t >> 48);
        }
        let mut s = String::new();
        h.dump(&mut s, "x", 1).unwrap();
        let total: u64 = s
            .lines()
            .filter_map(|l| l.rsplit(',').next()?.parse::<u64>().ok())
            .sum();
        assert_eq!(total, 10_000);
    }

    #[test]
    fn percentiles() {
        let mut h = Histogram::new();
        for t in 1..=1000 {
            h.record(t); // one sample each at 1..=1000 ticks
        }
        assert_eq!(h.percentile(50_000), Some(500));
        assert_eq!(h.percentile(99_000), Some(990));
        assert_eq!(h.percentile(99_900), Some(999));
        assert_eq!((h.min(), h.max()), (Some(1), Some(1000)));
        h.record(50_000);
        assert_eq!(h.above_exact(), 1);
        assert_eq!(h.percentile(100_000), Some(50_000)); // capped at max
        let mut h = Histogram::new();
        for _ in 0..10 {
            h.record(30_000);
        }
        let p = h.percentile(50_000).unwrap();
        assert!((30_000..=30_000 * 65 / 64).contains(&p) || p == 30_000);
    }

    /// Merging two halves gives the same histogram as recording everything in
    /// one, and an empty one changes nothing.
    #[test]
    fn merge() {
        let dump = |h: &Histogram| {
            let mut s = String::new();
            h.report(&mut s, "x", 1).unwrap();
            h.dump(&mut s, "x", 1).unwrap();
            s
        };
        let (mut a, mut b, mut all) = (Histogram::new(), Histogram::new(), Histogram::new());
        for i in 0..5_000u64 {
            let t = i * i % 7_919; // some above EXACT, some below
            if i % 3 == 0 { &mut a } else { &mut b }.record(t);
            all.record(t);
        }
        a.merge(&b);
        assert_eq!(dump(&a), dump(&all));
        a.merge(&Histogram::new());
        assert_eq!(dump(&a), dump(&all));
        let mut empty = Histogram::new();
        empty.merge(&all);
        assert_eq!(dump(&empty), dump(&all));
    }

    #[test]
    fn report_format() {
        let mut h = Histogram::new();
        h.record(125);
        h.record(312);
        let mut s = String::new();
        h.report(&mut s, "decode", 62_500_000).unwrap();
        assert_eq!(
            s,
            "decode: 2 samples, 0 >= 1024 ticks\n\
             \x20 min          125 ticks         2000 ns\n\
             \x20 p50          125 ticks         2000 ns\n\
             \x20 p99          312 ticks         4992 ns\n\
             \x20 p99.9        312 ticks         4992 ns\n\
             \x20 p99.99       312 ticks         4992 ns\n\
             \x20 max          312 ticks         4992 ns\n"
        );
        h.record(40_000);
        let mut s = String::new();
        h.report(&mut s, "decode", 62_500_000).unwrap();
        assert!(s.contains("1 >= 1024 ticks"), "{s}");
        assert!(
            s.contains("  max        40000 ticks       640000 ns"),
            "{s}"
        );
    }

    /// `percentile` against the plain definition: sort the samples, and take the
    /// first that enough of them don't exceed. Every latency in a report comes
    /// through this function.
    #[test]
    fn percentiles_by_definition() {
        let mut rng = crate::rng::XorShift64::new(4);
        for n in [1usize, 2, 9, 1000, 99_999, 100_000, 250_000] {
            for bits in [4, 9, 12, 20, 40] {
                // Lots of small values and few large ones, as latencies are, on
                // both sides of EXACT.
                let mut h = Histogram::new();
                let mut all: Vec<u64> = (0..n)
                    .map(|_| rng.next_u64() >> (64 - 1 - rng.next_u64() % bits))
                    .collect();
                all.iter().for_each(|&t| h.record(t));
                all.sort();
                assert_eq!((h.min(), h.max()), (Some(all[0]), Some(all[n - 1])));
                for per_100k in [1, 50_000, 99_000, 99_900, 99_990, 100_000] {
                    // the smallest k with k / n >= per_100k / 100000
                    let k = (n * per_100k as usize).div_ceil(100_000).max(1);
                    let (exact, got) = (all[k - 1], h.percentile(per_100k).unwrap());
                    if exact < EXACT {
                        assert_eq!(got, exact, "{per_100k} of {n}, {bits} bits");
                    } else {
                        assert!(
                            exact <= got && got - exact <= exact / 64,
                            "{per_100k} of {n}, {bits} bits: {got} for {exact}"
                        );
                    }
                }
            }
        }
        assert_eq!(Histogram::new().percentile(50_000), None);
    }

    /// Nothing of one run is left in the next: krust uses the same histograms for
    /// every run between two boots.
    #[test]
    fn reset_clears_everything() {
        let print = |h: &Histogram| {
            let mut s = String::new();
            h.report(&mut s, "x", 1).unwrap();
            h.dump(&mut s, "x", 1).unwrap();
            s
        };
        let mut used = Histogram::new();
        for t in [0, 3, 1023, 1024, 70_000, u64::MAX] {
            used.record(t);
        }
        used.reset();
        assert_eq!(print(&used), print(&Histogram::new()));
        let mut new = Histogram::new();
        for t in [500, 2_000] {
            used.record(t);
            new.record(t);
        }
        assert_eq!(print(&used), print(&new));
    }

    // TODO(test, P3): an empty histogram reports "no samples"; values above EXACT
    // are marked `~`. Also decide what happens at 2^32 samples: `count` is a u32
    // and wraps silently in release builds, and `mstream` accepts an n that big.
}
