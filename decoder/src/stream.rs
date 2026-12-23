//! Streaming: syndromes arrive one at a time, on a fixed schedule, and the
//! decoder keeps up with them, as it must next to a running quantum
//! computer. Where `sim::run` times each decode on its own, this measures
//! what a real system sees: the time from a syndrome being *due* to its
//! correction being ready, which also counts any wait behind earlier shots
//! and the hand-off between the core that receives syndromes and the core
//! that decodes them.
//!
//! Latency counts from when a shot was due, not from when the producer
//! managed to publish it: quantum hardware delivers syndromes on schedule
//! whether the decoder is ready or not, so a shot that had to wait for room
//! (a backlog) waited in a real system too, upstream. Without a schedule
//! (`period` 0) there is no due time, and latency counts from publishing.
//!
//! Two sides, normally on two cores:
//!
//! * `produce` plays the hardware: it samples each shot (exactly as
//!   `sim::run` does: same seeds, same errors), waits until the shot is
//!   due (one every `period` counter ticks), stamps its due and arrival
//!   times and hands it over through a `Channel`.
//! * `consume` is the decoder: it polls the channel, decodes each shot as
//!   soon as it sees it, and records due-to-correction latency and decode
//!   time.
//!
//! The channel holds only what a decoder would get from hardware: the
//! fired checks. The errors stay with the producer, which sends one bit,
//! their parity on the logical operator, so the consumer can still count
//! logical failures. The count must equal `sim::run`'s for the same
//! arguments: that checks the whole pipeline end to end.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::hist::Histogram;
use crate::rng::XorShift64;
use crate::sim::{graph, sample, warmup_seed, Code, Scratch};

/// Most defects (fired checks) one shot can carry. A shot needs room for
/// its defects, not for every vertex of the graph: at realistic error rates
/// they are a small fraction. A shot with more would stop the run (see
/// `crate::defects`), and krust with it, so `Code::can_stream` only allows
/// distances with no more checks than this.
pub const MAX_DEFECTS: usize = 1024;
use crate::{decode, defects, words};

/// One syndrome in flight.
#[derive(Clone, Copy)]
pub struct Shot {
    /// Counter value when the syndrome was due: when hardware would have
    /// delivered it (with `period` 0, no schedule: same as `arrival`).
    pub due: u64,
    /// Counter value when the syndrome became available (was published):
    /// `due`, or later if the producer had to wait for room.
    pub arrival: u64,
    /// A warm-up shot: decoded, but not timed or counted.
    pub warmup: bool,
    /// Parity of the errors on the logical's support (for checking only).
    pub logical_parity: bool,
    pub n_defects: u32,
    /// The fired checks, `defects[..n_defects]`, in increasing order.
    pub defects: [u32; MAX_DEFECTS],
}

impl Shot {
    pub const EMPTY: Shot = Shot {
        due: 0,
        arrival: 0,
        warmup: false,
        logical_parity: false,
        n_defects: 0,
        defects: [0; MAX_DEFECTS],
    };
}

/// A counter alone on its cache line (64 bytes covers the Cortex-A72 and
/// A57), so the producer's and consumer's writes don't invalidate each
/// other's line ("false sharing").
#[repr(align(64))]
struct Counter(AtomicU64);

/// Lock-free single-producer, single-consumer channel of N shots.
///
/// Shots are written and read in place (they're ~4 KB, so copying them in
/// and out would cost more than the hand-off itself). `head` counts shots
/// published, `tail` shots consumed; both only grow. Exactly one context
/// may call `produce` and exactly one `consume`.
pub struct Channel<const N: usize> {
    slots: [UnsafeCell<Shot>; N],
    head: Counter, // written by the producer
    tail: Counter, // written by the consumer
}

// SAFETY: single producer, single consumer. The producer writes a slot
// only while it is free and unpublished (between the consumer's Release of
// `tail` past it and its own Release of `head`); the consumer reads it only
// between those two stores the other way round. The Acquire loads on each
// side order the slot accesses against them.
unsafe impl<const N: usize> Sync for Channel<N> {}

impl<const N: usize> Channel<N> {
    pub const fn new() -> Self {
        Self {
            slots: [const { UnsafeCell::new(Shot::EMPTY) }; N],
            head: Counter(AtomicU64::new(0)),
            tail: Counter(AtomicU64::new(0)),
        }
    }

    /// Shots published but not yet consumed.
    pub fn in_flight(&self) -> u64 {
        self.head.0.load(Ordering::Acquire) - self.tail.0.load(Ordering::Acquire)
    }

    /// Producer: fill the next free slot with `fill` and publish it.
    /// Returns false, without calling `fill`, if all N slots are in use.
    pub fn produce(&self, fill: impl FnOnce(&mut Shot)) -> bool {
        let head = self.head.0.load(Ordering::Relaxed); // our own counter
        let tail = self.tail.0.load(Ordering::Acquire); // has the consumer released the slot?
        if head - tail == N as u64 {
            return false;
        }
        // SAFETY: slot `head` is free (the consumer is done with it) and not
        // yet visible to the consumer: only we touch it until the store below.
        fill(unsafe { &mut *self.slots[(head % N as u64) as usize].get() });
        self.head.0.store(head + 1, Ordering::Release); // publish
        true
    }

    /// Consumer: run `read` on the oldest published shot, then free its
    /// slot. None, without calling `read`, if there is none.
    pub fn consume<R>(&self, read: impl FnOnce(&Shot) -> R) -> Option<R> {
        let tail = self.tail.0.load(Ordering::Relaxed); // our own counter
        let head = self.head.0.load(Ordering::Acquire); // is the shot published?
        if head == tail {
            return None;
        }
        // SAFETY: slot `tail` was published (head > tail, Acquire above) and
        // the producer won't touch it again until we release it below.
        let r = read(unsafe { &*self.slots[(tail % N as u64) as usize].get() });
        self.tail.0.store(tail + 1, Ordering::Release); // free the slot
        Some(r)
    }
}

impl<const N: usize> Default for Channel<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// What the producer saw.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProducerReport {
    /// Shots published later than due by more than one period: the
    /// producer itself (sampling) couldn't keep up with the schedule.
    pub late: u64,
    /// The latest a shot was published, in ticks after it was due (0 with
    /// no schedule, `period` 0).
    pub max_late: u64,
    /// Shots that found every slot in use and had to wait for the decoder.
    pub blocked: u64,
    /// Most shots in flight at once (including the one just published).
    pub max_in_flight: u64,
    /// Ticks from the first timed shot being due to the last published.
    pub elapsed: u64,
}

/// The hardware side: publish `warmup` warm-up shots and then `n` timed
/// shots of `code` at distance `d`, one due every `period` ticks of `now`
/// (0: as fast as the channel takes them). Shots are sampled exactly as
/// `sim::run` samples them.
///
/// Each shot is sampled before it's due, then published when due (or as
/// soon as possible after), and its arrival stamped at that moment. If
/// the channel is full, the producer waits for a free slot: a backlog,
/// counted in `blocked` (a real system would have to buffer or drop). The
/// wait counts in the shot's latency, which runs from when it was due.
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
    ch: &Channel<N>,
    mut now: F,
) -> ProducerReport {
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
    let mut rep = ProducerReport::default();
    let start = now();
    let mut last = start;
    for i in 0..warmup + n {
        let warm = i < warmup;
        let due = start + i * period;
        let mut waited = false;
        loop {
            let published = ch.produce(|s| {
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
                let mut t = now();
                while t < due {
                    core::hint::spin_loop();
                    t = now();
                }
                s.arrival = t;
                s.due = if period > 0 { due } else { t };
                last = t;
            });
            if published {
                break;
            }
            if !waited && !warm {
                rep.blocked += 1;
            }
            waited = true;
            core::hint::spin_loop();
        }
        if !warm {
            let late = if period > 0 { last - due } else { 0 }; // no schedule: never late
            rep.max_late = rep.max_late.max(late);
            rep.late += (period > 0 && late > period) as u64;
            rep.max_in_flight = rep.max_in_flight.max(ch.in_flight());
        }
    }
    rep.elapsed = last - (start + warmup * period);
    rep
}

/// The decoder side: decode `warmup + n` shots from `ch` as they arrive,
/// for the same `code` and `d` as the producer. Records each timed shot's
/// due-to-correction time in `latency` and its decode time in
/// `decode_time`; returns the number of logical failures.
///
/// It polls: no interrupts, no sleeping, so it reacts within a few
/// instructions of a shot being published.
#[allow(clippy::too_many_arguments)]
pub fn consume<const N: usize, F: FnMut() -> u64>(
    code: Code,
    d: usize,
    n: u64,
    warmup: u64,
    scratch: &mut Scratch,
    ch: &Channel<N>,
    latency: &mut Histogram,
    decode_time: &mut Histogram,
    mut now: F,
) -> u64 {
    assert!(code.can_stream(d), "distance out of range for streaming");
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

    let mut fails = 0;
    let mut done = 0;
    while done < warmup + n {
        let shot = ch.consume(|s| {
            let t0 = now();
            decode(&g, ws, &s.defects[..s.n_defects as usize], correction);
            let t1 = now();
            (s.due, s.warmup, s.logical_parity, t0, t1)
        });
        let Some((due, warm, parity, t0, t1)) = shot else {
            core::hint::spin_loop();
            continue;
        };
        done += 1;
        if !warm {
            latency.record(t1 - due);
            decode_time.record(t1 - t0);
            fails += (parity != g.logical_parity(correction)) as u64;
        }
    }
    fails
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    fn ticks(t0: Instant) -> impl FnMut() -> u64 {
        move || t0.elapsed().as_nanos() as u64
    }

    /// Producer and consumer on two threads, through a small channel so it
    /// fills up: the same failure count as `sim::run`, every shot timed,
    /// and the channel empty at the end.
    #[test]
    fn stream_matches_sim() {
        for (code, d, p, n, period) in [
            (Code::Surface, 5, 80_000, 20_000, 0),
            (Code::Surface, 13, 50_000, 5_000, 2_000),
            (Code::Repetition, 9, 100_000, 10_000, 0),
            // Faster than it can decode: a backlog
            (Code::Surface, 13, 50_000, 5_000, 100),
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
            let ch: Arc<Channel<4>> = Arc::new(Channel::new());
            let t0 = Instant::now();
            let ch2 = ch.clone();
            let consumer = std::thread::spawn(move || {
                let mut s = Scratch::boxed();
                let (mut lat, mut dec) = (Box::new(Histogram::new()), Box::new(Histogram::new()));
                let fails = consume(code, d, n, 100, &mut s, &ch2, &mut lat, &mut dec, ticks(t0));
                (fails, lat.count(), dec.count(), lat.max().unwrap())
            });
            let mut s = Scratch::boxed();
            let rep = produce(code, d, p, n, 7, 100, period, &mut s, &ch, ticks(t0));
            let (fails, nl, nd, lat_max) = consumer.join().unwrap();
            assert_eq!(fails, want, "{code:?} d={d}");
            assert_eq!((nl, nd), (n as u32, n as u32));
            assert_eq!(ch.in_flight(), 0);
            assert!(rep.max_in_flight <= 4);
            // Latency runs from when a shot was due, so it includes any
            // wait to be published: never below the latest publication.
            assert!(lat_max >= rep.max_late);
            if period == 100 {
                assert!(rep.blocked > 0, "a 100 ns period should back up");
            }
        }
    }

    /// The channel hands shots over in order, and refuses when full.
    #[test]
    fn channel_order_and_capacity() {
        let ch: Channel<3> = Channel::new();
        for i in 0..3 {
            assert!(ch.produce(|s| s.arrival = i));
        }
        assert!(!ch.produce(|_| panic!("filled a full channel")));
        assert_eq!(ch.in_flight(), 3);
        assert_eq!(ch.consume(|s| s.arrival), Some(0));
        assert!(ch.produce(|s| s.arrival = 3));
        for i in 1..4 {
            assert_eq!(ch.consume(|s| s.arrival), Some(i));
        }
        assert_eq!(ch.consume(|s| s.arrival), None);
    }

    // TODO(test, P1): check the latency arithmetic with a fake clock. The tests
    // here use real time, so they can only say "about right". With a counter the
    // test controls and a channel big enough to hold every shot, run `produce`,
    // then `consume`, on one thread, and work out by hand what `latency`, `late`,
    // `max_late` and `elapsed` must be. Include a shot published late: its
    // latency must count from when it was *due*, not from when it arrived.
    //
    // TODO(test, P3): a shot with more than MAX_DEFECTS defects stops the run
    // with a message, instead of dropping the extra ones.
}
