//! Multicore streaming: one core plays the hardware and several decode.
//!
//! The same experiment as `stream` (syndromes published on a schedule,
//! decoded as they arrive), but with any number of decoder cores pulling
//! work from a shared queue, so a slow shot no longer holds up the ones
//! behind it while other cores sit idle.
//!
//! * The **pool** holds `N` shots in place (~4 KB each). Shot `i` lives in
//!   slot `i % N`; the producer reuses a slot only once the shot before it
//!   in that slot has been released, so nothing is ever copied.
//! * The producer (`produce`) samples each shot into its slot, waits until
//!   it's due, stamps its arrival and pushes the slot's **index** onto the
//!   work queue (`queue::Queue`): just 4 bytes go through the queue.
//! * Each decoder core (`decode_worker`) pops an index, decodes that slot,
//!   writes the outcome next to it and marks it done.
//! * The producer, between shots, **releases** finished shots in order:
//!   shot `i` only after shot `i - 1`. That is when a correction could
//!   leave the decoder (corrections must be applied, or fed forward, in
//!   order), and it frees the slot.
//!
//! Three times come out of each shot:
//!
//! * `decode_time`: the decode alone (on whichever core ran it);
//! * `decoded`: due to that core finishing: what one shot waited;
//! * `latency`: due to the correction being *available in order*,
//!   i.e. once it and every earlier shot are decoded. This is computed
//!   from the decode finish times (the latest finish among shots up to
//!   this one), not from when the producer happened to look, so it
//!   doesn't depend on how busy the producer was. With one decoder core it
//!   equals `decoded`; the difference with several is the cost of
//!   decoding out of order.
//!
//! Both latencies count from when the shot was *due* (see `stream`): a
//! shot the producer couldn't publish on time, because every slot was
//! taken, waited in a real system too.
//!
//! The failure count must equal `sim::run`'s for the same arguments, for
//! any number of decoder cores: that checks the whole hand-off.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::hist::Histogram;
use crate::queue::Queue;
use crate::rng::XorShift64;
use crate::sim::{graph, sample, warmup_seed, Code, Scratch};
use crate::stream::{ProducerReport, Shot};
use crate::{decode, defects, words};

/// The most decoder cores a pool keeps per-core counts for.
pub const MAX_WORKERS: usize = 8;

/// What a decoder core leaves in a slot for the producer.
#[derive(Clone, Copy)]
struct Outcome {
    /// Counter when the decode started and finished.
    start: u64,
    end: u64,
    /// The correction disagrees with the errors on the logical: a failure.
    failed: bool,
}

/// One shot and its outcome. Aligned to a cache line so the `done` flags
/// of neighbouring slots, written by different cores, never share one.
#[repr(align(64))]
struct Slot {
    /// 1 once the outcome is written (by a decoder core, Release); back to
    /// 0 when released (by the producer).
    done: AtomicU64,
    outcome: UnsafeCell<Outcome>,
    shot: UnsafeCell<Shot>,
}

/// The shared state of a multicore stream run: `N` shots in flight at
/// most. `N` must be a power of two (the work queue's size).
pub struct Pool<const N: usize> {
    slots: [Slot; N],
    work: Queue<u32, N>,
    /// Set by the producer once every shot is released: decoder cores stop.
    stop: AtomicBool,
    /// Shots decoded by each decoder core in the last run.
    per_worker: [AtomicU64; MAX_WORKERS],
}

// SAFETY: a slot's shot is written only by the producer, before its index
// is pushed (the queue's Release/Acquire orders it before the decoder
// core's reads), and not again until the slot is released; its outcome is
// written only by the one decoder core that popped the index, before the
// Release store to `done`, and read by the producer after an Acquire load
// of it. So no slot is ever written by two cores at once, or read while
// being written.
unsafe impl<const N: usize> Sync for Pool<N> {}

impl<const N: usize> Pool<N> {
    pub const fn new() -> Self {
        Self {
            slots: [const {
                Slot {
                    done: AtomicU64::new(0),
                    outcome: UnsafeCell::new(Outcome {
                        start: 0,
                        end: 0,
                        failed: false,
                    }),
                    shot: UnsafeCell::new(Shot::EMPTY),
                }
            }; N],
            work: Queue::new(),
            stop: AtomicBool::new(false),
            per_worker: [const { AtomicU64::new(0) }; MAX_WORKERS],
        }
    }

    /// Get ready for a run: every slot free, the counts zeroed, `stop`
    /// cleared. Call before starting the run's decoder cores (a decoder
    /// that starts while `stop` is still set from the last run would quit
    /// at once), with none still running from the last run.
    pub fn prepare(&self) {
        for s in &self.slots {
            s.done.store(0, Ordering::Relaxed);
        }
        for c in &self.per_worker {
            c.store(0, Ordering::Relaxed);
        }
        assert!(self.work.is_empty(), "work left from an earlier run");
        self.stop.store(false, Ordering::Release);
    }

    /// Shots decoded by decoder core `w` in the last run.
    pub fn decoded_by(&self, w: usize) -> u64 {
        self.per_worker[w].load(Ordering::Relaxed)
    }
}

impl<const N: usize> Default for Pool<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Times recorded for a multicore stream run (see the module docs).
pub struct Times<'a> {
    pub latency: &'a mut Histogram,
    pub decoded: &'a mut Histogram,
    pub decode_time: &'a mut Histogram,
}

/// The hardware side, plus in-order release: publish `warmup` warm-up
/// shots and then `n` timed shots of `code` at distance `d`, one due every
/// `period` ticks of `now` (0: as fast as the decoders take them), sampled
/// exactly as `sim::run` samples them; release them in order as decoder
/// cores finish them. Returns once every shot is released, having told the
/// decoder cores to stop. Returns the producer's report and the number of
/// logical failures.
///
/// Call `pool.prepare()` first, before starting the decoder cores.
#[allow(clippy::too_many_arguments)]
pub fn produce<const N: usize, F: FnMut() -> u64>(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
    scratch: &mut Scratch,
    pool: &Pool<N>,
    times: Times,
    mut now: F,
) -> (ProducerReport, u64) {
    assert!(code.can_stream(d), "distance out of range for streaming");
    let Scratch {
        edges,
        logical,
        inc_start,
        inc,
        errors,
        syndrome,
        ..
    } = scratch;
    let g = graph(code, d, edges, logical, inc_start, inc);
    let errors = &mut errors[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(g.n_vertices())];
    let mut warm_rng = XorShift64::new(warmup_seed(seed));
    let mut rng = XorShift64::new(seed);

    assert!(
        !pool.stop.load(Ordering::Relaxed) && pool.work.is_empty(),
        "pool not prepared (Pool::prepare)"
    );

    let total = warmup + n;
    let mut rep = ProducerReport::default();
    let mut fails = 0;
    let mut released = 0u64; // shots released so far (all in order)
    let mut ready = 0u64; // when every shot released so far was decoded

    // Release the next shot if it's done. Returns whether it was.
    let mut release = |released: &mut u64, ready: &mut u64| -> bool {
        let slot = &pool.slots[(*released % N as u64) as usize];
        if slot.done.load(Ordering::Acquire) == 0 {
            return false;
        }
        // SAFETY: done, so its decoder core has finished with the slot
        // (outcome written before its Release store), and the producer
        // won't touch the shot again until it's released, below.
        let (o, s) = unsafe { (*slot.outcome.get(), &*slot.shot.get()) };
        *ready = (*ready).max(o.end);
        if !s.warmup {
            times.latency.record(*ready - s.due);
            times.decoded.record(o.end - s.due);
            times.decode_time.record(o.end - o.start);
            fails += o.failed as u64;
        }
        slot.done.store(0, Ordering::Relaxed); // only the producer reads it next
        *released += 1;
        true
    };

    let start = now();
    let mut last = start;
    for i in 0..total {
        let warm = i < warmup;
        let due = start + i * period;

        // Room for shot i: its slot's previous shot, i - N, released.
        if i >= released + N as u64 {
            if !warm {
                rep.blocked += 1;
            }
            while i >= released + N as u64 {
                if !release(&mut released, &mut ready) {
                    core::hint::spin_loop();
                }
            }
        }

        let idx = (i % N as u64) as u32;
        // SAFETY: slot idx is free (its last shot was released) and not
        // yet published: only the producer touches it until the push.
        let s = unsafe { &mut *pool.slots[idx as usize].shot.get() };
        sample(
            &g,
            p_ppm,
            if warm { &mut warm_rng } else { &mut rng },
            errors,
        );
        g.syndrome(errors, syndrome);
        s.n_defects = defects(syndrome, g.n_checks(), &mut s.defects) as u32;
        s.logical_parity = g.logical_parity(errors);
        s.warmup = warm;

        // Wait until it's due, releasing finished shots meanwhile.
        let mut t = now();
        while t < due {
            if !release(&mut released, &mut ready) {
                core::hint::spin_loop();
            }
            t = now();
        }
        s.arrival = t;
        s.due = if period > 0 { due } else { t };
        last = t;
        // At most N shots are unreleased, so the N-slot queue has room.
        let pushed = pool.work.push(idx);
        debug_assert!(pushed.is_ok());

        if !warm {
            let late = if period > 0 { t - due } else { 0 }; // no schedule: never late
            rep.max_late = rep.max_late.max(late);
            rep.late += (period > 0 && late > period) as u64;
            rep.max_in_flight = rep.max_in_flight.max(i + 1 - released);
        }
    }
    rep.elapsed = last - (start + warmup * period);

    while released < total {
        if !release(&mut released, &mut ready) {
            core::hint::spin_loop();
        }
    }
    pool.stop.store(true, Ordering::Release);
    (rep, fails)
}

/// A decoder core (number `worker`, below MAX_WORKERS): decode shots of
/// `code` at distance `d` from the pool's work queue until the producer
/// says stop. Returns the number of shots it decoded.
///
/// It polls, and never takes an interrupt; with nothing to do it calls
/// `idle` (a spin hint, say) and looks again.
pub fn decode_worker<const N: usize, F: FnMut() -> u64, I: FnMut()>(
    code: Code,
    d: usize,
    worker: usize,
    scratch: &mut Scratch,
    pool: &Pool<N>,
    mut now: F,
    mut idle: I,
) -> u64 {
    assert!(code.can_stream(d), "distance out of range for streaming");
    assert!(worker < MAX_WORKERS, "too many decoder cores");
    let Scratch {
        edges,
        logical,
        inc_start,
        inc,
        ws,
        correction,
        ..
    } = scratch;
    let g = graph(code, d, edges, logical, inc_start, inc);
    let correction = &mut correction[..words(g.n_qubits())];
    let mut count = 0;
    loop {
        let Some(idx) = pool.work.pop() else {
            if pool.stop.load(Ordering::Acquire) {
                break;
            }
            idle();
            continue;
        };
        let slot = &pool.slots[idx as usize];
        // SAFETY: popping idx makes this core the only reader of the shot
        // (the producer wrote it before pushing idx and won't touch it
        // until it's released, which needs `done` below) and the only
        // writer of the outcome.
        let s = unsafe { &*slot.shot.get() };
        let start = now();
        decode(&g, ws, &s.defects[..s.n_defects as usize], correction);
        let end = now();
        let failed = s.logical_parity != g.logical_parity(correction);
        unsafe { *slot.outcome.get() = Outcome { start, end, failed } };
        slot.done.store(1, Ordering::Release); // hand the slot back
        count += 1;
    }
    pool.per_worker[worker].store(count, Ordering::Relaxed);
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    fn ticks(t0: Instant) -> impl FnMut() -> u64 + Clone {
        move || t0.elapsed().as_nanos() as u64
    }

    /// One producer and 1-3 decoder threads, through a small pool so it
    /// fills up: the same failures as `sim::run`, every shot timed once,
    /// the work split over every decoder, and in-order latency never below
    /// a shot's own.
    #[test]
    fn pool_matches_sim() {
        for (code, d, p, n, period, workers) in [
            (Code::Surface, 5, 80_000, 20_000, 0, 1),
            (Code::Surface, 5, 80_000, 20_000, 0, 3),
            (Code::Surface, 13, 50_000, 5_000, 2_000, 2),
            (Code::Repetition, 9, 100_000, 10_000, 0, 3),
        ] {
            let want = {
                let mut s = Scratch::boxed();
                let mut h = Histogram::new();
                let mut t = 0;
                crate::sim::run(code, d, p, n, 7, 100, &mut s, &mut h, || {
                    t += 1;
                    t
                })
            };
            let pool: Arc<Pool<8>> = Arc::new(Pool::new());
            pool.prepare();
            let t0 = Instant::now();
            let handles: Vec<_> = (0..workers)
                .map(|w| {
                    let pool = pool.clone();
                    std::thread::spawn(move || {
                        let mut s = Scratch::boxed();
                        decode_worker(code, d, w, &mut s, &pool, ticks(t0), std::hint::spin_loop)
                    })
                })
                .collect();
            let mut s = Scratch::boxed();
            let (mut lat, mut dec, mut dt) = (
                Box::new(Histogram::new()),
                Box::new(Histogram::new()),
                Box::new(Histogram::new()),
            );
            let times = Times {
                latency: &mut lat,
                decoded: &mut dec,
                decode_time: &mut dt,
            };
            let (rep, fails) = produce(
                code,
                d,
                p,
                n,
                7,
                100,
                period,
                &mut s,
                &pool,
                times,
                ticks(t0),
            );
            let counts: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();

            assert_eq!(fails, want, "{code:?} d={d} with {workers} decoders");
            assert_eq!(
                (lat.count(), dec.count(), dt.count()),
                (n as u32, n as u32, n as u32)
            );
            assert_eq!(
                counts.iter().sum::<u64>(),
                n + 100,
                "every shot decoded once"
            );
            for (w, &c) in counts.iter().enumerate() {
                assert_eq!(pool.decoded_by(w), c);
            }
            assert!(rep.max_in_flight <= 8);
            // Latency runs from when a shot was due, so it includes any
            // wait to be published: never below the latest publication.
            assert!(lat.max().unwrap() >= rep.max_late);
            assert!(lat.min() >= dec.min());
            assert!(pool.work.is_empty());
        }
    }

    /// Two runs back to back on one pool: the second starts clean.
    #[test]
    fn pool_reusable() {
        let pool: Arc<Pool<4>> = Arc::new(Pool::new());
        let t0 = Instant::now();
        for _ in 0..2 {
            pool.prepare(); // the first run left `stop` set
            let p2 = pool.clone();
            let h = std::thread::spawn(move || {
                let mut s = Scratch::boxed();
                decode_worker(
                    Code::Surface,
                    5,
                    0,
                    &mut s,
                    &p2,
                    ticks(t0),
                    std::hint::spin_loop,
                )
            });
            let mut s = Scratch::boxed();
            let (mut a, mut b, mut c) = (Histogram::new(), Histogram::new(), Histogram::new());
            let times = Times {
                latency: &mut a,
                decoded: &mut b,
                decode_time: &mut c,
            };
            let (_, fails) = produce(
                Code::Surface,
                5,
                80_000,
                1000,
                3,
                10,
                0,
                &mut s,
                &pool,
                times,
                ticks(t0),
            );
            assert_eq!(h.join().unwrap(), 1010);
            let mut s = Scratch::boxed();
            let mut t = 0;
            let want = crate::sim::run(
                Code::Surface,
                5,
                80_000,
                1000,
                3,
                10,
                &mut s,
                &mut Histogram::new(),
                || {
                    t += 1;
                    t
                },
            );
            assert_eq!(fails, want);
        }
    }

    // TODO(test, P1): check in-order release with times chosen by hand. If shot 0
    // finishes at 100 and shot 1 at 40, shot 1's `decoded` runs to 40 but its
    // `latency` to 100, because it had to wait its turn. That rule is the main
    // result of every mstream run, and today only `lat.min() >= dec.min()` checks
    // it. (Pull `release` out of `produce`, so a test can call it directly.)
    //
    // TODO(test, P2): decide what should happen if a decoder core dies in the
    // middle of a run. Today the producer waits for its shot forever, with no
    // message.
}
