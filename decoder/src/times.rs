//! What a decoder core of a `wstream` run writes down: how long the windows took, and
//! in a replay, when something held it up.
//!
//! # Whose fault is a slow window?
//!
//! Some windows are full of errors and take several times as long as others. Now and
//! then something else holds a decoder up: an interrupt, say, or a neighbour that
//! empties the cache. A histogram of latencies shows both, and can't tell them apart.
//!
//! A replay can. It streams the same shots over and over (see `rounds::Run`), so each
//! window comes back thousands of times, with the same errors and the same windows
//! before it. The shortest it ever took is what the decoding needs. Anything on top of
//! that, its *excess*, is the system's doing.
//!
//! ```text
//!   window    1st pass   2nd    3rd     best    excess of the 3rd
//!      0          5.1    5.0    5.2      5.0     0.2
//!      1         38.0   37.9   38.1     37.9     0.2    many errors: slow every time
//!      2          5.3    5.1  950.0      5.1   944.9    a stall
//! ```

use core::fmt;

use crate::hist::Histogram;

/// An excess longer than this is a stall, in ns. In 0.1 ms a superconducting chip
/// measures about a hundred rounds.
pub const STALL_NS: u64 = 100_000;

/// Most stalls that are written down one by one.
const MAX_STALLS: usize = 1024;

/// What one decoder core measured, or with `merge`, all of them. At over 100 KB it's too
/// large for krust's stacks: keep it in a `static`, and `reset` it.
pub struct Times {
    /// From a window's last round being due until its correction is committed.
    pub latency: Histogram,
    /// The same, had every round been sent when it was due (see `rounds::OnTime`).
    pub on_time: Histogram,
    /// The decoding alone.
    pub decode: Histogram,
    /// If KRUST_SCHED is set: `on_time` for the last window of every urgent shot.
    pub reaction: Histogram,
    /// In a replay: `on_time`, less the shortest it had been for that window before.
    pub excess: Histogram,
    /// In a replay: when `excess` was longer than STALL_NS.
    pub stalls: Stalls,
}

impl Times {
    pub const fn new() -> Self {
        Self {
            latency: Histogram::new(),
            on_time: Histogram::new(),
            decode: Histogram::new(),
            reaction: Histogram::new(),
            excess: Histogram::new(),
            stalls: Stalls::new(),
        }
    }

    pub fn reset(&mut self) {
        self.latency.reset();
        self.on_time.reset();
        self.decode.reset();
        self.reaction.reset();
        self.excess.reset();
        self.stalls.reset();
    }

    /// Add what another core measured.
    pub fn merge(&mut self, other: &Times) {
        self.latency.merge(&other.latency);
        self.on_time.merge(&other.on_time);
        self.decode.merge(&other.decode);
        self.reaction.merge(&other.reaction);
        self.excess.merge(&other.excess);
        self.stalls.merge(&other.stalls);
    }
}

impl Default for Times {
    fn default() -> Self {
        Self::new()
    }
}

/// Something held up a decoder, and one or more windows with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stall {
    /// When the first of these windows was due, and when the last was done, in ticks
    /// since the run's first round.
    pub begin: u64,
    pub end: u64,
    /// The largest excess of any of them, in ticks.
    pub worst: u32,
    pub windows: u32,
}

/// The stalls of a run, in order of time. Windows that were held up at the same time
/// belong to the same one, whichever cores they were on: after a long stall many are
/// late, since each waits for the one before.
pub struct Stalls {
    list: [Stall; MAX_STALLS],
    len: usize,
    /// Windows that belonged to none of these, when there was no room for more.
    left_out: u64,
}

impl Stalls {
    pub const fn new() -> Self {
        const NONE: Stall = Stall {
            begin: 0,
            end: 0,
            worst: 0,
            windows: 0,
        };
        Self {
            list: [NONE; MAX_STALLS],
            len: 0,
            left_out: 0,
        }
    }

    pub fn reset(&mut self) {
        self.len = 0;
        self.left_out = 0;
    }

    pub fn list(&self) -> &[Stall] {
        &self.list[..self.len]
    }

    pub fn left_out(&self) -> u64 {
        self.left_out
    }

    /// Add a window that was held up, as a stall of its own, or several as one. If it
    /// overlaps with some that are already here, they become one.
    pub fn add(&mut self, mut new: Stall) {
        // Search from the end: that's where the latest belongs.
        let mut to = self.len;
        while to > 0 && self.list[to - 1].begin > new.end {
            to -= 1;
        }
        // from..to: those that it overlaps with
        let mut from = to;
        while from > 0 && self.list[from - 1].end >= new.begin {
            from -= 1;
            let old = self.list[from];
            new = Stall {
                begin: new.begin.min(old.begin),
                end: new.end.max(old.end),
                worst: new.worst.max(old.worst),
                windows: new.windows + old.windows,
            };
        }
        if from == to {
            if self.len == MAX_STALLS {
                self.left_out += new.windows as u64;
                return;
            }
            self.list.copy_within(from..self.len, from + 1);
            self.len += 1;
        } else {
            self.list.copy_within(to..self.len, from + 1);
            self.len -= to - from - 1;
        }
        self.list[from] = new;
    }

    pub fn merge(&mut self, other: &Stalls) {
        for &stall in other.list() {
            self.add(stall);
        }
        self.left_out += other.left_out;
    }

    /// How many there were in a run of so many ms, and then a line for each.
    /// bench/plot.py reads this.
    pub fn report(&self, w: &mut dyn fmt::Write, ms: u64, freq: u64) -> fmt::Result {
        let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq as u128) as u64;
        writeln!(
            w,
            "stalls: {}{} of more than {} us in {}.{:03} s",
            if self.left_out > 0 { "over " } else { "" },
            self.len,
            STALL_NS / 1000,
            ms / 1000,
            ms % 1000
        )?;
        for s in self.list() {
            let (at, worst, over) = (ns(s.begin), ns(s.worst as u64), ns(s.end - s.begin));
            writeln!(
                w,
                "  at {}.{:06} s: up to {} us late, {} window{}, over after {} us",
                at / 1_000_000_000,
                at / 1000 % 1_000_000,
                worst / 1000,
                s.windows,
                if s.windows == 1 { "" } else { "s" },
                over / 1000
            )?;
        }
        if self.left_out > 0 {
            writeln!(w, "  and more, with {} windows", self.left_out)?;
        }
        Ok(())
    }
}

impl Default for Stalls {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::XorShift64;
    use std::string::String;
    use std::vec::Vec;

    fn stall(begin: u64, end: u64, worst: u32) -> Stall {
        Stall {
            begin,
            end,
            worst,
            windows: 1,
        }
    }

    fn all(stalls: &[Stall]) -> Stalls {
        let mut s = Stalls::new();
        stalls.iter().for_each(|&x| s.add(x));
        s
    }

    #[test]
    fn windows_held_up_together_are_one_stall() {
        // each waits for the one before, so they overlap
        let mut s = all(&[stall(10, 50, 40), stall(20, 60, 35), stall(30, 65, 30)]);
        let first = Stall {
            begin: 10,
            end: 65,
            worst: 40,
            windows: 3,
        };
        assert_eq!(s.list(), [first]);
        s.add(stall(66, 70, 4)); // the next moment, but nothing to do with it
        s.add(stall(0, 9, 9));
        assert_eq!(s.list(), [stall(0, 9, 9), first, stall(66, 70, 4)]);
        // one that spans two of them, and touches the third
        s.add(stall(9, 65, 56));
        let two = Stall {
            begin: 0,
            end: 65,
            worst: 56,
            windows: 5,
        };
        assert_eq!(s.list(), [two, stall(66, 70, 4)]);
        s.reset();
        assert!(s.list().is_empty());
    }

    /// Whatever the order, and however they are shared out between cores, the result is
    /// the one that a timeline with a mark at every busy moment gives.
    #[test]
    fn stalls_match_a_timeline() {
        let mut rng = XorShift64::new(1);
        for round in 0..300 {
            let n = 1 + rng.next_u64() % 40;
            let windows: Vec<Stall> = (0..n)
                .map(|_| {
                    let begin = rng.next_u64() % 1000;
                    let length = rng.next_u64() % (5 + round);
                    stall(begin, begin + length, length as u32)
                })
                .collect();
            // Moment t is mark 2t, and what lies between t and t + 1 is mark 2t + 1.
            let mut marks = std::vec![false; 4000];
            for s in &windows {
                marks[2 * s.begin as usize..=2 * s.end as usize].fill(true);
            }
            let mut expected = Vec::new();
            let mut t = 0;
            while t < marks.len() {
                let from = t;
                while t < marks.len() && marks[t] {
                    t += 1;
                }
                if t > from {
                    let (begin, end) = (from as u64 / 2, (t as u64 - 1) / 2);
                    let inside = |s: &&Stall| s.begin >= begin && s.end <= end;
                    expected.push(Stall {
                        begin,
                        end,
                        worst: windows
                            .iter()
                            .filter(inside)
                            .map(|s| s.worst)
                            .max()
                            .unwrap(),
                        windows: windows.iter().filter(inside).count() as u32,
                    });
                }
                t += 1;
            }
            assert_eq!(all(&windows).list(), expected);
            let mut cores = [Stalls::new(), Stalls::new(), Stalls::new()];
            for &s in &windows {
                cores[rng.next_u64() as usize % 3].add(s);
            }
            let mut sum = Stalls::new();
            cores.iter().for_each(|c| sum.merge(c));
            assert_eq!(sum.list(), expected);
        }
    }

    #[test]
    fn a_full_list_says_so() {
        let mut s = Stalls::new();
        for i in 0..MAX_STALLS as u64 + 5 {
            s.add(stall(10 * i, 10 * i + 5, 5));
        }
        assert_eq!((s.list().len(), s.left_out()), (MAX_STALLS, 5));
        s.add(stall(12, 16, 9)); // room for those that belong to one that's here
        assert_eq!((s.list()[1].windows, s.left_out()), (2, 5));
        let mut sum = Stalls::new();
        sum.merge(&s);
        sum.merge(&s); // every stall is there already
        assert_eq!((sum.list().len(), sum.left_out()), (MAX_STALLS, 10));
        let mut text = String::new();
        s.report(&mut text, 1000, 1_000_000_000).unwrap();
        assert!(text.starts_with("stalls: over 1024 of more than 100 us in 1.000 s\n"));
        assert!(text.ends_with("\n  and more, with 5 windows\n"));
    }

    #[test]
    fn stalls_in_print() {
        let mut text = String::new();
        let s = all(&[
            // 54 ticks are a microsecond
            stall(54 * 1_234_567, 54 * 1_234_867, 54 * 299),
            stall(54_000_000 * 3600, 54_000_000 * 3600 + 54 * 7889, 54 * 7889),
            stall(
                54_000_000 * 3600 + 54,
                54_000_000 * 3600 + 54 * 7950,
                54 * 40,
            ),
        ]);
        s.report(&mut text, 3_600_042, 54_000_000).unwrap();
        assert_eq!(
            text,
            "stalls: 2 of more than 100 us in 3600.042 s\n\
             \x20 at 1.234567 s: up to 299 us late, 1 window, over after 300 us\n\
             \x20 at 3600.000000 s: up to 7889 us late, 2 windows, over after 7950 us\n"
        );
        let mut text = String::new();
        all(&[]).report(&mut text, 60_000, 54_000_000).unwrap();
        assert_eq!(text, "stalls: 0 of more than 100 us in 60.000 s\n");
    }

    #[test]
    fn times_add_up() {
        let (mut a, mut b) = (Times::new(), Times::new());
        for (i, h) in [
            &mut a.latency,
            &mut a.on_time,
            &mut a.decode,
            &mut a.reaction,
            &mut a.excess,
        ]
        .into_iter()
        .enumerate()
        {
            (0..=i as u64).for_each(|t| h.record(t));
        }
        a.stalls.add(stall(1, 2, 3));
        b.merge(&a);
        b.merge(&a);
        let counts = |t: &Times| {
            let hists = [&t.latency, &t.on_time, &t.decode, &t.reaction, &t.excess];
            hists.map(|h| h.count())
        };
        assert_eq!(counts(&b), [2, 4, 6, 8, 10]);
        assert_eq!(b.stalls.list()[0].windows, 2);
        b.reset();
        assert_eq!(counts(&b), [0; 5]);
        assert!(b.stalls.list().is_empty());
    }
}
