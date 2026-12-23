//! A bounded, lock-free work queue that several cores can push to and pull
//! from at once: how krust hands decoding work to whichever core is free.
//!
//! The design is Dmitry Vyukov's bounded MPMC queue
//! (<https://sites.google.com/site/1024cores/home/lock-free-algorithms/queues/bounded-mpmc-queue>).
//! Each slot carries a sequence number saying whose turn it is:
//!
//! * slot `i` starts with `seq = i`, meaning "free for the push with
//!   ticket `i`";
//! * a push that claims ticket `t` (by advancing `tail` from `t` to `t+1`)
//!   writes the value, then sets `seq = t + 1`: "full, for the pop with
//!   ticket `t`";
//! * a pop that claims ticket `t` (advancing `head`) reads the value, then
//!   sets `seq = t + N`: "free for the push with ticket `t + N`", one lap
//!   later.
//!
//! So a push or pop compares the slot's `seq` with its ticket: equal means
//! go ahead (if it wins the race to claim the ticket), behind means the
//! queue is full (push) or empty (pop), and ahead means another core got
//! there first, so it retries with a fresh ticket. Nobody ever waits for
//! another core while holding anything: no locks, no interrupts.
//!
//! Values are copied in and out, so keep `T` small: a window or a slot
//! index, not the syndrome data itself (that stays in place in a shared
//! buffer, see `stream`).
//!
//! Waiting is up to the caller: `pop` returns `None` at once on an empty
//! queue. On AArch64 a consumer can sleep with `wfe` and have the producer
//! wake it with `sev` after a push, which costs no interrupt.

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU64, Ordering};

/// One slot, alone on its cache line (64 bytes: Cortex-A72/A57): two
/// cores popping neighbouring slots at the same time don't contend for
/// one line ("false sharing").
#[repr(align(64))]
struct Slot<T> {
    seq: AtomicU64,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// A ticket counter, alone on its cache line, so pushes and pops don't
/// contend for one line either.
#[repr(align(64))]
struct Counter(AtomicU64);

/// A queue of up to `N` values of `T`, for any number of producers and
/// consumers. `N` must be a power of two, and at least 2. Lives in a `static`:
///
/// ```
/// use decoder::queue::Queue;
/// static WORK: Queue<u32, 64> = Queue::new();
/// assert!(WORK.push(7).is_ok());
/// assert_eq!(WORK.pop(), Some(7));
/// ```
///
/// A size that isn't a power of two doesn't compile:
///
/// ```compile_fail
/// static BAD: decoder::queue::Queue<u32, 48> = decoder::queue::Queue::new();
/// ```
///
/// Neither does a queue of one: with a single slot, "holds ticket 0's value" and
/// "free for ticket 1" are both `seq` = 1, so a second push would overwrite the
/// first.
///
/// ```compile_fail
/// static BAD: decoder::queue::Queue<u32, 1> = decoder::queue::Queue::new();
/// ```
pub struct Queue<T, const N: usize> {
    slots: [Slot<T>; N],
    /// Next push ticket (values pushed so far).
    tail: Counter,
    /// Next pop ticket (values popped so far).
    head: Counter,
}

// SAFETY: a value is written only by the push that claimed its slot's
// ticket and read only by the pop that claimed the matching one; the
// Release store of `seq` after each and the Acquire load before order the
// accesses (see the module documentation). Values move between threads,
// so T must be Send.
unsafe impl<T: Send, const N: usize> Sync for Queue<T, N> {}
unsafe impl<T: Send, const N: usize> Send for Queue<T, N> {}

impl<T: Copy, const N: usize> Queue<T, N> {
    const MASK: u64 = {
        assert!(
            N.is_power_of_two() && N > 1,
            "Queue size N must be a power of two, and at least 2"
        );
        N as u64 - 1
    };

    pub const fn new() -> Self {
        let _ = Self::MASK; // check N at compile time
        let mut slots = [const {
            Slot {
                seq: AtomicU64::new(0),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            }
        }; N];
        let mut i = 0;
        while i < N {
            slots[i].seq = AtomicU64::new(i as u64); // slot i: free for push ticket i
            i += 1;
        }
        Self {
            slots,
            tail: Counter(AtomicU64::new(0)),
            head: Counter(AtomicU64::new(0)),
        }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    /// Add `value` at the back. Gives it back if the queue is full.
    pub fn push(&self, value: T) -> Result<(), T> {
        let mut t = self.tail.0.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[(t & Self::MASK) as usize];
            let seq = slot.seq.load(Ordering::Acquire); // has its last pop finished?
            match seq.wrapping_sub(t) as i64 {
                0 => {
                    // Free for ticket t: claim it, if no other push did.
                    match self.tail.0.compare_exchange_weak(
                        t,
                        t + 1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            // SAFETY: ticket t is ours: no other push can
                            // claim this slot, and no pop reads it until
                            // the store below.
                            unsafe { (*slot.value.get()).write(value) };
                            slot.seq.store(t + 1, Ordering::Release); // publish
                            return Ok(());
                        }
                        Err(now) => t = now, // lost the race: next ticket
                    }
                }
                // A lap behind: the value pushed N tickets ago is still
                // there, unpopped. Full.
                d if d < 0 => return Err(value),
                // Another push already took ticket t.
                _ => t = self.tail.0.load(Ordering::Relaxed),
            }
        }
    }

    /// Take the value at the front, or None if the queue is empty.
    pub fn pop(&self) -> Option<T> {
        let mut t = self.head.0.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[(t & Self::MASK) as usize];
            let seq = slot.seq.load(Ordering::Acquire); // has its push finished?
            match seq.wrapping_sub(t + 1) as i64 {
                0 => {
                    // Full, for ticket t: claim it, if no other pop did.
                    match self.head.0.compare_exchange_weak(
                        t,
                        t + 1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            // SAFETY: the push for ticket t wrote the
                            // value before its Release store, which our
                            // Acquire load saw; ticket t is ours alone.
                            let value = unsafe { (*slot.value.get()).assume_init_read() };
                            slot.seq.store(t + N as u64, Ordering::Release); // free, a lap on
                            return Some(value);
                        }
                        Err(now) => t = now,
                    }
                }
                // Nothing pushed for ticket t yet (or still being written).
                d if d < 0 => return None,
                // Another pop already took ticket t.
                _ => t = self.head.0.load(Ordering::Relaxed),
            }
        }
    }

    /// Values in the queue right now (approximate while others push or pop).
    pub fn len(&self) -> usize {
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Relaxed);
        tail.saturating_sub(head).min(N as u64) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Copy, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn fifo_full_and_empty() {
        let q: Queue<u32, 4> = Queue::new();
        assert_eq!(q.pop(), None);
        for i in 0..4 {
            assert!(q.push(i).is_ok());
        }
        assert_eq!(q.push(99), Err(99), "a full queue refuses");
        assert_eq!(q.len(), 4);
        for i in 0..4 {
            assert_eq!(q.pop(), Some(i));
        }
        assert_eq!(q.pop(), None);
        assert!(q.is_empty());
    }

    /// Many laps around a small ring, interleaving pushes and pops so the
    /// sequence numbers wrap through every slot state.
    #[test]
    fn many_laps() {
        let q: Queue<u64, 8> = Queue::new();
        let (mut next_in, mut next_out) = (0u64, 0u64);
        for round in 0..10_000u64 {
            for _ in 0..(round % 8 + 1) {
                if q.push(next_in).is_ok() {
                    next_in += 1;
                }
            }
            for _ in 0..(round % 5 + 1) {
                if let Some(v) = q.pop() {
                    assert_eq!(v, next_out);
                    next_out += 1;
                }
            }
        }
        while let Some(v) = q.pop() {
            assert_eq!(v, next_out);
            next_out += 1;
        }
        assert_eq!(next_out, next_in);
    }

    /// `producers` threads push `per_producer` values each (tagged with the
    /// producer) through a small queue to `consumers` threads, all at once.
    /// Every value must come out exactly once, and each consumer must see
    /// each producer's values in the order they were pushed.
    fn stress(producers: u64, consumers: usize, per_producer: u64) {
        let q: Arc<Queue<u64, 16>> = Arc::new(Queue::new());
        let done = Arc::new(AtomicBool::new(false));
        let total = producers * per_producer;
        let start = Arc::new(std::sync::Barrier::new(producers as usize + consumers));

        let cons: Vec<_> = (0..consumers)
            .map(|_| {
                let (q, done, start) = (q.clone(), done.clone(), start.clone());
                thread::spawn(move || {
                    let mut got = Vec::new();
                    let mut last = vec![None::<u64>; producers as usize];
                    start.wait();
                    loop {
                        match q.pop() {
                            Some(v) => {
                                let (p, i) = (v >> 32, v & 0xffff_ffff);
                                if let Some(prev) = last[p as usize] {
                                    assert!(i > prev, "producer {p}: {i} after {prev}");
                                }
                                last[p as usize] = Some(i);
                                got.push(v);
                            }
                            None if done.load(Ordering::Acquire) && q.is_empty() => break,
                            None => std::hint::spin_loop(),
                        }
                    }
                    got
                })
            })
            .collect();

        let prods: Vec<_> = (0..producers)
            .map(|p| {
                let (q, start) = (q.clone(), start.clone());
                thread::spawn(move || {
                    start.wait();
                    for i in 0..per_producer {
                        let mut v = p << 32 | i;
                        while let Err(back) = q.push(v) {
                            v = back;
                            std::hint::spin_loop();
                        }
                    }
                })
            })
            .collect();
        for p in prods {
            p.join().unwrap();
        }
        done.store(true, Ordering::Release);

        let mut all: Vec<u64> = cons.into_iter().flat_map(|c| c.join().unwrap()).collect();
        assert_eq!(all.len() as u64, total, "every value out exactly once");
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len() as u64, total, "no value out twice");
    }

    #[test]
    fn one_producer_three_consumers() {
        stress(1, 3, 200_000);
    }

    #[test]
    fn many_producers_many_consumers() {
        stress(3, 3, 100_000);
    }

    /// Values are copied out exactly as they went in, whatever their size.
    #[test]
    fn carries_structs() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Window {
            first: u32,
            last: u32,
            commit: u32,
        }
        static Q: Queue<Window, 2> = Queue::new();
        let w = Window {
            first: 10,
            last: 30,
            commit: 20,
        };
        Q.push(w).unwrap();
        assert_eq!(Q.pop(), Some(w));
    }

    // TODO(test, P2): run `stress` on an ARM machine in CI. x86 orders memory
    // strongly enough to hide a missing Acquire or Release, and CI is x86, so
    // there these tests can't catch the bug they look for. (On the Mac, which is
    // ARM, they can.) The same goes for stream::Channel and pool::Pool. The
    // `loom` crate goes further: it tries every ordering the memory model allows.
}
