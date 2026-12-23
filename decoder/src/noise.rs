//! How often, and for how long, does a core stop running our program?
//!
//! A decoder that is held up for 3 ms misses 3,000 rounds, and it may happen once
//! in an hour. Decoding is a poor way to find out: most of a decoding run goes
//! into preparing shots, and a stall only shows if it falls in the rest. So this
//! does nothing but watch. Each core reads the clock, over and over. Two readings
//! are normally some tens of nanoseconds apart; if one comes much later, the core
//! was doing something else in between: a *gap*.
//!
//! ```text
//!   readings   | | | | | | | |                | | | | | | |
//!                            <----- gap ----->
//! ```
//!
//! Every gap of at least a threshold is counted, and its length goes into a
//! histogram. The longest ones are also listed, with the time they began. All
//! cores read the same clock, so gaps on different cores can be compared: one that
//! hits all of them at once has another cause than one that hits a single core.
//!
//! What it can't see is whatever slows a core down without stopping it, such as
//! cache misses that another core causes: this loop needs no memory. For that,
//! compare decode times.
//!
//! The idea is old: Linux has it as `hwlat` and `osnoise`, and there are many
//! programs that do the same. This one runs the same code on krust and on Linux.

use crate::hist::Histogram;
use core::fmt;

/// How many of a core's longest gaps are listed.
pub const LONGEST: usize = 64;

/// A stretch of time in which a core didn't run our program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gap {
    /// When it began, in ticks since the watch did.
    pub at: u64,
    pub length: u64,
    /// Whether the operating system ran another task meanwhile, where that is
    /// known. If not, it was the kernel itself: an interrupt, say.
    pub switched: bool,
}

/// What one core saw. About 20 KB, so it lives in a static or on the heap.
pub struct Watch {
    /// The lengths of all gaps.
    pub gaps: Histogram,
    /// The longest gaps, the longest first: `longest[..n_longest]`.
    longest: [Gap; LONGEST],
    n_longest: usize,
    /// All gaps together, in ticks.
    pub total: u64,
    /// How often the core read the clock.
    pub readings: u64,
    /// Ticks spent writing gaps down, during which it wasn't watching.
    pub writing: u64,
}

impl Watch {
    pub const fn new() -> Self {
        Self {
            gaps: Histogram::new(),
            longest: [Gap {
                at: 0,
                length: 0,
                switched: false,
            }; LONGEST],
            n_longest: 0,
            total: 0,
            readings: 0,
            writing: 0,
        }
    }

    pub fn reset(&mut self) {
        self.gaps.reset();
        self.n_longest = 0;
        (self.total, self.readings, self.writing) = (0, 0, 0);
    }

    pub fn longest(&self) -> &[Gap] {
        &self.longest[..self.n_longest]
    }

    fn note(&mut self, gap: Gap) {
        self.gaps.record(gap.length);
        self.total += gap.length;
        // Insert it where it belongs, if it's among the longest. The usual gap is
        // shorter than all of these, and is done after one comparison.
        if self.n_longest == LONGEST && gap.length <= self.longest[LONGEST - 1].length {
            return;
        }
        let mut i = self.n_longest.min(LONGEST - 1);
        while i > 0 && self.longest[i - 1].length < gap.length {
            self.longest[i] = self.longest[i - 1];
            i -= 1;
        }
        self.longest[i] = gap;
        self.n_longest = (self.n_longest + 1).min(LONGEST);
    }
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

/// Watch from `from` to `until`, by `now`'s clock, and add every gap of at least
/// `threshold` ticks to `watch`. All cores are given the same `from`, so they
/// begin together. A core that comes late has missed something, so that is a gap
/// too, from `from` on.
///
/// `switches` says how often this thread has been taken off its core so far, for
/// `Gap::switched`; a kernel without tasks says 0. It is asked after every gap.
pub fn watch<F: FnMut() -> u64, S: FnMut() -> u64>(
    from: u64,
    until: u64,
    threshold: u64,
    watch: &mut Watch,
    mut now: F,
    mut switches: S,
) {
    let mut switched = switches();
    while now() < from {
        core::hint::spin_loop();
    }
    let mut last = from;
    let mut readings = 0; // counted here, not in `watch`: the loop needs no memory
    while last < until {
        let t = now();
        readings += 1;
        let length = t - last;
        if length < threshold {
            last = t;
            continue;
        }
        let s = switches();
        watch.note(Gap {
            at: last - from,
            length,
            switched: s != switched,
        });
        switched = s;
        // Writing it down took a moment too, which must not count as a gap.
        last = now();
        watch.writing += last - t;
    }
    watch.readings += readings;
}

/// What there is to say about a run, printed the same way by krust and the bench.
pub struct Report<'a> {
    pub seconds: u64,
    pub threshold: u64,
    /// The cores, and what each saw.
    pub cores: &'a [(usize, &'a Watch)],
    /// Counter ticks per second.
    pub freq: u64,
}

impl Report<'_> {
    pub fn write(&self, w: &mut dyn fmt::Write) -> fmt::Result {
        let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / self.freq as u128) as u64;
        writeln!(
            w,
            "noise: {} s, gaps of at least {} ns ({} ticks)",
            self.seconds,
            ns(self.threshold),
            self.threshold
        )?;
        for (core, watch) in self.cores {
            let elapsed = self.seconds as u128 * 1_000_000_000;
            writeln!(
                w,
                "core {}: {} gaps, longest {} ns, {} ns in all; a reading every {} ns, {} ns not watching",
                core,
                watch.gaps.count(),
                ns(watch.gaps.max().unwrap_or(0)),
                ns(watch.total),
                elapsed / (watch.readings as u128).max(1),
                ns(watch.writing)
            )?;
        }
        writeln!(w, "longest gaps: core,start_ns,length_ns,switched")?;
        for (core, watch) in self.cores {
            for gap in watch.longest() {
                writeln!(
                    w,
                    "{},{},{},{}",
                    core,
                    ns(gap.at),
                    ns(gap.length),
                    gap.switched as u8
                )?;
            }
        }
        writeln!(w, "end gaps")?;
        for (core, watch) in self.cores {
            // (`dump` takes a &str, and there is no String here.)
            const LABELS: [&str; 8] = [
                "core0", "core1", "core2", "core3", "core4", "core5", "core6", "core7",
            ];
            let label = LABELS.get(*core).unwrap_or(&"core");
            watch.gaps.dump(w, label, self.freq)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::XorShift64;
    use std::cell::Cell;

    /// A clock that moves 3 ticks a reading, except where `stalls` says: when it
    /// has reached the first number, it jumps by the second.
    fn run(from: u64, until: u64, threshold: u64, stalls: &[(u64, u64)]) -> Box<Watch> {
        let mut w = Box::new(Watch::new());
        let (mut t, mut left) = (0, stalls.iter().peekable());
        let now = || {
            t += 3;
            if let Some(&(_, jump)) = left.next_if(|&&(at, _)| t >= at) {
                t += jump;
            }
            t
        };
        watch(from, until, threshold, &mut w, now, || 0);
        w
    }

    #[test]
    fn finds_every_stall() {
        // The clock reads 3, 6, 9 and so on; the watch begins at 99.
        let w = run(
            99,
            3000,
            20,
            &[(300, 50), (900, 10), (1500, 400), (2400, 17)],
        );
        // 300 becomes 350: 53 after the reading before it. 10 is below the
        // threshold. 17 makes 20, which is just enough.
        assert_eq!(w.gaps.count(), 3);
        assert_eq!(w.total, 53 + 403 + 20);
        let lengths: Vec<u64> = w.longest().iter().map(|g| g.length).collect();
        assert_eq!(lengths, [403, 53, 20]);
        assert_eq!(w.longest()[1].at, 297 - 99);
        assert_eq!(w.writing, 3 * 3); // one more reading for each
    }

    #[test]
    fn a_quiet_core() {
        let w = run(99, 3000, 20, &[]);
        assert_eq!((w.gaps.count(), w.total, w.writing), (0, 0, 0));
        assert_eq!(w.readings, (3000 - 99) / 3);
        assert!(w.longest().is_empty());
    }

    /// A stall that begins before the end counts whole. One from before the
    /// beginning counts from the beginning on, if it lasts that long.
    #[test]
    fn stalls_at_the_edges() {
        let w = run(100, 1000, 20, &[(50, 30), (999, 5000)]);
        assert_eq!(w.gaps.count(), 1);
        assert_eq!(w.longest()[0].length, 5003);

        let w = run(100, 1000, 20, &[(50, 200)]);
        let gap = w.longest()[0];
        assert_eq!(
            (w.gaps.count(), gap.at, gap.length),
            (1, 0, 51 + 200 + 3 - 100)
        );
    }

    /// A core that doesn't get there until it's all over didn't see nothing: it
    /// missed everything.
    #[test]
    fn a_core_that_never_came() {
        let w = run(100, 1000, 20, &[(3, 9000)]);
        assert_eq!((w.gaps.count(), w.readings), (1, 1));
        assert!(w.total >= 900);
    }

    /// The list of the longest against sorting all of them.
    #[test]
    fn keeps_the_longest() {
        let mut rng = XorShift64::new(5);
        for n in [1, LONGEST - 1, LONGEST, LONGEST + 1, 5000] {
            let mut w = Box::new(Watch::new());
            let mut all = Vec::new();
            for at in 0..n as u64 {
                let length = 100 + rng.next_u64() % 1000;
                all.push(length);
                w.note(Gap {
                    at,
                    length,
                    switched: false,
                });
            }
            all.sort_by(|a, b| b.cmp(a));
            all.truncate(LONGEST);
            let kept: Vec<u64> = w.longest().iter().map(|g| g.length).collect();
            assert_eq!(kept, all, "{n} gaps");
            w.reset();
            assert!(w.longest().is_empty() && w.gaps.count() == 0 && w.total == 0);
        }
    }

    /// `switched` is about this gap, not about any before it.
    #[test]
    fn tells_a_switch_from_an_interrupt() {
        let (time, tasks) = (Cell::new(0), Cell::new(0));
        let mut w = Box::new(Watch::new());
        let now = || {
            let t = time.get() + 1;
            time.set(match t {
                100 | 300 => t + 40, // interrupts
                200 | 400 => {
                    tasks.set(tasks.get() + 1); // other tasks
                    t + 70
                }
                _ => t,
            });
            time.get()
        };
        watch(0, 1000, 10, &mut w, now, || tasks.get());
        let mut gaps = w.longest().to_vec();
        gaps.sort_by_key(|g| g.at);
        let switched: Vec<bool> = gaps.iter().map(|g| g.switched).collect();
        assert_eq!(switched, [false, true, false, true]);
    }

    #[test]
    fn report_format() {
        let mut w = Box::new(Watch::new());
        w.note(Gap {
            at: 54_000_000,
            length: 540,
            switched: true,
        });
        (w.readings, w.writing) = (100_000_000, 27);
        let mut s = String::new();
        Report {
            seconds: 5,
            threshold: 27,
            cores: &[(2, &w), (3, &Watch::new())],
            freq: 54_000_000,
        }
        .write(&mut s)
        .unwrap();
        assert_eq!(
            s,
            "noise: 5 s, gaps of at least 500 ns (27 ticks)\n\
             core 2: 1 gaps, longest 10000 ns, 10000 ns in all; a reading every 50 ns, 500 ns not watching\n\
             core 3: 0 gaps, longest 0 ns, 0 ns in all; a reading every 5000000000 ns, 0 ns not watching\n\
             longest gaps: core,start_ns,length_ns,switched\n\
             2,1000000000,10000,1\n\
             end gaps\n\
             histogram core2: 1 samples, counter 54000000 Hz\n\
             lo_ticks,hi_ticks,count\n\
             540,540,1\n\
             end histogram\n\
             histogram core3: 0 samples, counter 54000000 Hz\n\
             lo_ticks,hi_ticks,count\n\
             end histogram\n"
        );
    }
}
