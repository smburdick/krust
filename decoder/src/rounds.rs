//! Streaming windows: the rounds of an experiment arrive on a clock, and each
//! window is decoded as soon as its last round is in.
//!
//! `window::run` measures the work per window. This measures what a quantum
//! computer would see: the time from a window's last round being *due* to its
//! correction being committed. That counts the hand-off between cores, any
//! wait because the decoder was still busy, and anything the operating system
//! puts in between.
//!
//! # Who does what
//!
//! * One core plays the hardware (`produce`). At each round's due time it
//!   publishes that round's detectors, whether or not anybody is ready.
//! * Each decoder core (`decode_feeds`) has logical qubits of its own, one or a
//!   few, each with its own errors, and decodes their windows in order. Windows
//!   of one qubit depend on each other (see window.rs), so a second core can't
//!   help with them, but it can look after other qubits. All qubits run the
//!   same experiment on the same clock.
//!
//! ```text
//!              rounds of qubit 0    +------+
//!            +--------------------> | Feed | --> decoder core 1: window by window
//!   producer |                      +------+
//!            |  rounds of qubit 1   +------+
//!            +--------------------> | Feed | --> decoder core 2: window by window
//!                                   +------+
//!                 `Clock`: how many rounds are out, and when each was due
//! ```
//!
//! # Several qubits on a core
//!
//! A decoder core that is done with a window long before the next one comes can
//! look after more than one qubit. It then has to choose which window to decode
//! next, and the rule is: the one that has been due the longest (*earliest
//! deadline first*; if any order meets every deadline, this one does). Since all
//! qubits share a clock, their windows fall due together, and the rule comes
//! down to two loops: over the windows in time order, and inside that, over the
//! core's qubits. The second qubit's window always waits for the first's.
//!
//! A window, once started, is finished. Nothing here interrupts a slow one for
//! the sake of the others, so one qubit's bad luck delays its neighbours.
//!
//! # Batches
//!
//! Drawing the errors of a shot takes far longer than the shot lasts: a
//! distance-5, 50-round experiment is 50 us of rounds at 1 us each, but has
//! 25,000 error mechanisms to draw. So the producer draws a *batch* of shots
//! first, as many as fit in a `Feed`, and only then starts the clock. Within a
//! batch the rounds never pause, from one shot to the next, for as long as
//! memory lasts (about 88,000 rounds for that experiment). Between batches,
//! while the producer draws the next one, nothing is timed.
//!
//! # Warming up
//!
//! Drawing a batch goes through megabytes of tables, which push the decoder's
//! own data out of the caches. So the first shots of *every* batch are slow, not
//! only those of the first batch: at distance 9 the very first windows take
//! several times as long as usual, and it wears off over tens of shots. A real
//! decoder never stops, and never goes cold. Worse, when the rounds leave little
//! time to spare, the windows that pile up behind the slow ones wait too, long
//! after the caches are warm.
//!
//! So each batch begins with warm-up shots (`Batches::warm` of them), decoded
//! like all others, on the same clock and without a pause before the ones that
//! count, but not recorded. By the time recording starts, the caches are warm and
//! the queue is what it would be on any other day.
//!
//! # Falling behind
//!
//! The producer never waits for a decoder. If a decoder is slower than the
//! rounds, they pile up, and each window starts later than the one before: its
//! latency grows without limit until the batch ends. `Tally::waited` counts the
//! windows that were complete before their decoder was free: not yet done with
//! the windows that fell due before. (Waiting for another qubit's window that
//! fell due at the same moment doesn't count.) A few are normal (a slow window
//! delays the next); if it's most of them, the decoder can't keep up, and the
//! latencies say more about the length of a batch than about it.
//!
//! # Out of step
//!
//! With one clock for all, every qubit's window falls due at the same moment, and all
//! but the first few wait for a core each time. That's the worst case, and hardware
//! doesn't have to be like that. With KRUST_STAGGER, or `Run::stagger`, each qubit's
//! experiment begins a few rounds after the one before, so that their windows fall due
//! one after the other, evenly spread over the time between a qubit's windows:
//!
//! ```text
//!   in step     q0 |-----|-----|-----|        staggered   q0 |-----|-----|-----|
//!               q1 |-----|-----|-----|                    q1   |-----|-----|-----|
//!               q2 |-----|-----|-----|                    q2     |-----|-----|-----|
//! ```
//!
//! # Replay
//!
//! The rarest delays take hours to find, and most of the time of a run goes into
//! drawing errors. A replay (`Run::replay`) draws one batch and streams it again and
//! again, so the decoders are hardly ever idle, and since every window returns, it can
//! tell a slow window from a slow system (see times.rs). What it can't do is find the
//! logical error rate: a thousand times the same shots are still the same shots.
//!
//! # When the hardware is late
//!
//! Here the hardware is a program on a core, and an operating system can stop
//! it like any other. The rounds then go out late and in a burst, which no real
//! hardware would do, and every window they touch looks slow through no fault
//! of its decoder. So each window is recorded twice: its latency as it was, and
//! as it would have been had every round been sent when it was due (`OnTime`).
//! Where the two agree, the hardware's side didn't matter.
//!
//! # Checking
//!
//! Qubit 0 gets the shots `window::run` would draw for the same seed, so with
//! one qubit the two must report the same number of failures. With more, the
//! count must be the same on every platform, and however the qubits are shared
//! out between the cores.

use core::fmt;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::counters::Counts;
use crate::dem::Dem;
use crate::options::{self, urgent, NOISY, SCHED};
use crate::rng::XorShift64;
use crate::sim::{warmup_seed, Scratch, VERTEX_WORDS};
use crate::times::{Stall, Times};
use crate::window::{decode_window, Windows};
use crate::words;

/// Most logical qubits in one run, over all decoder cores.
pub const MAX_FEEDS: usize = 12;

/// Most logical qubits that one decoder core can look after.
pub const MAX_PER_CORE: usize = 4;

/// Room for a batch's syndromes, in 64-bit words per qubit (256 KB).
const FEED_WORDS: usize = 32768;

/// Rounds whose lateness is remembered: far more than can go by between a round
/// being sent and a decoder that was waiting for it looking it up.
const LATE_ROUNDS: usize = 1024;

/// Most windows of one qubit in a replay's batch.
const REPLAY_WINDOWS: usize = 32768;

/// The rounds of one logical qubit, on their way from the producer to its
/// decoder core. About 0.7 MB, all zero bytes to begin with.
pub struct Feed {
    /// What the decoder reads: each shot's syndrome, `words(n_detectors)` words,
    /// one shot after another. The producer adds a round's detectors when the
    /// round is due, so a word fills up over a few rounds. The bits of later
    /// rounds are 0 until then.
    arrived: [AtomicU64; FEED_WORDS],
    /// The same syndromes, complete, for the producer alone: drawn before the
    /// batch starts, copied to `arrived` round by round.
    drawn: [AtomicU64; FEED_WORDS],
    /// Whether each shot's errors flipped the logical, a bit per shot. A real
    /// decoder never learns this. Here it's how failures are counted.
    truth: [AtomicU64; FEED_WORDS / 64],
    /// In a replay, the shortest that each window of the batch has taken so far, in
    /// ticks. Only the core that has just decoded the window looks at it.
    best: [AtomicU32; REPLAY_WINDOWS],
}

// Why there is no `unsafe` here, unlike in `stream` and `pool`: every shared
// word is an atomic. The accesses are `Relaxed`, which compiles to ordinary
// loads and stores. The order between cores comes from `Clock::ready`: the
// producer adds a round's bits, then stores `ready` with Release, and the
// decoder loads it with Acquire before it reads them.
impl Feed {
    pub const fn new() -> Self {
        Self {
            arrived: [const { AtomicU64::new(0) }; FEED_WORDS],
            drawn: [const { AtomicU64::new(0) }; FEED_WORDS],
            truth: [const { AtomicU64::new(0) }; FEED_WORDS / 64],
            best: [const { AtomicU32::new(0) }; REPLAY_WINDOWS],
        }
    }

    /// Initialize an empty `Feed` in place at `p`, without building it on the
    /// stack.
    ///
    /// # Safety
    /// `p` must be valid for writes of `size_of::<Feed>()` bytes, suitably
    /// aligned, and not used by anything else for the returned lifetime.
    pub unsafe fn init_at<'a>(p: *mut Feed) -> &'a mut Feed {
        core::ptr::write_bytes(p, 0, 1);
        &mut *p
    }

    /// Producer, before a batch: put shot `s` in place, not yet visible.
    fn draw(&self, s: usize, syndrome: &[u64], flipped: bool) {
        let at = s * syndrome.len();
        for (i, &bits) in syndrome.iter().enumerate() {
            self.drawn[at + i].store(bits, Ordering::Relaxed);
            self.arrived[at + i].store(0, Ordering::Relaxed);
        }
        let truth = &self.truth[s / 64];
        let bit = 1 << (s % 64);
        let old = truth.load(Ordering::Relaxed);
        let new = if flipped { old | bit } else { old & !bit };
        truth.store(new, Ordering::Relaxed);
    }

    /// Producer, before a batch that is the last one again: hide the first `shots` shots.
    fn rewind(&self, shots: usize, n_words: usize) {
        for word in &self.arrived[..shots * n_words] {
            word.store(0, Ordering::Relaxed);
        }
    }

    /// Producer, when a round is due: let the decoder see these detectors of
    /// shot `s`. (`n_words`: the size of a shot's syndrome.)
    fn publish(&self, s: usize, n_words: usize, detectors: Range<usize>) {
        for (i, mask) in masks(detectors) {
            let at = s * n_words + i;
            let bits = self.drawn[at].load(Ordering::Relaxed) & mask;
            // Not a read-modify-write that could lose an update: only the
            // producer writes `arrived`.
            let old = self.arrived[at].load(Ordering::Relaxed);
            self.arrived[at].store(old | bits, Ordering::Relaxed);
        }
    }

    /// Decoder: add these detectors of shot `s` to `syndrome`. Adds (XOR), not
    /// copies, because the window before may have left artificial defects there.
    pub(crate) fn take(
        &self,
        s: usize,
        n_words: usize,
        detectors: Range<usize>,
        syndrome: &mut [u64],
    ) {
        for (i, mask) in masks(detectors) {
            syndrome[i] ^= self.arrived[s * n_words + i].load(Ordering::Relaxed) & mask;
        }
    }

    pub(crate) fn truth(&self, s: usize) -> bool {
        (self.truth[s / 64].load(Ordering::Relaxed) >> (s % 64)) & 1 == 1
    }

    /// Decoder, in a replay: window number `at` of the batch took `ticks`. How much
    /// longer is that than the shortest so far? None the first time.
    fn excess(&self, at: usize, ticks: u64, first_time: bool) -> Option<u32> {
        let ticks = ticks.min(u32::MAX as u64) as u32;
        let best = self.best[at].load(Ordering::Relaxed);
        if first_time || ticks < best {
            self.best[at].store(ticks, Ordering::Relaxed);
        }
        (!first_time).then(|| ticks.saturating_sub(best))
    }
}

impl Default for Feed {
    fn default() -> Self {
        Self::new()
    }
}

/// The 64-bit words that the bits `range` lie in: (word number, which of its
/// bits). For 60..70: (0, bits 60 to 63), then (1, bits 0 to 5).
pub(crate) fn masks(range: Range<usize>) -> impl Iterator<Item = (usize, u64)> {
    let words = if range.is_empty() {
        0..0
    } else {
        range.start / 64..(range.end - 1) / 64 + 1
    };
    words.map(move |i| {
        let from = range.start.max(i * 64) - i * 64;
        let to = range.end.min(i * 64 + 64) - i * 64; // 1..=64
        (i, (u64::MAX >> (64 - to)) & (u64::MAX << from))
    })
}

/// Alone on its cache line, so that a write to it doesn't slow down the readers
/// of its neighbours.
#[repr(align(64))]
struct Alone(AtomicU64);

/// What the producer and all decoder cores of a run share: the state of the
/// current batch.
pub struct Clock {
    /// Rounds of the batch published so far. All qubits get theirs together.
    ready: Alone,
    /// How long after it was due each round was sent, in ticks: round `i` of the
    /// batch at `i % LATE_ROUNDS`. Written before `ready` says the round is out.
    late: [AtomicU32; LATE_ROUNDS],
    /// Batches started since `prepare`. The fields below describe the latest,
    /// and are written before this is.
    batch: Alone,
    /// Counter value at which the batch's round 0 is due.
    start: AtomicU64,
    /// Ticks between rounds.
    period: AtomicU64,
    /// Shots in the batch, and how many of them, at its start, are for warming up:
    /// decoded but not recorded.
    shots: AtomicU64,
    warm: AtomicU64,
    /// No more batches: decoder cores return.
    stop: AtomicBool,
    /// Batches finished, added up over the decoder cores.
    finished: Alone,
}

impl Clock {
    pub const fn new() -> Self {
        Self {
            ready: Alone(AtomicU64::new(0)),
            late: [const { AtomicU32::new(0) }; LATE_ROUNDS],
            batch: Alone(AtomicU64::new(0)),
            start: AtomicU64::new(0),
            period: AtomicU64::new(0),
            shots: AtomicU64::new(0),
            warm: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            finished: Alone(AtomicU64::new(0)),
        }
    }

    /// Get ready for a run. Call before starting its decoder cores, with none
    /// still running from the last one.
    pub fn prepare(&self) {
        self.ready.0.store(0, Ordering::Relaxed);
        self.batch.0.store(0, Ordering::Relaxed);
        self.finished.0.store(0, Ordering::Relaxed);
        self.stop.store(false, Ordering::Release);
    }

    /// A decoder core that is through with `batches` batches: wait for the next.
    /// None if there are no more.
    pub(crate) fn next_batch(&self, batches: u64, idle: &mut impl FnMut()) -> Option<Batch> {
        while self.batch.0.load(Ordering::Acquire) == batches {
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            idle();
        }
        Some(Batch {
            start: self.start.load(Ordering::Relaxed),
            period: self.period.load(Ordering::Relaxed),
            shots: self.shots.load(Ordering::Relaxed) as usize,
            warm: self.warm.load(Ordering::Relaxed) as usize,
        })
    }

    /// How many of the batch's rounds are out.
    pub(crate) fn ready(&self) -> u64 {
        self.ready.0.load(Ordering::Acquire)
    }

    /// Whether round `r` of the batch, counting from 0, is out.
    pub(crate) fn has(&self, r: u64) -> bool {
        self.ready() > r
    }

    /// How long after it was due round `r`, which is out, was sent. 0 if so many have
    /// gone by since that it's forgotten.
    pub(crate) fn lateness(&self, r: u64) -> u64 {
        if self.ready() > r + LATE_ROUNDS as u64 {
            return 0;
        }
        self.late[r as usize % LATE_ROUNDS].load(Ordering::Relaxed) as u64
    }

    /// A decoder core is through with the batch.
    pub(crate) fn batch_done(&self) {
        self.finished.0.fetch_add(1, Ordering::Release);
    }
}

/// What a decoder core needs to know about a batch.
pub(crate) struct Batch {
    /// Counter value at which round 0 is due, and ticks between rounds.
    pub start: u64,
    pub period: u64,
    pub shots: usize,
    /// The first so many are for warming up.
    pub warm: usize,
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

/// One run: what its producer and all of its decoder cores have to agree on.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub dem: &'a Dem,
    pub windows: &'a Windows,
    /// The rounds of each logical qubit.
    pub feeds: &'a [Feed],
    pub clock: &'a Clock,
    /// Decoder cores.
    pub cores: usize,
    /// Whether the qubits are out of step (see the top of the file).
    pub stagger: bool,
    /// Draw one batch, and stream it over and over. The number is how much longer than
    /// at its best a window may take, in ticks, before it counts as a stall.
    pub replay: Option<u64>,
}

impl<'a> Run<'a> {
    /// All qubits in step, and new shots all the time.
    pub fn new(
        dem: &'a Dem,
        windows: &'a Windows,
        feeds: &'a [Feed],
        clock: &'a Clock,
        cores: usize,
    ) -> Self {
        Self {
            dem,
            windows,
            feeds,
            clock,
            cores,
            stagger: false,
            replay: None,
        }
    }

    /// How many rounds after qubit 0 qubit `q` begins. Less than a window commits.
    pub(crate) fn offset(&self, q: usize) -> u64 {
        match self.stagger {
            true => (q * self.windows.commit() / self.feeds.len()) as u64,
            false => 0,
        }
    }

    /// How its shots are cut into batches, with up to `warmup` more in front of each.
    pub fn batches(&self, warmup: u64) -> Batches {
        let mut room = FEED_WORDS / words(self.dem.n_detectors());
        if self.replay.is_some() {
            room = room.min(REPLAY_WINDOWS / self.windows.n_windows());
        }
        Batches::new(room, warmup)
    }

    /// In a replay, compare a window with what it took before: window `k` of shot `s`
    /// of the batch, of qubit `q`. It was due at `due`, counted from the run's first
    /// round, and was done `latency` later, or on time (see `OnTime`) `on_time`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compare(
        &self,
        times: &mut Times,
        (q, s, k): (usize, usize, usize),
        first_time: bool,
        due: u64,
        latency: u64,
        on_time: u64,
    ) {
        let Some(stall) = self.replay else { return };
        let at = s * self.windows.n_windows() + k;
        let Some(excess) = self.feeds[q].excess(at, on_time, first_time) else {
            return;
        };
        times.excess.record(excess as u64);
        if excess as u64 > stall {
            times.stalls.add(Stall {
                begin: due,
                end: due + latency,
                worst: excess,
                windows: 1,
            });
        }
    }
}

/// The seed of qubit `q`'s errors. Qubit 0 gets the run's own seed; the others
/// are far from it, so that runs with seeds 1, 2, 3 don't share any shots.
pub(crate) fn feed_seed(seed: u64, q: usize) -> u64 {
    (seed ^ (q as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)).max(1)
}

/// How well the producer kept to its schedule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Punctuality {
    /// Rounds published more than a period after they were due.
    pub late: u64,
    /// The latest, in ticks.
    pub max_late: u64,
}

/// How a run's shots are cut into batches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batches {
    /// Shots of each qubit that fit in a batch, warm-up included.
    pub room: usize,
    /// Warm-up shots at the start of every batch.
    pub warm: usize,
}

impl Batches {
    /// With room for so many shots, `warmup` of them to warm up, or a quarter if that is
    /// less.
    fn new(room: usize, warmup: u64) -> Self {
        let warm = warmup.min(room as u64 / 4) as usize;
        Self { room, warm }
    }
}

impl fmt::Display for Batches {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "batches: up to {} shots, of which the first {} aren't recorded",
            self.room, self.warm
        )
    }
}

/// The hardware's side: `n` shots for each feed, in batches that each begin with
/// up to `warmup` more (see `Batches`), a round due every `period` ticks of `now`.
/// Returns once every window is decoded, having told the decoder cores to stop. Call
/// `clock.prepare()` first, before starting them.
pub fn produce<F: FnMut() -> u64>(
    run: Run,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
    scratch: &mut Scratch,
    mut now: F,
) -> Punctuality {
    let Run {
        dem,
        windows,
        feeds,
        clock,
        cores,
        ..
    } = run;
    assert!(period > 0, "rounds need a period");
    assert!((1..=MAX_FEEDS).contains(&feeds.len()));
    assert!((1..=feeds.len()).contains(&cores));
    let Scratch {
        edges,
        logical,
        inc_start,
        inc,
        errors,
        syndrome,
        ..
    } = scratch;
    let g = dem.graph(edges, logical, inc_start, inc);
    let errors = &mut errors[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(dem.n_detectors())];
    let n_words = syndrome.len();
    let n_rounds = windows.n_rounds();

    let mut warm_rngs: [_; MAX_FEEDS] =
        core::array::from_fn(|q| XorShift64::new(warmup_seed(feed_seed(seed, q))));
    let mut rngs: [_; MAX_FEEDS] = core::array::from_fn(|q| XorShift64::new(feed_seed(seed, q)));

    let Batches { room, warm } = run.batches(warmup);
    let offsets: [u64; MAX_FEEDS] = core::array::from_fn(|q| run.offset(q));
    let last_offset = run.offset(feeds.len() - 1);
    let mut result = Punctuality::default();
    let mut batches = 0;
    let mut left = n;
    while left > 0 {
        // 1. Draw as many shots as fit, or in a replay, take the ones that are there.
        //    The clock isn't running yet.
        let shots = warm + left.min((room - warm) as u64) as usize;
        left -= (shots - warm) as u64;
        let again = run.replay.is_some() && batches > 0;
        for (q, feed) in feeds.iter().enumerate() {
            if again {
                feed.rewind(shots, n_words);
                continue;
            }
            for s in 0..shots {
                let rng = if s < warm {
                    &mut warm_rngs[q]
                } else {
                    &mut rngs[q]
                };
                let times = if q == 0 { NOISY } else { 1 };
                dem.sample_noisy(times, rng, errors);
                g.syndrome(errors, syndrome);
                feed.draw(s, syndrome, g.logical_parity(errors));
            }
        }

        // 2. Announce the batch. Its first round is due a little later, so
        //    that the decoder cores are waiting for it by then.
        clock.ready.0.store(0, Ordering::Relaxed);
        clock.shots.store(shots as u64, Ordering::Relaxed);
        clock.warm.store(warm as u64, Ordering::Relaxed);
        clock.period.store(period, Ordering::Relaxed);
        let start = now() + 100 * period;
        clock.start.store(start, Ordering::Relaxed);
        batches += 1;
        clock.batch.0.store(batches, Ordering::Release);

        // 3. Every round on time, ready or not. `next`: the shot and the round that
        //    each qubit is at.
        let mut next = [(0, 0); MAX_FEEDS];
        for i in 0..(shots * n_rounds) as u64 + last_offset {
            let due = start + i * period;
            let mut t = now();
            while t < due {
                core::hint::spin_loop();
                t = now();
            }
            for ((feed, next), &offset) in feeds.iter().zip(&mut next).zip(&offsets) {
                let (s, r) = *next;
                if i < offset || s == shots {
                    continue;
                }
                feed.publish(s, n_words, windows.round(r));
                *next = match r + 1 < n_rounds {
                    true => (s, r + 1),
                    false => (s + 1, 0),
                };
            }
            // An operating system can also stop this program right here, with
            // the round half out. Then it goes out now, not at `t`. Missing
            // that would blame the decoders for the delay.
            let sent = now();
            if sent - t > period {
                t = sent;
            }
            clock.late[i as usize % LATE_ROUNDS]
                .store((t - due).min(u32::MAX as u64) as u32, Ordering::Relaxed);
            clock.ready.0.store(i + 1, Ordering::Release);
            if i >= (warm * n_rounds) as u64 {
                result.max_late = result.max_late.max(t - due);
                result.late += (t - due > period) as u64;
            }
        }

        // 4. The feeds can be reused once every decoder is through.
        while clock.finished.0.load(Ordering::Acquire) < batches * cores as u64 {
            core::hint::spin_loop();
        }
    }
    clock.stop.store(true, Ordering::Release);
    result
}

/// Works out what each window's latency would have been had every round been
/// sent exactly when it was due.
///
/// It replays the decoder's queue on a second timeline. A window's *own time*
/// runs from when the decoder could start on it (its last round was sent, and
/// the window before was done) to when it was done. That includes the hand-off
/// between cores and any interruption of the decoder. The second timeline has
/// the same own times, but each window's last round comes when it's due:
///
/// ```text
///   due   sent                 done          own = done - sent
///    |-----|--------------------|
///    |--------------------|                  would be done = due + own
/// ```
///
/// Taking the delay off each window's latency would not be enough: when the
/// hardware catches up, it sends many rounds at once, and the windows after the
/// first also wait for each other.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OnTime {
    /// When the window before was done, and when it would have been.
    done: u64,
    would_be: u64,
}

impl OnTime {
    /// The next window's latency on the second timeline. Its last round was due
    /// at `due` and sent `late` ticks after that, and it was done at `done`.
    /// Never more than its real latency, `done - due`.
    pub(crate) fn latency(&mut self, due: u64, late: u64, done: u64) -> u64 {
        let own = done - self.done.max(due + late).min(done);
        self.would_be = self.would_be.max(due) + own;
        self.done = done;
        self.would_be - due
    }

    /// When the window before was done, on both timelines.
    pub(crate) fn times(&self) -> (u64, u64) {
        (self.done, self.would_be)
    }

    /// The next window also has to wait for another one, which was done at `times`.
    pub(crate) fn not_before(&mut self, (done, would_be): (u64, u64)) {
        self.done = self.done.max(done);
        self.would_be = self.would_be.max(would_be);
    }
}

/// What a decoder core counted. Warm-up shots are left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Logical failures.
    pub fails: u64,
    pub windows: u64,
    /// Windows that were complete before the decoder was free (see "Falling
    /// behind" at the top of the file).
    pub waited: u64,
    /// Processor events, if they were counted (see counters.rs).
    pub counts: Counts,
}

impl Tally {
    /// Add another decoder core's counts to this one.
    pub fn add(&mut self, other: Tally) {
        self.fails += other.fails;
        self.windows += other.windows;
        self.waited += other.waited;
        self.counts.add(other.counts);
    }
}

/// What a decoder core keeps for each of its qubits.
pub(crate) struct Shot {
    /// This core's own copy of the syndrome, where windows leave their
    /// artificial defects. The feed's copy is only ever read here.
    syndrome: [u64; VERTEX_WORDS],
    /// Detectors taken from the feed so far: 0..taken.
    taken: usize,
    /// Whether the corrections so far flip the logical.
    parity: bool,
    /// The next window: window `k` of shot `s` of the batch, which has to wait for the
    /// batch's round `awaits`. That is u64::MAX when there are no more.
    s: usize,
    k: usize,
    awaits: u64,
}

impl Shot {
    pub(crate) const EMPTY: Shot = Shot {
        syndrome: [0; VERTEX_WORDS],
        taken: 0,
        parity: false,
        s: 0,
        k: 0,
        awaits: 0,
    };

    /// Begin with shot `s`.
    fn begin(&mut self, s: usize, n_words: usize) {
        self.syndrome[..n_words].fill(0);
        (self.taken, self.parity) = (0, false);
        (self.s, self.k) = (s, 0);
    }
}

/// A decoder core's side: decode the windows of its qubits as their rounds come
/// in, until the producer says stop. Core `core` of `run.cores` (counting from 0)
/// looks after the qubits, or `feeds`, core, core + cores, core + 2 * cores and
/// so on. What it records of each window is in `Times`; `reaction` only if KRUST_SCHED
/// is set, to compare with the other ways of scheduling (see shared.rs).
///
/// It polls, calling `idle` (a spin hint, say) while there's nothing to do.
/// `count` reads this core's event counters, before and after the recorded part of
/// each batch; where nothing is counted, it returns `Counts::ZERO`.
pub fn decode_feeds<F: FnMut() -> u64, I: FnMut(), C: FnMut() -> Counts>(
    run: Run,
    core: usize,
    scratch: &mut Scratch,
    times: &mut Times,
    mut now: F,
    mut idle: I,
    mut count: C,
) -> Tally {
    let Run {
        dem,
        windows,
        feeds,
        clock,
        cores,
        ..
    } = run;
    let Scratch {
        ws,
        shots: my_shots,
        defects: dl,
        ..
    } = scratch;
    let my_feeds = || feeds.iter().skip(core).step_by(cores);
    let n_mine = my_feeds().count();
    assert!((1..=MAX_PER_CORE).contains(&n_mine), "qubits for this core");
    let my_shots = &mut my_shots[..n_mine];
    let offsets: [u64; MAX_PER_CORE] = core::array::from_fn(|i| run.offset(core + i * cores));
    let n_words = words(dem.n_detectors());
    let n_rounds = windows.n_rounds();
    let per_shot = windows.n_windows();
    // Qubit `offset` rounds behind: the round that its window (s, k) has to wait for.
    let last_round = |offset, s, k| offset + (s * n_rounds + windows.last_round(k)) as u64;

    let mut tally = Tally::default();
    let mut batches = 0;
    let mut shots_before = 0; // in earlier batches
    let mut run_start = 0;
    while let Some(batch) = clock.next_batch(batches, &mut idle) {
        batches += 1;
        if batches == 1 {
            run_start = batch.start;
        }
        let mut before = None;
        let mut punctual = OnTime::default();
        for (shot, &offset) in my_shots.iter_mut().zip(&offsets) {
            shot.begin(0, n_words);
            shot.awaits = last_round(offset, 0, 0);
        }

        loop {
            // The core's next window is the one that falls due first. If there are
            // several, they are done one after the other.
            let last = my_shots.iter().fold(u64::MAX, |r, s| r.min(s.awaits));
            if last == u64::MAX {
                break;
            }
            let due = batch.start + last * batch.period;
            if before.is_none()
                && my_shots
                    .iter()
                    .any(|s| s.awaits == last && s.s >= batch.warm)
            {
                before = Some(count());
            }
            let mut waited = true;
            while !clock.has(last) {
                waited = false;
                idle();
            }

            // When each window began and ended is only noted down here: working it
            // into the histograms would keep the next one waiting.
            let mut ends = [(0, 0); MAX_PER_CORE];
            for ((shot, feed), ends) in my_shots.iter_mut().zip(my_feeds()).zip(&mut ends) {
                if shot.awaits != last {
                    continue;
                }
                let t0 = now();
                let w = windows.window(shot.k);
                let syndrome = &mut shot.syndrome[..n_words];
                feed.take(shot.s, n_words, shot.taken..w.end(), syndrome);
                shot.taken = w.end();
                shot.parity ^= decode_window(&w, dem, ws, syndrome, dl);
                *ends = (t0, now());
            }

            // How late the round was. Only looked up if the decoder had to
            // wait for it. If not, it was there before the last window was
            // done, and when exactly doesn't matter; nor does it for the
            // second qubit's window, which had to wait for the first's.
            let mut late = if waited { 0 } else { clock.lateness(last) };
            for (i, (shot, feed)) in my_shots.iter_mut().zip(my_feeds()).enumerate() {
                if shot.awaits != last {
                    continue;
                }
                let ((t0, t1), q) = (ends[i], core + i * cores);
                let would_be = punctual.latency(due, late, t1);
                late = 0;
                let (s, k) = (shot.s, shot.k);
                let shot_done = k + 1 == per_shot;
                if s >= batch.warm {
                    times.latency.record(t1 - due);
                    times.on_time.record(would_be);
                    times.decode.record(t1 - t0);
                    let since = due - run_start;
                    run.compare(times, (q, s, k), batches == 1, since, t1 - due, would_be);
                    tally.windows += 1;
                    tally.waited += waited as u64;
                    if shot_done {
                        tally.fails += (shot.parity != feed.truth(s)) as u64;
                        if SCHED.is_some() && urgent(q, shots_before + s as u64) {
                            times.reaction.record(would_be);
                        }
                    }
                }
                if shot_done {
                    shot.begin(s + 1, n_words);
                } else {
                    shot.k += 1;
                }
                shot.awaits = match shot.s < batch.shots {
                    true => last_round(offsets[i], shot.s, shot.k),
                    false => u64::MAX,
                };
            }
        }
        if run.replay.is_none() {
            shots_before += batch.shots as u64;
        }
        if let Some(before) = before {
            tally.counts.add_since(before, count());
        }
        clock.batch_done();
    }
    tally
}

/// Everything there is to say about a run, printed the same way by krust and
/// the bench.
pub struct Report<'a> {
    /// What the DEM is called: its file name.
    pub name: &'a str,
    pub run: Run<'a>,
    pub n: u64,
    pub seed: u64,
    pub warmup: u64,
    pub period_ns: u64,
    pub period: u64,
    /// What this platform calls the two sides, such as "core 0" and "core".
    pub producer: &'a str,
    pub decoder: &'a str,
    pub punctuality: Punctuality,
    pub tally: Tally,
    pub times: &'a Times,
    /// Counter ticks per second.
    pub freq: u64,
}

impl Report<'_> {
    pub fn write(&self, w: &mut dyn fmt::Write) -> fmt::Result {
        let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / self.freq as u128) as u64;
        let (t, p, times) = (&self.tally, &self.punctuality, self.times);
        let (dem, windows, decoders) = (self.run.dem, self.run.windows, self.run.cores);
        let qubits = self.run.feeds.len();
        let shots = self.n * qubits as u64;
        writeln!(
            w,
            "{}: {} detectors, {} edges, {} mechanisms n={} seed={} warmup={}",
            self.name,
            dem.n_detectors(),
            dem.n_edges(),
            dem.n_mechanisms(),
            self.n,
            self.seed,
            self.warmup
        )?;
        let batches = self.run.batches(self.warmup);
        writeln!(w, "{}", windows)?;
        writeln!(w, "{}", batches)?;
        write!(
            w,
            "wstream: one round every {} ns ({} ticks), {} -> {} decoder {}{}, ",
            self.period_ns,
            self.period,
            self.producer,
            decoders,
            self.decoder,
            if decoders > 1 { "s" } else { "" }
        )?;
        match (qubits / decoders, qubits % decoders) {
            (1, 0) => writeln!(w, "a logical qubit each")?,
            (each, 0) => writeln!(w, "{each} logical qubits each")?,
            _ => writeln!(w, "{} logical qubits in all", qubits)?,
        }
        if self.run.replay.is_some() {
            writeln!(
                w,
                "replay: the same {} shots of each qubit, over and over",
                self.n.min((batches.room - batches.warm) as u64)
            )?;
        }
        write!(w, "{}", options::Chosen)?;
        if self.run.stagger {
            write!(w, "stagger: the qubits begin at round 0")?;
            for q in 1..qubits {
                write!(w, ", {}", self.run.offset(q))?;
            }
            writeln!(w)?;
        }
        writeln!(
            w,
            "logical failures: {} ({} ppm)",
            t.fails,
            t.fails * 1_000_000 / shots.max(1)
        )?;
        times.latency.report(w, "latency", self.freq)?;
        times.on_time.report(w, "ontime", self.freq)?;
        times.decode.report(w, "decode", self.freq)?;
        if SCHED.is_some() {
            times.reaction.report(w, "reaction", self.freq)?;
        }
        if self.run.replay.is_some() {
            times.excess.report(w, "excess", self.freq)?;
            let ns = (self.n * windows.n_rounds() as u64) as u128 * self.period_ns as u128;
            times.stalls.report(w, (ns / 1_000_000) as u64, self.freq)?;
        }
        writeln!(
            w,
            "producer: {} rounds more than a period late (latest {} ns)",
            p.late,
            ns(p.max_late)
        )?;
        writeln!(
            w,
            "waited: {} of {} windows were complete before their decoder was free",
            t.waited, t.windows
        )?;
        writeln!(
            w,
            "latency: from a window's last round being due until its correction is committed;"
        )?;
        writeln!(
            w,
            "ontime: the same, had every round been sent when it was due;"
        )?;
        writeln!(w, "decode: the decoding alone")?;
        if SCHED.is_some() {
            writeln!(
                w,
                "reaction: ontime, for the last window of one shot in {}, picked at random",
                options::URGENT_ONE_IN
            )?;
        }
        if self.run.replay.is_some() {
            writeln!(
                w,
                "excess: ontime, less the shortest it had been for the same window before"
            )?;
        }
        t.counts.report(w, t.windows)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hist::Histogram;
    use crate::window::tests::{boxed, repetition, windowed, windowed_seed, windows};
    use crate::{flip, get};
    use std::time::Instant;

    #[test]
    fn masks_cover_the_range() {
        let list = |r| masks(r).collect::<Vec<_>>();
        assert_eq!(list(60..70), [(0, 0xF << 60), (1, 0x3F)]);
        assert_eq!(list(0..64), [(0, u64::MAX)]);
        assert_eq!(list(64..65), [(1, 1)]);
        assert_eq!(list(5..5), []);
        // every range up to three words: exactly its own bits, each once
        for a in 0..192 {
            for b in a..=192 {
                let mut bits = [0u64; 3];
                for (i, m) in masks(a..b) {
                    assert_eq!(bits[i], 0);
                    bits[i] = m;
                }
                assert!((0..192).all(|v| get(&bits, v) == (a..b).contains(&v)));
            }
        }
    }

    /// The decoder sees a round's detectors when it is published, not before,
    /// and adds them to what is already there.
    #[test]
    fn a_feed_shows_only_what_has_arrived() {
        let feed = boxed(|p| unsafe {
            Feed::init_at(p);
        });
        let mut syndrome = [0u64; 2];
        for v in [3, 62, 65, 100] {
            flip(&mut syndrome, v);
        }
        feed.draw(1, &syndrome, true); // shot 1: words 2 and 3
        assert!(feed.truth(1) && !feed.truth(0));
        let mut seen = [0u64; 2];
        feed.take(1, 2, 0..128, &mut seen);
        assert_eq!(seen, [0, 0], "nothing has been published");

        feed.publish(1, 2, 0..63);
        feed.publish(1, 2, 63..70);
        flip(&mut seen, 65); // an artificial defect, on a detector that is lit
        flip(&mut seen, 66); // and on one that isn't
        feed.take(1, 2, 0..70, &mut seen);
        let lit: Vec<_> = (0..128).filter(|&v| get(&seen, v)).collect();
        assert_eq!(lit, [3, 62, 66]); // 65 cancels; 100 hasn't arrived

        feed.draw(1, &[0, 0], false); // reused: nothing left over
        assert!(!feed.truth(1));
        let mut seen = [0u64; 2];
        feed.publish(1, 2, 0..128);
        feed.take(1, 2, 0..128, &mut seen);
        assert_eq!(seen, [0, 0]);
    }

    /// For another time round, the rounds are hidden again, and the errors stay.
    #[test]
    fn a_feed_can_be_rewound() {
        let feed = boxed(|p| unsafe {
            Feed::init_at(p);
        });
        for s in 0..3 {
            feed.draw(s, &[1, 1 << 63], s == 1);
            feed.publish(s, 2, 0..128);
        }
        feed.rewind(2, 2);
        let seen = |s| {
            let mut seen = [0; 2];
            feed.take(s, 2, 0..128, &mut seen);
            seen
        };
        assert_eq!([seen(0), seen(1)], [[0, 0]; 2]);
        assert_eq!(seen(2), [1, 1 << 63], "only the shots it was asked to hide");
        feed.publish(1, 2, 0..128);
        assert_eq!(seen(1), [1, 1 << 63]);
        assert!(feed.truth(1) && !feed.truth(0));
    }

    /// What counts is the best so far, whenever that was.
    #[test]
    fn the_excess_is_over_the_best_so_far() {
        let feed = boxed(|p| unsafe {
            Feed::init_at(p);
        });
        let excess = |ticks, first| feed.excess(REPLAY_WINDOWS - 1, ticks, first);
        assert_eq!(excess(50, true), None);
        assert_eq!(excess(70, false), Some(20));
        assert_eq!(excess(40, false), Some(0));
        assert_eq!(excess(70, false), Some(30));
        assert_eq!(excess(u64::MAX, false), Some(u32::MAX - 40), "or more");
        // a new run forgets the last one's
        assert_eq!(excess(90, true), None);
        assert_eq!(excess(95, false), Some(5));
    }

    /// Run it for real, a thread per core, with `k` qubits on as many cores.
    fn stream(
        dem: &Dem,
        ws: &Windows,
        k: usize,
        n: u64,
        seed: u64,
        warmup: u64,
        period: u64,
    ) -> (Vec<Tally>, Histogram, Histogram) {
        let (tallies, lat, on_time, dec) = stream_on(dem, ws, (k, k), n, seed, warmup, period);
        // Each window counted on both timelines, and never slower on the one
        // where the rounds are never late.
        assert_eq!(on_time.count(), lat.count());
        assert!(on_time.max() <= lat.max());
        assert!(on_time.percentile(50_000) <= lat.percentile(50_000));
        (tallies, lat, dec)
    }

    /// The same with `qubits` qubits on `cores` cores, and with the
    /// latency on both timelines.
    #[allow(clippy::type_complexity)]
    fn stream_on(
        dem: &Dem,
        ws: &Windows,
        (cores, qubits): (usize, usize),
        n: u64,
        seed: u64,
        warmup: u64,
        period: u64,
    ) -> (Vec<Tally>, Histogram, Histogram, Histogram) {
        let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        let run = Run::new(dem, ws, &feeds, &clock, cores);
        let (tallies, t) = stream_run(run, n, seed, warmup, period);
        (tallies, t.latency, t.on_time, t.decode)
    }

    /// Any run, and all that was measured.
    fn stream_run(run: Run, n: u64, seed: u64, warmup: u64, period: u64) -> (Vec<Tally>, Times) {
        run.clock.prepare();
        let t0 = Instant::now();
        let now = || t0.elapsed().as_nanos() as u64;
        std::thread::scope(|scope| {
            let decoders: Vec<_> = (0..run.cores)
                .map(|core| {
                    scope.spawn(move || {
                        let mut times = Times::new();
                        let mut readings = 0; // a counter that counts its readings
                        let tally = decode_feeds(
                            run,
                            core,
                            &mut Scratch::boxed(),
                            &mut times,
                            now,
                            std::thread::yield_now,
                            || {
                                readings += 1;
                                Counts([readings; 7])
                            },
                        );
                        (tally, times)
                    })
                })
                .collect();
            produce(run, n, seed, warmup, period, &mut Scratch::boxed(), now);
            let mut sum = Times::new();
            let mut tallies = Vec::new();
            for d in decoders {
                let (tally, times) = d.join().unwrap();
                tallies.push(tally);
                sum.merge(&times);
            }
            (tallies, sum)
        })
    }

    /// One qubit, streamed, fails exactly as often as the same shots decoded
    /// window by window with no clock, over several batches.
    #[test]
    fn same_failures_as_without_a_clock() {
        let dem = repetition(5, 29, 0.03); // 120 detectors: 2 words a shot
        let ws = windows(&dem, 5, 5);
        let n = 20_000;
        assert!(n as usize > FEED_WORDS / 2, "must take more than one batch");
        let (t, lat, dec) = stream(&dem, &ws, 1, n, 1, 100, 20);
        assert_eq!(t[0].fails, windowed(&dem, 5, 5, n, 0));
        assert_eq!(t[0].windows, n * ws.n_windows() as u64);
        // Counted once per batch, from its beginning to its end, and not in the
        // warm-up.
        let batches = n.div_ceil(FEED_WORDS as u64 / 2);
        assert_eq!(t[0].counts, Counts([batches; 7]));
        assert_eq!(lat.count() as u64, t[0].windows);
        assert_eq!(dec.count() as u64, t[0].windows);
        assert!(lat.max() >= dec.min());
    }

    /// Several qubits: qubit 0 still gets the same shots, the others get
    /// different ones, and all of it is repeatable.
    #[test]
    fn a_qubit_per_core() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let n = 5_000;
        let (a, lat, _) = stream(&dem, &ws, 3, n, 1, 100, 50);
        assert_eq!(a[0].fails, windowed(&dem, 5, 5, n, 0));
        assert!(a[1].fails > 0 && a[2].fails > 0);
        assert!(a[0].fails != a[1].fails || a[1].fails != a[2].fails);
        assert_eq!(lat.count() as u64, 3 * n * ws.n_windows() as u64);
        let (b, ..) = stream(&dem, &ws, 3, n, 1, 0, 20);
        let fails = |t: &[Tally]| t.iter().map(|t| t.fails).collect::<Vec<_>>();
        assert_eq!(fails(&a), fails(&b), "whatever the period and the warm-up");
        // seed 2's shots are not seed 1's
        let (c, ..) = stream(&dem, &ws, 3, n, 2, 0, 20);
        assert_ne!(fails(&a), fails(&c));
    }

    /// However the qubits are shared out between the cores, each gets its own
    /// shots, decoded right, and every window is counted once.
    #[test]
    fn several_qubits_on_a_core() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let n = 5_000;
        // What each of 6 qubits does with a core to itself.
        let alone: Vec<u64> = (0..6)
            .map(|q| windowed_seed(&dem, 5, 5, n, feed_seed(1, q)))
            .collect();
        assert!(alone.iter().any(|&f| f != alone[0]), "{alone:?}");
        for (cores, qubits) in [
            (1, 2),
            (1, 4),
            (2, 4),
            (3, 6),
            (2, 6),
            (3, 3),
            (2, 3),
            (3, 5),
        ] {
            let (t, lat, on_time, dec) = stream_on(&dem, &ws, (cores, qubits), n, 1, 50, 400);
            for (core, t) in t.iter().enumerate() {
                let mine: Vec<usize> = (core..qubits).step_by(cores).collect();
                let expected: u64 = mine.iter().map(|&q| alone[q]).sum();
                assert_eq!(t.fails, expected, "core {core} of {cores}, {mine:?}");
                assert_eq!(t.windows, (mine.len() * ws.n_windows()) as u64 * n);
            }
            let all = qubits as u64 * n * ws.n_windows() as u64;
            for h in [&lat, &on_time, &dec] {
                assert_eq!(h.count() as u64, all);
            }
        }
    }

    /// How the report says who has how many qubits; plot.py reads this line.
    #[test]
    fn the_report_counts_the_qubits() {
        let dem = repetition(3, 5, 0.01);
        let ws = windows(&dem, 3, 3);
        let clock = Clock::new();
        let line = |decoders, qubits| {
            let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
            let mut text = String::new();
            Report {
                name: "x.dem",
                run: Run::new(&dem, &ws, &feeds, &clock, decoders),
                n: 100,
                seed: 1,
                warmup: 0,
                period_ns: 1000,
                period: 54,
                producer: "core 0",
                decoder: "core",
                punctuality: Punctuality::default(),
                tally: Tally {
                    fails: qubits as u64,
                    ..Tally::default()
                },
                times: &Times::new(),
                freq: 54_000_000,
            }
            .write(&mut text)
            .unwrap();
            // one failure in 100 shots of each qubit, however many there are
            assert!(
                text.contains(&format!("failures: {qubits} (10000 ppm)")),
                "{text}"
            );
            let line = text.lines().find(|l| l.starts_with("wstream: ")).unwrap();
            line.split("-> ").nth(1).unwrap().to_string()
        };
        assert_eq!(line(1, 1), "1 decoder core, a logical qubit each");
        assert_eq!(line(3, 3), "3 decoder cores, a logical qubit each");
        assert_eq!(line(3, 6), "3 decoder cores, 2 logical qubits each");
        assert_eq!(line(3, 7), "3 decoder cores, 7 logical qubits in all");
        assert_eq!(line(2, 3), "2 decoder cores, 3 logical qubits in all");
    }

    /// The producer's side with a clock made for the purpose: how late it says each
    /// round was, and that it catches up without skipping any.
    #[test]
    fn lateness_is_written_down() {
        let dem = repetition(3, 5, 0.01); // 6 rounds
        let ws = windows(&dem, 3, 3);
        let feeds = [Feed::new()];
        let clock = Clock::new();
        clock.prepare();
        clock.finished.0.store(1, Ordering::Relaxed); // nobody to wait for
        let mut t = 0;
        let now = || {
            t += 1;
            // The batch starts at time 1, so round r is due at 1001 + 10 r. The
            // clock jumps while the producer waits for round 2 (due at 1021), by
            // 35: rounds 2, 3, 4 and 5 are then all due.
            if t == 1015 {
                t = 1056;
            }
            t
        };
        let mut s = Scratch::boxed();
        let run = Run::new(&dem, &ws, &feeds, &clock, 1);
        let p = produce(run, 1, 1, 0, 10, &mut s, now);
        let late: Vec<u32> = clock.late[..6]
            .iter()
            .map(|l| l.load(Ordering::Relaxed))
            .collect();
        // Round 2 goes out at 1056, 35 late; the next ones two ticks
        // apart, because each reads the clock twice.
        assert_eq!(late, [0, 0, 35, 27, 19, 11]);
        assert_eq!((p.late, p.max_late), (4, 35)); // all four by more than a period
        assert_eq!(clock.ready.0.load(Ordering::Relaxed), 6);
        assert!(clock.stop.load(Ordering::Relaxed));
    }

    /// The producer is stopped while it copies a round out: that counts as late too.
    #[test]
    fn stopped_halfway_through_a_round() {
        let dem = repetition(3, 5, 0.01); // 6 rounds
        let ws = windows(&dem, 3, 3);
        let feeds = [Feed::new()];
        let clock = Clock::new();
        clock.prepare();
        clock.finished.0.store(1, Ordering::Relaxed);
        let mut t = 0;
        let now = || {
            t += 1;
            // Round 2 is due at 1021, and that's when the producer sees it. The next
            // time it looks at the clock, the round is out, and it's 1056.
            if t == 1022 {
                t = 1056;
            }
            t
        };
        let mut s = Scratch::boxed();
        let run = Run::new(&dem, &ws, &feeds, &clock, 1);
        let p = produce(run, 1, 1, 0, 10, &mut s, now);
        let late: Vec<u32> = clock.late[..6]
            .iter()
            .map(|l| l.load(Ordering::Relaxed))
            .collect();
        assert_eq!(late, [0, 0, 35, 26, 18, 10]);
        assert_eq!((p.late, p.max_late), (3, 35));
    }

    /// Two qubits on a core, with a clock that ticks once each time it is read:
    /// the second qubit's window waits for the first's, and for nothing else.
    /// `waited` doesn't count that.
    #[test]
    fn the_second_qubit_waits_for_the_first() {
        use std::cell::Cell;
        let dem = repetition(3, 5, 0.01);
        let ws = windows(&dem, 3, 3); // a single window: rounds 0 to 5
        assert_eq!(ws.n_windows(), 1);
        let feeds: Vec<Feed> = (0..2).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        clock.prepare();
        // One batch of one shot, its six rounds due at 1000, 1010, .., 1050.
        clock.shots.store(1, Ordering::Relaxed);
        clock.period.store(10, Ordering::Relaxed);
        clock.start.store(1000, Ordering::Relaxed);
        clock.warm.store(0, Ordering::Relaxed);
        clock.late[5].store(7, Ordering::Relaxed);
        clock.batch.0.store(1, Ordering::Release);
        clock.stop.store(true, Ordering::Release);
        let time = Cell::new(0);
        let mut times = Times::new();
        let tally = decode_feeds(
            Run::new(&dem, &ws, &feeds, &clock, 1),
            0,
            &mut Scratch::boxed(),
            &mut times,
            || {
                time.set(time.get() + 1);
                time.get()
            },
            // Idle until the last round comes, 7 late, at 1057.
            || {
                time.set(1057);
                clock.ready.0.store(6, Ordering::Release);
            },
            || Counts::ZERO,
        );
        // The first window begins at 1058 and is done at 1059; the second at 1060
        // and 1061. Due at 1050, so 9 and 11 late, or 2 and 4 with the round on
        // time. Each took 1 to decode.
        let (lat, on_time, dec) = (times.latency, times.on_time, times.decode);
        assert_eq!((lat.min(), lat.max()), (Some(9), Some(11)));
        assert_eq!((on_time.min(), on_time.max()), (Some(2), Some(4)));
        assert_eq!((dec.min(), dec.max()), (Some(1), Some(1)));
        assert_eq!((tally.windows, tally.waited, tally.fails), (2, 0, 0));
    }

    /// Latency counts from the round being due, not from when the decoder got
    /// to it: with rounds coming faster than they can be decoded, windows pile
    /// up, and the last ones have waited for all of it.
    #[test]
    fn falling_behind_shows() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 1, 5); // 25 windows for 30 rounds
        let (t, lat, dec) = stream(&dem, &ws, 1, 2_000, 1, 0, 1); // a round a ns
        assert!(t[0].waited > t[0].windows / 2, "{:?}", t[0]);
        let sum_at_least = dec.min().unwrap() * t[0].windows / 2;
        assert!(lat.max().unwrap() > sum_at_least);
    }

    #[test]
    fn on_time_by_hand() {
        let mut o = OnTime::default();
        // Rounds are due at 100, 200, 300, 400; decoding takes 30.
        assert_eq!(o.latency(100, 0, 130), 30);
        // The next is sent 250 late, at 450, together with the one after it and
        // the one after that. All three are slow, and none of it is the
        // decoder's fault.
        assert_eq!(o.latency(200, 250, 480), 30);
        assert_eq!(o.latency(300, 0, 510), 30); // didn't wait for its round
        assert_eq!(o.latency(400, 0, 540), 30);
        // On time again, but the decoder is held up for 70: that stays in.
        assert_eq!(o.latency(600, 0, 700), 100);
        // So does the wait that this causes for the next window.
        assert_eq!(o.latency(650, 0, 730), 80);
    }

    /// Against a simulation: a queue whose rounds are sometimes sent late, and
    /// the same queue with every round on time. From what the decoder sees of
    /// the first, `OnTime` must get every latency of the second.
    #[test]
    fn on_time_matches_a_simulated_queue() {
        let mut rng = XorShift64::new(1);
        let mut held_up = 0;
        for period in [40, 100, 1000] {
            let mut o = OnTime::default();
            let (mut stalled_until, mut done, mut punctual_done) = (0, 0, 0);
            for k in 1..20_000u64 {
                let due = k * period;
                if rng.next_u64().is_multiple_of(50) {
                    stalled_until = due + rng.next_u64() % (20 * period);
                }
                let sent = due.max(stalled_until);
                let own = 10 + rng.next_u64() % 50;
                let waited = sent <= done;
                done = done.max(sent) + own;
                punctual_done = punctual_done.max(due) + own;
                let late = if waited { 0 } else { sent - due };
                assert_eq!(o.latency(due, late, done), punctual_done - due);
                assert!(punctual_done <= done);
                held_up += (punctual_done < done) as u64;
            }
        }
        assert!(held_up > 1000, "the stalls must have mattered");
    }

    #[test]
    fn the_qubits_offsets() {
        let dem = repetition(5, 29, 0.01);
        let clock = Clock::new();
        let offsets = |commit, qubits, stagger| {
            let ws = windows(&dem, commit, 5);
            let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
            let run = Run {
                stagger,
                ..Run::new(&dem, &ws, &feeds, &clock, 1)
            };
            (0..qubits).map(|q| run.offset(q)).collect::<Vec<_>>()
        };
        assert_eq!(offsets(6, 3, false), [0, 0, 0]);
        assert_eq!(offsets(6, 3, true), [0, 2, 4]);
        assert_eq!(offsets(7, 6, true), [0, 1, 2, 3, 4, 5]);
        assert_eq!(offsets(5, 1, true), [0]);
        assert_eq!(offsets(3, 6, true), [0, 0, 1, 1, 2, 2]);
        for (commit, qubits) in [(1, 12), (5, 12), (7, 12), (11, 7), (25, 5)] {
            let o = offsets(commit, qubits, true);
            assert!(o.is_sorted() && *o.last().unwrap() < commit as u64);
        }
    }

    /// Whenever the producer looks at the clock, each qubit has the rounds that it
    /// should, counted from its own first round, and no more.
    #[test]
    fn staggered_rounds_come_when_they_should() {
        let dem = repetition(3, 11, 0.2); // 12 rounds
        let ws = windows(&dem, 6, 3);
        let feeds: Vec<Feed> = (0..3).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        clock.prepare();
        clock.finished.0.store(2, Ordering::Relaxed); // nobody to wait for
        let run = Run {
            stagger: true,
            ..Run::new(&dem, &ws, &feeds, &clock, 2)
        };
        let shots = 4;
        let mut t = 0;
        let mut seen = 0;
        let now = || {
            t += 1;
            let ready = clock.ready() as usize;
            let rounds = shots * 12;
            for (q, feed) in feeds.iter().enumerate() {
                let out = ready.saturating_sub(2 * q).min(rounds); // offsets 0, 2, 4
                let word = |of: &[AtomicU64], s: usize| of[s].load(Ordering::Relaxed);
                for s in 0..shots {
                    let detectors = match out / 12 {
                        n if n > s => 0..dem.n_detectors(),
                        n if n < s || out % 12 == 0 => 0..0,
                        _ => 0..ws.round(out % 12 - 1).end,
                    };
                    let mask = masks(detectors).next().map_or(0, |(_, m)| m);
                    let arrived = word(&feed.arrived, s);
                    // The clock is also read right after a round is copied, before it
                    // is announced.
                    let next = ws.round(out % 12);
                    let coming = masks(next).next().map_or(0, |(_, m)| m);
                    let mine = if out / 12 == s && out < rounds {
                        coming
                    } else {
                        0
                    };
                    assert_eq!(arrived & !mine, word(&feed.drawn, s) & mask & !mine);
                }
            }
            seen = seen.max(ready);
            t
        };
        assert_eq!(words(dem.n_detectors()), 1);
        produce(run, shots as u64, 1, 0, 10, &mut Scratch::boxed(), now);
        assert_eq!(clock.ready(), 4 * 12 + 4, "the last qubit's rounds too");
        assert!(seen > 48);
        for feed in &feeds {
            for s in 0..shots {
                let of = |x: &[AtomicU64]| x[s].load(Ordering::Relaxed);
                assert_eq!(of(&feed.arrived), of(&feed.drawn));
                assert_ne!(of(&feed.drawn), 0, "nothing to see");
            }
        }
    }

    /// Out of step, every qubit still gets its own shots, decoded right, whether the
    /// decoders keep up or not, and with a last window that comes sooner than the rest.
    #[test]
    fn staggering_does_not_change_the_answers() {
        let dem = repetition(5, 29, 0.03);
        let n = 3_000;
        for (commit, buffer) in [(5, 5), (7, 4), (4, 0)] {
            let ws = windows(&dem, commit, buffer);
            let alone: Vec<u64> = (0..7)
                .map(|q| windowed_seed(&dem, commit, buffer, n, feed_seed(1, q)))
                .collect();
            for (cores, qubits, period) in [(1, 1, 20), (1, 4, 1), (3, 6, 400), (2, 5, 50)] {
                let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
                let clock = Clock::new();
                let run = Run {
                    stagger: true,
                    ..Run::new(&dem, &ws, &feeds, &clock, cores)
                };
                let (t, times) = stream_run(run, n, 1, 50, period);
                for (core, t) in t.iter().enumerate() {
                    let mine = (core..qubits).step_by(cores);
                    assert_eq!(t.windows, (mine.len() * ws.n_windows()) as u64 * n);
                    assert_eq!(t.fails, mine.map(|q| alone[q]).sum(), "core {core}");
                    assert_eq!(t.counts, Counts([1; 7]), "one batch");
                }
                let all = qubits as u64 * n * ws.n_windows() as u64;
                assert_eq!(times.latency.count() as u64, all);
                assert!(times.on_time.max() <= times.latency.max());
            }
        }
    }

    /// A run in which nothing is left to chance: one decoder core, no other thread, and
    /// a clock that goes one tick further each time it is read. While the decoder has
    /// nothing to do, `idle` plays the producer: the next round, always on time, or the
    /// next batch. No errors, so all decoding takes one tick. Between ticks `held.0` and
    /// `held.0 + held.1`, something else has the core.
    pub(crate) fn simulated(
        run: Run,
        batches: &[usize],
        warm: usize,
        period: u64,
        held: (u64, u64),
        decode: impl FnOnce(Run, &mut Times, &dyn Fn() -> u64, &dyn Fn()) -> Tally,
    ) -> (Tally, Times) {
        use std::cell::Cell;
        let clock = run.clock;
        clock.prepare();
        let time = Cell::new(0);
        let now = || {
            let t = time.get();
            time.set(if (held.0..held.0 + held.1).contains(&t) {
                held.0 + held.1
            } else {
                t + 1
            });
            time.get()
        };
        let extra = run.offset(run.feeds.len() - 1);
        let begun = Cell::new(0);
        let idle = || {
            let n = clock.batch.0.load(Ordering::Relaxed) as usize;
            let rounds = |shots| (shots * run.windows.n_rounds()) as u64 + extra;
            if n > 0 && clock.ready() < rounds(batches[n - 1]) {
                let due = begun.get() + clock.ready() * period;
                time.set(time.get().max(due));
                clock.ready.0.store(clock.ready() + 1, Ordering::Release);
            } else if clock.finished.0.load(Ordering::Relaxed) == n as u64 {
                let Some(&shots) = batches.get(n) else {
                    clock.stop.store(true, Ordering::Release);
                    return;
                };
                clock.ready.0.store(0, Ordering::Relaxed);
                clock.shots.store(shots as u64, Ordering::Relaxed);
                clock.warm.store(warm as u64, Ordering::Relaxed);
                clock.period.store(period, Ordering::Relaxed);
                begun.set(time.get().next_multiple_of(1000) + 1000);
                clock.start.store(begun.get(), Ordering::Relaxed);
                clock.batch.0.store(n as u64 + 1, Ordering::Release);
            }
        };
        let mut times = Times::new();
        let tally = decode(run, &mut times, &now, &idle);
        (tally, times)
    }

    /// `simulated`, with the qubits pinned.
    fn simulated_pinned(
        run: Run,
        batches: &[usize],
        warm: usize,
        period: u64,
        held: (u64, u64),
    ) -> (Tally, Times) {
        simulated(run, batches, warm, period, held, |run, times, now, idle| {
            let s = &mut Scratch::boxed();
            decode_feeds(run, 0, s, times, now, idle, || Counts::ZERO)
        })
    }

    /// Three qubits on a core. In step, two of their three windows have to wait each
    /// time. Out of step, none does.
    #[test]
    fn staggered_qubits_do_not_wait_for_each_other() {
        let dem = repetition(3, 11, 0.01); // 12 rounds
        let ws = windows(&dem, 3, 3); // three windows
        let feeds: Vec<Feed> = (0..3).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        let mut run = Run::new(&dem, &ws, &feeds, &clock, 1);
        let (tally, t) = simulated_pinned(run, &[10], 1, 10, (0, 0));
        assert_eq!((tally.windows, tally.fails, tally.waited), (81, 0, 0));
        // begun 1 after they are due, done 2, 4 and 6 after
        let percentiles = |h: &Histogram| [33_000, 66_000, 99_000].map(|p| h.percentile(p));
        assert_eq!(percentiles(&t.latency), [Some(2), Some(4), Some(6)]);
        run.stagger = true;
        let (tally, t) = simulated_pinned(run, &[10], 1, 10, (0, 0));
        assert_eq!((tally.windows, tally.fails, tally.waited), (81, 0, 0));
        assert_eq!((t.latency.min(), t.latency.max()), (Some(2), Some(2)));
        assert_eq!((t.decode.min(), t.decode.max()), (Some(1), Some(1)));
    }

    /// Something else has the core for 100 ticks, in the third time round. The windows it
    /// holds up are late by that much, less the time between them, and all belong to one
    /// stall.
    #[test]
    fn a_replay_finds_a_stall() {
        let dem = repetition(3, 11, 0.01); // 12 rounds
        let ws = windows(&dem, 3, 3); // due every 3 rounds: 5, 8, 11, 17 (after 6), ..
        let feeds = [Feed::new()];
        let clock = Clock::new();
        let run = Run {
            replay: Some(20),
            ..Run::new(&dem, &ws, &feeds, &clock, 1)
        };
        // Batches of 2 shots to warm up and 5 that count, 840 ticks each, start at
        // 1000, 2000, ...
        let batches = [7; 5];
        let (tally, t) = simulated_pinned(run, &batches, 2, 10, (0, 0));
        assert_eq!((tally.windows, tally.waited), (75, 0));
        assert_eq!(t.excess.count(), 60, "the first time there is no best yet");
        assert_eq!((t.excess.max(), t.stalls.list().len()), (Some(0), 0));

        // Batch 3 starts at 3000. Shot 3's rounds are due from 3360 on, and its windows
        // at 3410, 3440 and 3470; shot 4's at 3530, 3560 and 3590.
        let (_, t) = simulated_pinned(run, &batches, 2, 10, (3411, 100));
        // The first was begun at 3411 and is done at 3511, not 3412: 99 late. The next
        // is done at 3513, not 3442: 71 late. The third at 3515, not 3472: 43 late.
        let stall = Stall {
            begin: 2410,
            end: 2515,
            worst: 99,
            windows: 3,
        };
        assert_eq!(t.stalls.list(), [stall], "since the first round, at 1000");
        assert_eq!((t.excess.count(), t.excess.max()), (60, Some(99)));
        assert_eq!(t.excess.percentile(95_000), Some(0), "57 of 60");

        // In the warm-up, or the first time: nothing to compare with. A window that was
        // held up the first time has a better best after the second.
        for held in [3051, 1411] {
            let (_, t) = simulated_pinned(run, &batches, 2, 10, (held, 100));
            assert_eq!((t.excess.max(), t.stalls.list().len()), (Some(0), 0));
        }
        // and one after that is found all the same
        let (_, t) = simulated_pinned(run, &batches, 2, 10, (5411, 100));
        assert_eq!(t.stalls.list().len(), 1);
    }

    /// A replay's shots are those of a run as long as one batch, as many times.
    #[test]
    fn a_replay_repeats_the_first_batch() {
        let dem = repetition(5, 29, 0.03); // 30 rounds
        let ws = windows(&dem, 1, 1); // 29 windows a shot
        let feeds: Vec<Feed> = (0..3).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        for stagger in [false, true] {
            let run = Run {
                stagger,
                replay: Some(1_000_000),
                ..Run::new(&dem, &ws, &feeds, &clock, 2)
            };
            let b = run.batches(100);
            let room = 32768 / 29; // less than there is memory for the shots
            assert_eq!(b, Batches { room, warm: 100 });
            let once = (room - 100) as u64;
            let (first, _) = stream_run(run, once, 1, 100, 20);
            let alone: u64 = (0..3)
                .map(|q| windowed_seed(&dem, 1, 1, once, feed_seed(1, q)))
                .sum();
            let sum = |t: &[Tally]| t.iter().map(|t| t.fails).sum::<u64>();
            assert_eq!(sum(&first), alone);
            assert!(alone > 0);
            // five times, and then part of it, which takes the same shots again
            let part = 77;
            let (short, _) = stream_run(run, part, 1, 100, 20);
            let (tallies, t) = stream_run(run, 5 * once + part, 1, 100, 20);
            assert_eq!(sum(&tallies), 5 * alone + sum(&short));
            let windows = 3 * 29 * (5 * once + part);
            assert_eq!(t.latency.count() as u64, windows);
            assert_eq!(t.excess.count() as u64, windows - 3 * 29 * once);
            assert!(t.excess.max() < t.on_time.max());
            assert_eq!(
                t.excess.min(),
                Some(0),
                "some window did better than before"
            );
            assert_eq!(tallies[0].counts, Counts([6; 7]), "six batches");
        }
    }

    #[test]
    fn a_replay_in_print() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let feeds = [Feed::new()];
        let clock = Clock::new();
        let run = Run {
            replay: Some(5_400),
            ..Run::new(&dem, &ws, &feeds, &clock, 1)
        };
        let mut times = Times::new();
        times.excess.record(10_800);
        times.stalls.add(Stall {
            begin: 54_000_000,
            end: 54_010_800,
            worst: 10_800,
            windows: 1,
        });
        let text = |run, n| {
            let mut s = String::new();
            Report {
                name: "x.dem",
                run,
                n,
                seed: 1,
                warmup: 5,
                period_ns: 1000,
                period: 54,
                producer: "core 0",
                decoder: "core",
                punctuality: Punctuality::default(),
                tally: Tally::default(),
                times: &times,
                freq: 54_000_000,
            }
            .write(&mut s)
            .unwrap();
            s
        };
        let s = text(run, 1_000_000); // a million times 12 rounds of 1 us
        for line in [
            "batches: up to 10922 shots, of which the first 5 aren't recorded",
            "replay: the same 10917 shots of each qubit, over and over",
            "excess: 1 samples, 1 >= 1024 ticks",
            "stalls: 1 of more than 100 us in 12.000 s",
            "  at 1.000000 s: up to 200 us late, 1 window, over after 200 us",
        ] {
            assert!(s.contains(&format!("\n{line}\n")), "{line}\n{s}");
        }
        assert!(text(run, 100).contains("replay: the same 100 shots"));
        let feeds: Vec<Feed> = (0..3).map(|_| Feed::new()).collect();
        let run = Run {
            stagger: true,
            feeds: &feeds,
            ..run
        };
        assert!(text(run, 100).contains("\nstagger: the qubits begin at round 0, 1, 2\n"));
        let plain = text(Run::new(&dem, &ws, &feeds, &clock, 1), 100);
        for word in ["replay", "excess", "stalls", "stagger"] {
            assert!(!plain.contains(word), "{plain}");
        }
    }

    /// Every batch begins with warm-up shots, at most a quarter of it, and they
    /// change neither the shots that count nor how many windows are recorded.
    #[test]
    fn every_batch_warms_up() {
        static CLOCK: Clock = Clock::new();
        let dem = repetition(5, 29, 0.03); // 2 words a shot: 16384 shots a batch
        let ws = windows(&dem, 5, 5);
        for (warmup, room, warm) in [(0, 16384, 0), (100, 16384, 100), (9999, 16384, 4096)] {
            let run = Run::new(&dem, &ws, &[], &CLOCK, 1);
            let b = run.batches(warmup);
            assert_eq!(b, Batches { room, warm });
            let n = 2 * (room - warm) as u64 + 1; // two full batches and one shot
            let (t, lat, _) = stream(&dem, &ws, 1, n, 1, warmup, 20);
            assert_eq!(t[0].fails, windowed(&dem, 5, 5, n, 0));
            assert_eq!(t[0].windows, n * ws.n_windows() as u64);
            assert_eq!(lat.count() as u64, t[0].windows);
            // The counters were read twice in each of the three batches.
            assert_eq!(t[0].counts, Counts([3; 7]));
        }
    }

    #[test]
    fn report_format() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let feeds: Vec<Feed> = (0..2).map(|_| Feed::new()).collect();
        let mut times = Times::new();
        for h in [&mut times.latency, &mut times.on_time, &mut times.decode] {
            h.record(54);
        }
        let mut s = String::new();
        Report {
            name: "x.dem",
            run: Run::new(&dem, &ws, &feeds, &Clock::new(), 2),
            n: 10,
            seed: 1,
            warmup: 5,
            period_ns: 1000,
            period: 54,
            producer: "core 0",
            decoder: "core",
            punctuality: Punctuality {
                late: 1,
                max_late: 108,
            },
            tally: Tally {
                fails: 1,
                windows: 60,
                waited: 4,
                counts: Counts([90; 7]),
            },
            times: &times,
            freq: 54_000_000,
        }
        .write(&mut s)
        .unwrap();
        // The tests may have been built with KRUST_SCHED or KRUST_NOISY, which add a line.
        let chosen = options::Chosen.to_string();
        let lines: Vec<_> = s.lines().filter(|l| !chosen.contains(l)).collect();
        assert_eq!(
            lines[..5],
            [
                "x.dem: 24 detectors, 58 edges, 58 mechanisms n=10 seed=1 warmup=5",
                "windows: 3 per shot, each commits 3 and looks 3 further",
                "batches: up to 32768 shots, of which the first 5 aren't recorded",
                "wstream: one round every 1000 ns (54 ticks), core 0 -> 2 decoder cores, \
                 a logical qubit each",
                "logical failures: 1 (50000 ppm)",
            ]
        );
        assert!(s.contains("producer: 1 rounds more than a period late (latest 2000 ns)\n"));
        assert!(s.contains("\nontime: 1 samples"));
        assert!(s.contains("waited: 4 of 60 windows"));
        assert!(s.contains("counted per window, waiting included:\n  cycles "));
        assert!(s.ends_with("  L1 instruction cache misses         1.50\n"));
    }
}
