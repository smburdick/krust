//! A pool of decoder cores: any free core decodes the next window, whichever
//! logical qubit it belongs to.
//!
//! `rounds` gives every core its own qubits. If one of them has an unlucky window,
//! full of errors, the core's other qubits wait, even while the next core has nothing
//! to do. Here that core helps out.
//!
//! ```text
//!              pinned                              shared
//!   core 1  [ q0 slow........ ][ q3 ]    [ q0 slow........ ]
//!   core 2  [ q1 ][ q4 ]                 [ q1 ][ q4 ][ q3 ]
//!   core 3  [ q2 ][ q5 ]                 [ q2 ][ q5 ]
//! ```
//!
//! What it can't do is speed up q0: a qubit's windows depend on each other, so only
//! one core at a time can work on them.
//!
//! # Without a scheduler
//!
//! No core tells the others what to do. Each looks for itself, when it has nothing
//! else to do, at all the qubits' batons (see moving.rs), which say whose turn it is:
//!
//! 1. Which qubits have a window that waits for a core? The baton says so. And is
//!    its last round in? All qubits share a clock, so that comes down to comparing
//!    window numbers with a single number, `complete`.
//! 2. Of those, choose one (`pick`, below).
//! 3. Claim it. If another core was faster, start again.
//! 4. Take over what the last window left, decode, leave the rest for the next one,
//!    and pass the baton on.
//!
//! There is no lock, and no queue that every core would have to go through. A core
//! that Linux stops in the middle of a window holds up that qubit, and no other.
//!
//! # Which window
//!
//! The one that has been due the longest (*earliest deadline first*, as in rounds.rs),
//! which is the one with the lowest number. That often leaves several, because all
//! qubits' windows fall due together. Then a core prefers the qubits that it would have
//! if they were pinned: they are likely to be in its cache still, and the cores don't
//! all go for the same one. So as long as nobody is slow, shared is pinned.
//!
//! # Urgent shots
//!
//! Most corrections can wait a little: they are only noted down. But now and then a
//! logical gate depends on a measurement, and until its last correction is in, that
//! part of the computation stands still. One shot in eight plays that part here (see
//! `options::urgent`). With `urgent_first`, its windows go before all others: all of
//! them, not only the last, since the last has to wait for the ones before it.
//!
//! This is no more than a place at the front of the queue. A window that a core has
//! started on is finished first, urgent or not, and so is the shot that the qubit
//! itself was still at.
//!
//! Either way, `reaction` gets the latency of each urgent shot's last window. That is
//! how long the gate would have waited.

use crate::counters::Counts;
use crate::dem::Dem;
use crate::hist::Histogram;
use crate::moving::Baton;
use crate::options::urgent;
use crate::rounds::{Clock, Feed, OnTime, Tally, MAX_FEEDS};
use crate::sim::Scratch;
use crate::window::{decode_window, Windows};
use crate::words;

/// The order in which core `core` of `cores` looks at `n` qubits: those that would be
/// its own if they were pinned, then those of the next core, and so on.
fn my_order(core: usize, cores: usize, n: usize) -> [usize; MAX_FEEDS] {
    let mut order = [0; MAX_FEEDS];
    let qubits = (0..cores).flat_map(|c| ((core + c) % cores..n).step_by(cores));
    for (place, q) in order.iter_mut().zip(qubits) {
        *place = q;
    }
    order
}

/// Choose a window: of the qubits in `order`, one whose next window, `w`, waits for a
/// core and is below `complete`. The one with the lowest `w`; and before that, if
/// `urgent_first`, one of an urgent shot (each has `per_shot` windows). Returns the
/// qubit and `w`. Between equals, the first in `order` wins.
fn pick(
    batons: &[Baton],
    order: &[usize],
    complete: u64,
    urgent_first: bool,
    per_shot: u64,
) -> Option<(usize, u64)> {
    let mut best = None;
    let mut best_rank = (true, u64::MAX); // (can wait, w): lower goes first
    for &q in order {
        let Some(w) = batons[q].waiting() else {
            continue;
        };
        if w >= complete {
            continue;
        }
        let rank = (urgent_first && !urgent(q, w / per_shot), w);
        if best.is_none() || rank < best_rank {
            (best, best_rank) = (Some((q, w)), rank);
        }
    }
    best
}

/// A decoder core's side of the run, in place of `rounds::decode_feeds`, with the same
/// producer. Core `core` (counting from 0) of `cores` decodes windows of any qubit
/// until the producer says stop. Reset the batons first.
///
/// The histograms are those of `decode_feeds`. But `decode_time` includes taking the
/// qubit over from another core, and handing it on.
#[allow(clippy::too_many_arguments)]
pub fn decode_shared<F: FnMut() -> u64, I: FnMut(), C: FnMut() -> Counts>(
    dem: &Dem,
    windows: &Windows,
    feeds: &[Feed],
    batons: &[Baton],
    core: usize,
    cores: usize,
    urgent_first: bool,
    clock: &Clock,
    scratch: &mut Scratch,
    latency: &mut Histogram,
    on_time: &mut Histogram,
    decode_time: &mut Histogram,
    reaction: &mut Histogram,
    mut now: F,
    mut idle: I,
    mut count: C,
) -> Tally {
    assert!(core < cores);
    assert!(batons.len() == feeds.len(), "a baton for each qubit");
    let order = &my_order(core, cores, feeds.len())[..feeds.len()];
    let n_words = words(dem.n_detectors());
    let n_rounds = windows.n_rounds();
    let per_shot = windows.n_windows() as u64;
    let Scratch {
        ws,
        syndrome,
        defects: dl,
        ..
    } = scratch;
    // Dark between windows: what's left goes into the baton.
    let syndrome = &mut syndrome[..n_words];
    syndrome.fill(0);

    let mut tally = Tally::default();
    // Windows are counted for each qubit, from the start of the run. Those of the
    // current batch are first..end.
    let mut end = 0;
    let mut batches = 0;
    while let Some(batch) = clock.next_batch(batches, &mut idle) {
        batches += 1;
        let first = end;
        end += batch.shots as u64 * per_shot;
        // The shot of window `w`, counted from the start of the batch, which of its
        // windows it is, and the round it has to wait for.
        let shot = |w: u64| ((w - first) / per_shot) as usize;
        let place = |w: u64| ((w - first) % per_shot) as usize;
        let last_round = |w: u64| (shot(w) * n_rounds + windows.last_round(place(w))) as u64;

        let mut complete = first; // every window before this one has all its rounds
        let mut awaited = last_round(first); // the round that completes this one
        let mut before = None;
        let mut timeline = OnTime::default();
        // For `Tally::waited`: did this core have nothing to do before the window? For
        // windows that fall due together, before the first of them.
        let mut idled = true;
        let (mut group, mut group_waited) = (u64::MAX, false);
        loop {
            while complete < end && clock.has(awaited) {
                complete += 1;
                if complete < end {
                    awaited = last_round(complete);
                }
            }
            let Some((q, w)) = pick(batons, order, complete, urgent_first, per_shot) else {
                if batons.iter().all(|b| b.handed_out(end)) {
                    break;
                }
                idled = true;
                idle();
                continue;
            };
            let (feed, baton) = (&feeds[q], &batons[q]);
            let t0 = now();
            if !baton.claim(w) {
                continue;
            }
            let (s, k) = (shot(w), place(w));
            let timed = s >= batch.warm;
            if timed && before.is_none() {
                before = Some(count());
            }

            let window = windows.window(k);
            // The detectors that the last window saw but didn't commit. A shot's
            // first window has no last one.
            let (left, taken) = match k {
                0 => (0..0, 0),
                _ => {
                    let last = windows.window(k - 1);
                    (last.commit_end()..last.end(), last.end())
                }
            };
            let mut flipped = baton.pick_up(left, syndrome) && k > 0;
            feed.take(s, n_words, taken..window.end(), syndrome);
            flipped ^= decode_window(&window, dem, ws, syndrome, dl);
            baton.leave(window.commit_end()..window.end(), syndrome, flipped);
            let t1 = now();

            // On the timeline where rounds are never late (see `OnTime`), the window
            // could begin once this core was free and the qubit's last window done.
            let round = last_round(w);
            let late = if idled { clock.lateness(round) } else { 0 };
            let due = batch.start + round * batch.period;
            timeline.not_before(baton.times());
            let would_be = timeline.latency(due, late, t1);
            baton.set_times(timeline.times());
            baton.pass(w); // from here on, another core may have the qubit
            debug_assert!(syndrome.iter().all(|&x| x == 0), "something stayed behind");

            if group != due {
                (group, group_waited) = (due, !idled);
            }
            idled = false;
            if !timed {
                continue;
            }
            latency.record(t1 - due);
            on_time.record(would_be);
            decode_time.record(t1 - t0);
            tally.windows += 1;
            tally.waited += group_waited as u64;
            if k as u64 + 1 == per_shot {
                tally.fails += (flipped != feed.truth(s)) as u64;
                if urgent(q, w / per_shot) {
                    reaction.record(would_be);
                }
            }
        }
        if let Some(before) = before {
            tally.counts.add_since(before, count());
        }
        clock.batch_done();
    }
    tally
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rounds::{feed_seed, produce, Batches};
    use crate::window::tests::{repetition, windowed_seed, windows};
    use std::time::Instant;
    use std::vec::Vec;

    struct Found {
        tallies: Vec<Tally>,
        latency: Histogram,
        on_time: Histogram,
        decode_time: Histogram,
        reaction: Histogram,
    }

    /// Run it for real, a thread per core. Of the pool's `cores`, only the first
    /// `present` show up.
    #[allow(clippy::too_many_arguments)]
    fn run(
        dem: &Dem,
        ws: &Windows,
        (present, cores, qubits): (usize, usize, usize),
        urgent_first: bool,
        n: u64,
        seed: u64,
        warmup: u64,
        period: u64,
    ) -> Found {
        let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
        let batons: Vec<Baton> = (0..qubits).map(|_| Baton::new()).collect();
        batons.iter().for_each(Baton::reset);
        let clock = Clock::new();
        clock.prepare();
        let t0 = Instant::now();
        let now = || t0.elapsed().as_nanos() as u64;
        std::thread::scope(|scope| {
            let decoders: Vec<_> = (0..present)
                .map(|core| {
                    let (clock, feeds, batons) = (&clock, &feeds, &batons);
                    scope.spawn(move || {
                        let mut hists = [const { Histogram::new() }; 4];
                        let [latency, on_time, decode_time, reaction] = &mut hists;
                        let mut readings = 0; // a counter that counts its readings
                        let tally = decode_shared(
                            dem,
                            ws,
                            feeds,
                            batons,
                            core,
                            cores,
                            urgent_first,
                            clock,
                            &mut Scratch::boxed(),
                            latency,
                            on_time,
                            decode_time,
                            reaction,
                            now,
                            std::thread::yield_now,
                            || {
                                readings += 1;
                                Counts([readings; 7])
                            },
                        );
                        (tally, hists)
                    })
                })
                .collect();
            let mut s = Scratch::boxed();
            produce(
                dem, ws, &feeds, present, &clock, n, seed, warmup, period, &mut s, now,
            );
            let mut all = [const { Histogram::new() }; 4];
            let mut tallies = Vec::new();
            for d in decoders {
                let (tally, hists) = d.join().unwrap();
                tallies.push(tally);
                for (sum, h) in all.iter_mut().zip(&hists) {
                    sum.merge(h);
                }
            }
            let [latency, on_time, decode_time, reaction] = all;
            Found {
                tallies,
                latency,
                on_time,
                decode_time,
                reaction,
            }
        })
    }

    /// Whoever decodes them, in whatever order, and even if the cores can't keep up:
    /// each window is decoded once, and as if its qubit had a core to itself.
    #[test]
    fn sharing_does_not_change_the_answers() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let n = 5_000;
        let alone: Vec<u64> = (0..7)
            .map(|q| windowed_seed(&dem, 5, 5, n, feed_seed(1, q)))
            .collect();
        for urgent_first in [false, true] {
            for (cores, qubits, period) in
                [(1, 1, 20), (2, 2, 1), (3, 6, 400), (2, 5, 1), (3, 7, 50)]
            {
                let sizes = (cores, cores, qubits);
                let f = run(&dem, &ws, sizes, urgent_first, n, 1, 50, period);
                let fails: u64 = f.tallies.iter().map(|t| t.fails).sum();
                let expected: u64 = alone[..qubits].iter().sum();
                assert_eq!(fails, expected, "{qubits} qubits on {cores} cores");
                let all = qubits as u64 * n * ws.n_windows() as u64;
                assert_eq!(f.tallies.iter().map(|t| t.windows).sum::<u64>(), all);
                for h in [&f.latency, &f.on_time, &f.decode_time] {
                    assert_eq!(h.count() as u64, all);
                }
                assert!(f.on_time.max() <= f.latency.max());
                assert!(f.on_time.percentile(50_000) <= f.latency.percentile(50_000));
            }
        }
    }

    /// Core 1 of 2 never turns up, and core 0 does its work too. Pinned, qubit 1 would
    /// wait forever.
    #[test]
    fn a_free_core_helps_out() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let n = 2_000;
        let f = run(&dem, &ws, (1, 2, 2), false, n, 1, 0, 400);
        let alone = |q| windowed_seed(&dem, 5, 5, n, feed_seed(1, q));
        assert_eq!(f.tallies[0].fails, alone(0) + alone(1));
        assert_eq!(f.tallies[0].windows, 2 * n * ws.n_windows() as u64);
        assert_eq!(
            f.tallies[0].counts,
            Counts([1; 7]),
            "one batch, counted once"
        );
    }

    /// `reaction` has the last window of each urgent shot that counts, no more and no
    /// fewer, over several batches, whether or not they go first.
    #[test]
    fn urgent_shots_are_timed_apart() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let (n, warmup, qubits) = (20_000, 100, 3);
        let Batches { room, warm } = Batches::new(dem.n_detectors(), warmup);
        let (mut expected, mut shot, mut left) = (0, 0, n as usize);
        while left > 0 {
            let recorded = left.min(room - warm);
            for s in shot + warm..shot + warm + recorded {
                expected += (0..qubits).filter(|&q| urgent(q, s as u64)).count();
            }
            shot += warm + recorded;
            left -= recorded;
        }
        assert!(shot > room, "must take more than one batch");
        for urgent_first in [false, true] {
            let f = run(&dem, &ws, (2, 2, qubits), urgent_first, n, 1, warmup, 100);
            assert_eq!(f.reaction.count() as usize, expected);
            assert!(f.reaction.max() <= f.on_time.max());
        }
    }

    #[test]
    fn a_core_looks_at_its_own_qubits_first() {
        assert_eq!(my_order(0, 3, 6)[..6], [0, 3, 1, 4, 2, 5]);
        assert_eq!(my_order(1, 3, 6)[..6], [1, 4, 2, 5, 0, 3]);
        assert_eq!(my_order(2, 3, 4)[..4], [2, 0, 3, 1]);
        assert_eq!(my_order(2, 3, 2)[..2], [0, 1], "none of its own");
        for (cores, n) in [(1, 12), (3, 12), (3, 7), (2, 1)] {
            for core in 0..cores {
                let mut order = my_order(core, cores, n)[..n].to_vec();
                order.sort();
                assert_eq!(order, (0..n).collect::<Vec<_>>(), "each once");
            }
        }
    }

    /// Batons whose qubits wait for these windows. None: a core is on it.
    fn batons(waiting: &[Option<u64>]) -> Vec<Baton> {
        waiting
            .iter()
            .map(|w| {
                let baton = Baton::new();
                match *w {
                    Some(0) => baton.reset(),
                    Some(w) => baton.pass(w - 1),
                    None => assert!(baton.claim(0)),
                }
                baton
            })
            .collect()
    }

    #[test]
    fn the_window_due_the_longest_goes_first() {
        let b = batons(&[Some(5), Some(4), None, Some(4), Some(9)]);
        let pick = |order: &[usize], complete| pick(&b, order, complete, false, 3);
        assert_eq!(pick(&[0, 1, 2, 3, 4], 10), Some((1, 4)));
        assert_eq!(
            pick(&[3, 0, 1, 4, 2], 10),
            Some((3, 4)),
            "its own, if equal"
        );
        assert_eq!(
            pick(&[4, 0, 2], 10),
            Some((0, 5)),
            "own ones don't go first"
        );
        assert_eq!(pick(&[0, 4], 5), None, "not complete yet");
        assert_eq!(pick(&[2], 10), None, "taken");
    }

    #[test]
    fn urgent_windows_go_first() {
        // A shot that is urgent for qubit 1 and for no other.
        let only_1 = |s: &u64| (0..4).all(|q| urgent(q, *s) == (q == 1));
        let s = (1..).find(only_1).unwrap();
        let w = 3 * s; // its first window, at three a shot
        let b = batons(&[Some(w), Some(w + 1), Some(w + 2), Some(w)]);
        let order = [0, 1, 2, 3];
        assert_eq!(pick(&b, &order, w + 9, true, 3), Some((1, w + 1)));
        assert_eq!(pick(&b, &order, w + 9, false, 3), Some((0, w)));
        // but not before its rounds are in; then it's as without
        assert_eq!(pick(&b, &order, w + 1, true, 3), Some((0, w)));
    }
}
