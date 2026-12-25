//! What does it cost to move a logical qubit to another decoder core?
//!
//! `rounds` gives every decoder core its own qubits, for good. Cores that help
//! each other out could look after more qubits, and one slow window would hold up
//! fewer others. But then a qubit's next window may be decoded on another core
//! than its last one, and what the last one left behind has to get there. If that
//! takes long, sharing isn't worth it. So this measures it.
//!
//! # What has to move
//!
//! Not much. The decoder's workspace belongs to the core, and the experiment's
//! graph is only ever read, so every core has its own copy in its cache. What
//! belongs to the *qubit* is a `Baton`:
//!
//! * the part of the syndrome that the last window looked at but didn't commit,
//!   with the artificial defects it left there (see window.rs);
//! * whether the corrections so far flip the logical;
//! * whose turn it is, so that no two cores decode the same window, and none
//!   starts on one before the one before it is done.
//!
//! At distance 5 that is 24 bytes, 8 and 8: all of it on one 64-byte cache line. (So are
//! the 16 bytes that `shared` adds, for its bookkeeping.)
//!
//! # How it's measured
//!
//! There are as many qubits as cores, so every core always has exactly one. Before
//! each window a coin is tossed. Heads, and all qubits change cores. Tails, and all
//! stay. The cores don't have to talk about it: they toss the same coin, a random
//! number generator with the same seed.
//!
//! ```text
//!   window        0      1      2      3      4      5
//!   coin                 stay   move   stay   move   move
//!   core 1        q0     q0     q1     q1     q0     q1
//!   core 2        q1     q1     q0     q0     q1     q0
//! ```
//!
//! Both kinds of window then have the same shots, the same temperature and the
//! same neighbours, and run through the same code. The only difference is where
//! the baton was. So the difference between their average times is the cost of a
//! move, whatever else goes on.
//!
//! # What it leaves out
//!
//! Deciding *which* qubit to help. Here the coin does that. A scheduler has to look
//! at the other qubits' batons to find one that waits, and that costs time too.

use core::fmt;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::dem::Dem;
use crate::hist::Histogram;
use crate::rng::XorShift64;
use crate::rounds::{masks, Batches, Clock, Feed, Punctuality};
use crate::sim::{Scratch, VERTEX_WORDS};
use crate::window::{decode_window, Windows};
use crate::words;

/// What goes with a logical qubit from core to core.
///
/// Like a `Feed`, it's all atomics, so there is nothing `unsafe` here. The
/// accesses to `flipped` and `carried` are `Relaxed`, ordinary loads and stores.
/// The order comes from `turn`: a core puts everything back and then stores `turn`
/// with Release, and the next one claims the window with Acquire before it reads.
#[repr(align(64))]
pub struct Baton {
    /// `2 * w` while window `w` waits for a core, `2 * w + 1` while one decodes it.
    /// Windows are counted from the start of the run.
    turn: AtomicU64,
    /// Whether the shot's corrections so far flip the logical (0 or 1).
    flipped: AtomicU64,
    /// When the qubit's last window was done, and when it would have been (see
    /// `rounds::OnTime`). Only `shared` keeps them.
    done: AtomicU64,
    would_be: AtomicU64,
    /// The syndrome words that the next window shares with the last one, from the
    /// first such word on.
    carried: [AtomicU64; VERTEX_WORDS],
}

impl Baton {
    pub const fn new() -> Self {
        Self {
            turn: AtomicU64::new(0),
            flipped: AtomicU64::new(0),
            done: AtomicU64::new(0),
            would_be: AtomicU64::new(0),
            carried: [const { AtomicU64::new(0) }; VERTEX_WORDS],
        }
    }

    /// Before a run: window 0 is next. No decoder core may be running.
    pub fn reset(&self) {
        self.set_times((0, 0));
        self.turn.store(0, Ordering::Release);
    }

    /// The window that waits for a core, or None while one decodes it. By the time you
    /// `claim` it, somebody else may have.
    pub(crate) fn waiting(&self) -> Option<u64> {
        let turn = self.turn.load(Ordering::Relaxed);
        turn.is_multiple_of(2).then_some(turn / 2)
    }

    /// Whether every window before `end` is done, or some core is on it.
    pub(crate) fn handed_out(&self, end: u64) -> bool {
        self.turn.load(Ordering::Relaxed) + 1 >= 2 * end
    }

    /// For the core that has claimed a window: when the last one was done, and when it
    /// would have been.
    pub(crate) fn times(&self) -> (u64, u64) {
        let load = |t: &AtomicU64| t.load(Ordering::Relaxed);
        (load(&self.done), load(&self.would_be))
    }

    pub(crate) fn set_times(&self, (done, would_be): (u64, u64)) {
        self.done.store(done, Ordering::Relaxed);
        self.would_be.store(would_be, Ordering::Relaxed);
    }

    /// Take window `w`, if the one before it is done and nobody else has it.
    pub(crate) fn claim(&self, w: u64) -> bool {
        // Look before trying: a failed exchange would still take the cache line away
        // from the core that is about to write to it.
        self.turn.load(Ordering::Relaxed) == 2 * w
            && self
                .turn
                .compare_exchange(2 * w, 2 * w + 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
    }

    /// Having claimed a window: add what the last one left on these detectors to
    /// `syndrome`. Returns whether the corrections so far flip the logical.
    pub(crate) fn pick_up(&self, detectors: Range<usize>, syndrome: &mut [u64]) -> bool {
        let first = detectors.start / 64;
        for (i, _) in masks(detectors) {
            syndrome[i] ^= self.carried[i - first].load(Ordering::Relaxed);
        }
        self.flipped.load(Ordering::Relaxed) == 1
    }

    /// Done with window `w`: move what it left on these detectors out of
    /// `syndrome`, and let another core have the next window.
    fn put_back(&self, w: u64, detectors: Range<usize>, syndrome: &mut [u64], flipped: bool) {
        self.leave(detectors, syndrome, flipped);
        self.pass(w);
    }

    /// The first half of that: move everything back.
    pub(crate) fn leave(&self, detectors: Range<usize>, syndrome: &mut [u64], flipped: bool) {
        let first = detectors.start / 64;
        for (i, mask) in masks(detectors) {
            self.carried[i - first].store(syndrome[i] & mask, Ordering::Relaxed);
            syndrome[i] &= !mask;
        }
        self.flipped.store(flipped as u64, Ordering::Relaxed);
    }

    /// The second half: window `w` is done, and another core can have the next one.
    pub(crate) fn pass(&self, w: u64) {
        self.turn.store(2 * (w + 1), Ordering::Release);
    }
}

impl Default for Baton {
    fn default() -> Self {
        Self::new()
    }
}

/// The coin: which core has which qubit. Every core has one, tossed once per
/// window, and all of them always agree.
struct Coin {
    rng: XorShift64,
    /// Core `c` has qubit `(c + shift) % cores`.
    shift: usize,
}

impl Coin {
    fn new(seed: u64) -> Self {
        // Not the generator that draws qubit 0's errors.
        let rng = XorShift64::new((seed ^ 0xD1B5_4A32_D192_ED03).max(1));
        Self { rng, shift: 0 }
    }

    /// For the next window: do the qubits move? With more than two cores, by how
    /// many places is random as well.
    fn toss(&mut self, cores: usize) -> bool {
        let r = self.rng.next_u64() >> 32; // the high bits are the better ones
        let moves = r & 1 == 1;
        if moves {
            self.shift = (self.shift + 1 + (r >> 1) as usize % (cores - 1)) % cores;
        }
        moves
    }
}

/// Times of one kind of window, in ticks, added up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub windows: u64,
    /// From finding the window complete to having all its detectors.
    pub pick_up: u64,
    pub decode: u64,
    /// Until another core can go on.
    pub put_back: u64,
    /// The squares of the three together.
    squares: u128,
}

impl Times {
    fn record(&mut self, [t0, t1, t2, t3]: [u64; 4]) {
        self.windows += 1;
        self.pick_up += t1 - t0;
        self.decode += t2 - t1;
        self.put_back += t3 - t2;
        self.squares += (t3 - t0) as u128 * (t3 - t0) as u128;
    }

    fn add(&mut self, other: Times) {
        self.windows += other.windows;
        self.pick_up += other.pick_up;
        self.decode += other.decode;
        self.put_back += other.put_back;
        self.squares += other.squares;
    }

    fn total(&self) -> u64 {
        self.pick_up + self.decode + self.put_back
    }

    /// The square of the average's standard error, in millionths of a tick^2.
    fn error_squared(&self) -> u128 {
        let (n, sum) = (self.windows.max(1) as u128, self.total() as u128);
        (self.squares * n - sum * sum) * 1_000_000 / (n * n) / n
    }
}

/// What a decoder core counted. Warm-up shots are left out. So is each shot's
/// first window in the times, because it has nothing to pick up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Logical failures.
    pub fails: u64,
    /// Windows whose qubit was on this core for the last one too, and the others.
    pub stayed: Times,
    pub moved: Times,
    /// Windows that were complete before the one before was done.
    pub waited: u64,
}

impl Tally {
    /// Add another decoder core's counts to this one.
    pub fn add(&mut self, other: Tally) {
        self.fails += other.fails;
        self.stayed.add(other.stayed);
        self.moved.add(other.moved);
        self.waited += other.waited;
    }
}

/// A decoder core's side of the run, in place of `rounds::decode_feeds`: core
/// `core` (counting from 0) of `feeds.len()` decodes a window of whichever qubit
/// the coin gives it, until the producer (`rounds::produce`, with as many cores as
/// feeds) says stop. Reset the batons first.
///
/// `stayed` and `moved` get each window's time, from finding it complete to
/// putting the baton back.
#[allow(clippy::too_many_arguments)]
pub fn decode_moving<F: FnMut() -> u64, I: FnMut()>(
    dem: &Dem,
    windows: &Windows,
    feeds: &[Feed],
    batons: &[Baton],
    core: usize,
    clock: &Clock,
    seed: u64,
    scratch: &mut Scratch,
    stayed: &mut Histogram,
    moved: &mut Histogram,
    mut now: F,
    mut idle: I,
) -> Tally {
    let cores = feeds.len();
    assert!(cores >= 2 && core < cores, "nowhere to move to");
    assert!(batons.len() == cores, "a baton for each qubit");
    let n_words = words(dem.n_detectors());
    let n_rounds = windows.n_rounds();
    let Scratch {
        ws,
        syndrome,
        defects: dl,
        ..
    } = scratch;
    // Dark between windows: what's left goes into the baton.
    let syndrome = &mut syndrome[..n_words];
    syndrome.fill(0);

    let mut coin = Coin::new(seed);
    let mut tally = Tally::default();
    let mut w = 0; // windows of each qubit so far
    let mut batches = 0;
    while let Some(batch) = clock.next_batch(batches, &mut idle) {
        batches += 1;
        for s in 0..batch.shots {
            // The detectors that the last window saw but didn't commit. A shot's
            // first window has no last one.
            let mut left = 0..0;
            for k in 0..windows.n_windows() {
                let moves = coin.toss(cores);
                let q = (core + coin.shift) % cores;
                let (feed, baton) = (&feeds[q], &batons[q]);
                let window = windows.window(k);

                let last = (s * n_rounds + windows.last_round(k)) as u64;
                while !clock.has(last) {
                    idle();
                }
                let mut waited = false;
                let t0 = loop {
                    let t = now();
                    if baton.claim(w) {
                        break t;
                    }
                    waited = true;
                    idle();
                };
                let taken = left.end;
                let mut flipped = baton.pick_up(left, syndrome) && k > 0;
                feed.take(s, n_words, taken..window.end(), syndrome);
                let t1 = now();
                flipped ^= decode_window(&window, dem, ws, syndrome, dl);
                let t2 = now();
                left = window.commit_end()..window.end();
                baton.put_back(w, left.clone(), syndrome, flipped);
                let t3 = now();
                debug_assert!(syndrome.iter().all(|&x| x == 0), "something stayed behind");
                w += 1;

                if s < batch.warm {
                    continue;
                }
                tally.waited += waited as u64;
                if k > 0 {
                    let (times, hist) = if moves {
                        (&mut tally.moved, &mut *moved)
                    } else {
                        (&mut tally.stayed, &mut *stayed)
                    };
                    times.record([t0, t1, t2, t3]);
                    hist.record(t3 - t0);
                }
                if k + 1 == windows.n_windows() {
                    tally.fails += (flipped != feed.truth(s)) as u64;
                }
            }
        }
        clock.batch_done();
    }
    tally
}

/// Everything there is to say about a run, printed the same way by krust and the
/// bench. It begins like `rounds::Report`.
pub struct Report<'a> {
    pub name: &'a str,
    pub dem: &'a Dem,
    pub windows: &'a Windows,
    pub n: u64,
    pub seed: u64,
    pub warmup: u64,
    pub period_ns: u64,
    pub period: u64,
    /// Decoder cores, and as many logical qubits.
    pub decoders: usize,
    pub producer: &'a str,
    pub decoder: &'a str,
    pub punctuality: Punctuality,
    pub tally: Tally,
    pub stayed: &'a Histogram,
    pub moved: &'a Histogram,
    /// Counter ticks per second.
    pub freq: u64,
}

impl Report<'_> {
    pub fn write(&self, w: &mut dyn fmt::Write) -> fmt::Result {
        let t = &self.tally;
        writeln!(
            w,
            "{}: {} detectors, {} edges, {} mechanisms n={} seed={} warmup={}",
            self.name,
            self.dem.n_detectors(),
            self.dem.n_edges(),
            self.dem.n_mechanisms(),
            self.n,
            self.seed,
            self.warmup
        )?;
        writeln!(w, "{}", self.windows)?;
        writeln!(w, "{}", Batches::new(self.dem.n_detectors(), self.warmup))?;
        writeln!(
            w,
            "wstream: one round every {} ns ({} ticks), {} -> {} decoder {}s, a logical qubit each",
            self.period_ns, self.period, self.producer, self.decoders, self.decoder
        )?;
        let shots = self.n * self.decoders as u64;
        writeln!(
            w,
            "logical failures: {} ({} ppm)",
            t.fails,
            t.fails * 1_000_000 / shots.max(1)
        )?;
        self.stayed.report(w, "stayed", self.freq)?;
        self.moved.report(w, "moved", self.freq)?;
        writeln!(
            w,
            "producer: {} rounds more than a period late (latest {} ns)",
            self.punctuality.late,
            self.punctuality.max_late as u128 * 1_000_000_000 / self.freq as u128
        )?;
        writeln!(
            w,
            "waited: {} windows were complete before the one before was done",
            t.waited
        )?;

        // Averages, in tenths of a nanosecond.
        let mean = |ticks: u64, n: u64| {
            (ticks as u128 * 10_000_000_000 / self.freq as u128 / n.max(1) as u128) as i64
        };
        writeln!(
            w,
            "on average, in ns:{:>8}{:>10}{:>10}{:>10}",
            "pick up", "decode", "put back", "total"
        )?;
        for (kind, x) in [("stayed", &t.stayed), ("moved", &t.moved)] {
            write!(w, "  {kind:<14}")?;
            for ticks in [x.pick_up, x.decode, x.put_back, x.total()] {
                let m = mean(ticks, x.windows);
                write!(w, "{:>8}.{}", m / 10, m % 10)?;
            }
            writeln!(w, "  ({} windows)", x.windows)?;
        }
        let cost =
            mean(t.moved.total(), t.moved.windows) - mean(t.stayed.total(), t.stayed.windows);
        // 1.96 standard errors: from thousandths of a tick to tenths of a ns.
        let error = (t.stayed.error_squared() + t.moved.error_squared()).isqrt();
        let error = (error * 196 * 100_000 / self.freq as u128) as i64;
        writeln!(
            w,
            "a move costs {}{}.{} ns on average, +- {}.{} (95%)",
            if cost < 0 { "-" } else { "" },
            cost.abs() / 10,
            cost.abs() % 10,
            error / 10,
            error % 10
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rounds::{feed_seed, produce};
    use crate::window::tests::{repetition, windowed_seed, windows};
    use std::string::String;
    use std::time::Instant;
    use std::vec::Vec;

    /// Run it for real, a thread for each core and qubit.
    #[allow(clippy::too_many_arguments)]
    fn run(
        dem: &Dem,
        ws: &Windows,
        cores: usize,
        n: u64,
        seed: u64,
        warmup: u64,
        period: u64,
    ) -> (Tally, Histogram, Histogram) {
        let feeds: Vec<Feed> = (0..cores).map(|_| Feed::new()).collect();
        let batons: Vec<Baton> = (0..cores).map(|_| Baton::new()).collect();
        let clock = Clock::new();
        clock.prepare();
        let t0 = Instant::now();
        let now = || t0.elapsed().as_nanos() as u64;
        std::thread::scope(|scope| {
            let decoders: Vec<_> = (0..cores)
                .map(|core| {
                    let (clock, feeds, batons) = (&clock, &feeds, &batons);
                    scope.spawn(move || {
                        let mut s = Scratch::boxed();
                        let (mut stayed, mut moved) = (Histogram::new(), Histogram::new());
                        let idle = std::thread::yield_now;
                        let tally = decode_moving(
                            dem,
                            ws,
                            feeds,
                            batons,
                            core,
                            clock,
                            seed,
                            &mut s,
                            &mut stayed,
                            &mut moved,
                            now,
                            idle,
                        );
                        (tally, stayed, moved)
                    })
                })
                .collect();
            let mut s = Scratch::boxed();
            produce(
                dem, ws, &feeds, cores, &clock, n, seed, warmup, period, &mut s, now,
            );
            let mut all = (Tally::default(), Histogram::new(), Histogram::new());
            for d in decoders {
                let (tally, stayed, moved) = d.join().unwrap();
                all.0.add(tally);
                all.1.merge(&stayed);
                all.2.merge(&moved);
            }
            all
        })
    }

    /// However often they change cores, and even if the decoders can't keep up,
    /// all qubits' windows are decoded as if they had never moved.
    #[test]
    fn moving_does_not_change_the_answers() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        for (cores, n, seed, period) in [(2, 20_000, 1, 20), (3, 5_000, 7, 400), (4, 2_000, 1, 1)] {
            let expected: u64 = (0..cores)
                .map(|q| windowed_seed(&dem, 5, 5, n, feed_seed(seed, q)))
                .sum();
            assert!(expected > 0);
            let (t, stayed, moved) = run(&dem, &ws, cores, n, seed, 100, period);
            assert_eq!(t.fails, expected, "{cores} cores");
            // each window once, but for the first of each shot
            let all = cores as u64 * n * (ws.n_windows() as u64 - 1);
            assert_eq!(t.stayed.windows + t.moved.windows, all);
            assert_eq!(stayed.count() as u64, t.stayed.windows);
            assert_eq!(moved.count() as u64, t.moved.windows);
            let share = t.moved.windows as f64 / all as f64;
            assert!((share - 0.5).abs() < 0.02, "{share}");
        }
    }

    /// All cores toss the same coin. It comes up heads half the time, and then
    /// every qubit goes to another core, any other core.
    #[test]
    fn the_coin() {
        for cores in 2..=4 {
            let (mut a, mut b) = (Coin::new(3), Coin::new(3));
            let (mut heads, mut by) = (0, [0; 4]);
            for _ in 0..30_000 {
                let before = a.shift;
                let moves = a.toss(cores);
                assert_eq!((moves, a.shift), (b.toss(cores), b.shift));
                assert_eq!(moves, a.shift != before);
                assert!(a.shift < cores);
                heads += moves as u32;
                by[(a.shift + cores - before) % cores] += 1;
            }
            assert!((14_500..15_500).contains(&heads), "{heads}");
            for n in &by[1..cores] {
                let even = 15_000 / (cores as i32 - 1);
                assert!((n - even).abs() < even / 10, "{by:?} with {cores} cores");
            }
        }
        let first = |seed| {
            let mut coin = Coin::new(seed);
            (0..64).map(|_| coin.toss(2)).collect::<Vec<_>>()
        };
        assert_ne!(first(1), first(2));
    }

    /// Only one core gets a window, only once the one before is done, and it
    /// finds what was left: those detectors and no others.
    #[test]
    fn a_baton() {
        let baton = Baton::new();
        baton.reset();
        assert!(!baton.claim(1), "window 0 comes first");
        assert!(baton.claim(0));
        assert!(!baton.claim(0) && !baton.claim(1), "taken, and not done");

        // Detectors 60..130 are left over: parts of words 0 and 2, all of 1.
        let mut syndrome = [1 << 59 | 1 << 60, 5, 0b111, 1];
        baton.put_back(0, 60..130, &mut syndrome, true);
        assert_eq!(syndrome, [1 << 59, 0, 0b100, 1], "moved out, not copied");
        assert!(baton.claim(1) && !baton.claim(1));
        let mut other = [0, 0, 0b100, 0]; // a detector of a later round
        assert!(baton.pick_up(60..130, &mut other));
        assert_eq!(other, [1 << 60, 5, 0b111, 0]);

        baton.put_back(1, 128..128, &mut other, false); // nothing left
        assert_eq!(other, [1 << 60, 5, 0b111, 0]);
        assert!(baton.claim(2));
        assert!(!baton.pick_up(128..128, &mut other));

        let used = |detectors: usize| 32 + detectors.div_ceil(64) * 8;
        assert!(used(5 * 24) <= 64, "one line at distance 5");
        assert_eq!(core::mem::align_of::<Baton>(), 64);
    }

    /// Averages, the difference between them, and how sure it is, by hand.
    #[test]
    fn what_a_move_costs() {
        let (mut stayed, mut moved) = (Times::default(), Times::default());
        let (mut a, mut b) = (Histogram::new(), Histogram::new());
        for i in 0..100 {
            let wobble = if i % 2 == 0 { 0 } else { 20 }; // sd 10
            stayed.record([1000, 1010, 1110 + wobble, 1120 + wobble]);
            a.record(120 + wobble);
            moved.record([1000, 1040, 1140 + wobble, 1155 + wobble]);
            b.record(155 + wobble);
        }
        assert_eq!((stayed.windows, stayed.total()), (100, 13_000));
        assert_eq!(stayed.error_squared(), 1_000_000); // (10 / sqrt(100))^2

        let dem = repetition(3, 9, 0.01);
        let ws = windows(&dem, 3, 3);
        let mut text = String::new();
        Report {
            name: "x.dem",
            dem: &dem,
            windows: &ws,
            n: 60,
            seed: 1,
            warmup: 0,
            period_ns: 1000,
            period: 500,
            decoders: 2,
            producer: "core 0",
            decoder: "core",
            punctuality: Punctuality::default(),
            tally: Tally {
                fails: 3,
                stayed,
                moved,
                waited: 4,
            },
            stayed: &a,
            moved: &b,
            freq: 500_000_000, // 2 ns a tick
        }
        .write(&mut text)
        .unwrap();
        for line in [
            "wstream: one round every 1000 ns (500 ticks), core 0 -> 2 decoder cores, \
             a logical qubit each",
            "logical failures: 3 (25000 ppm)",
            "on average, in ns: pick up    decode  put back     total",
            "  stayed              20.0     220.0      20.0     260.0  (100 windows)",
            "  moved               80.0     220.0      30.0     330.0  (100 windows)",
            // 35 ticks; 1.96 * sqrt(1 + 1) = 2.77 ticks
            "a move costs 70.0 ns on average, +- 5.5 (95%)",
        ] {
            assert!(text.lines().any(|l| l == line), "{line:?} not in\n{text}");
        }
    }
}
