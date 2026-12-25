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
//!    window numbers with a single number, `Front::complete`. (If they are out of step,
//!    with one for all those that began at the same time.)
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
//! which is the one with the lowest number, and of those with the same number, the one
//! whose qubit began first. That often leaves several, because all qubits' windows fall
//! due together, unless KRUST_STAGGER keeps them out of step. Then a core prefers the qubits that it would have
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
use crate::moving::Baton;
use crate::options::urgent;
use crate::rounds::{OnTime, Run, Tally, MAX_FEEDS};
use crate::sim::Scratch;
use crate::times::Times;
use crate::window::decode_window;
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

/// How far the rounds have come, for the qubits that began at the same time.
#[derive(Clone, Copy, Default)]
struct Front {
    /// How many rounds after qubit 0 that was.
    offset: u64,
    /// All rounds are in for every window before this one, and for this one when the
    /// batch's round `awaited` is.
    complete: u64,
    awaited: u64,
}

/// Choose a window: of the qubits in `order`, one whose next window, `w`, waits for a
/// core and has all its rounds. The one that `goes_first`, and then the one with the
/// lowest `w`, and then of the first front. `front[q]` says which one qubit `q` is
/// behind. Returns the qubit and `w`. Between equals, the first in `order` wins.
fn pick(
    batons: &[Baton],
    order: &[usize],
    front: &[usize],
    fronts: &[Front],
    goes_first: impl Fn(usize, u64) -> bool,
) -> Option<(usize, u64)> {
    let mut best = None;
    let mut best_rank = (true, u64::MAX, 0); // (can wait, w, front): lower goes first
    for &q in order {
        let Some(w) = batons[q].waiting() else {
            continue;
        };
        if w >= fronts[front[q]].complete {
            continue;
        }
        let rank = (!goes_first(q, w), w, front[q]);
        if best.is_none() || rank < best_rank {
            (best, best_rank) = (Some((q, w)), rank);
        }
    }
    best
}

/// A decoder core's side of the run, in place of `rounds::decode_feeds`, with the same
/// producer. Core `core` (counting from 0) of `run.cores` decodes windows of any qubit
/// until the producer says stop. Reset the batons first.
///
/// It measures what `decode_feeds` does. But `Times::decode` includes taking the qubit
/// over from another core, and handing it on.
#[allow(clippy::too_many_arguments)]
pub fn decode_shared<F: FnMut() -> u64, I: FnMut(), C: FnMut() -> Counts>(
    run: Run,
    batons: &[Baton],
    core: usize,
    urgent_first: bool,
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

    // Which qubits began together. In step, that's all of them, and one front.
    let mut fronts = [Front::default(); MAX_FEEDS];
    let mut front = [0; MAX_FEEDS];
    let mut n_fronts = 1; // qubit 0's is there: offset 0
    for (q, front) in front[..feeds.len()].iter_mut().enumerate() {
        if run.offset(q) != fronts[n_fronts - 1].offset {
            fronts[n_fronts].offset = run.offset(q);
            n_fronts += 1;
        }
        *front = n_fronts - 1;
    }
    let fronts = &mut fronts[..n_fronts];

    let mut tally = Tally::default();
    // Windows are counted for each qubit, from the start of the run. Those of the
    // current batch are first..end.
    let mut end = 0;
    let mut batches = 0;
    let mut run_start = 0;
    while let Some(batch) = clock.next_batch(batches, &mut idle) {
        batches += 1;
        if batches == 1 {
            run_start = batch.start;
        }
        let first = end;
        end += batch.shots as u64 * per_shot;
        // The shot of window `w`, counted from the start of the batch, which of its
        // windows it is, and the round it has to wait for (counted from the qubit's
        // first).
        let shot = |w: u64| ((w - first) / per_shot) as usize;
        let place = |w: u64| ((w - first) % per_shot) as usize;
        let last_round = |w: u64| (shot(w) * n_rounds + windows.last_round(place(w))) as u64;
        // Whether it's part of an urgent shot. A replay's shots are always the same.
        let shots_before = match run.replay {
            None => first / per_shot,
            Some(_) => 0,
        };
        let is_urgent = |q, w| urgent(q, shots_before + shot(w) as u64);
        let goes_first = |q, w| urgent_first && is_urgent(q, w);

        for f in &mut *fronts {
            f.complete = first;
            f.awaited = f.offset + last_round(first);
        }
        let mut before = None;
        let mut timeline = OnTime::default();
        // For `Tally::waited`: did this core have nothing to do before the window? For
        // windows that fall due together, before the first of them.
        let mut idled = true;
        let (mut group, mut group_waited) = (u64::MAX, false);
        loop {
            let ready = clock.ready();
            for f in &mut *fronts {
                while f.complete < end && ready > f.awaited {
                    f.complete += 1;
                    if f.complete < end {
                        f.awaited = f.offset + last_round(f.complete);
                    }
                }
            }
            let Some((q, w)) = pick(batons, order, &front, fronts, goes_first) else {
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
            let round = fronts[front[q]].offset + last_round(w);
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
            times.latency.record(t1 - due);
            times.on_time.record(would_be);
            times.decode.record(t1 - t0);
            let since = due - run_start;
            run.compare(times, (q, s, k), batches == 1, since, t1 - due, would_be);
            tally.windows += 1;
            tally.waited += group_waited as u64;
            if k as u64 + 1 == per_shot {
                tally.fails += (flipped != feed.truth(s)) as u64;
                if is_urgent(q, w) {
                    times.reaction.record(would_be);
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
    use crate::dem::Dem;
    use crate::hist::Histogram;
    use crate::rounds::tests::simulated;
    use crate::rounds::{decode_feeds, feed_seed, produce, Batches, Clock, Feed};
    use crate::window::tests::{repetition, windowed_seed, windows};
    use crate::window::Windows;
    use std::string::String;
    use std::time::Instant;
    use std::vec::Vec;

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
    ) -> (Vec<Tally>, Times) {
        let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        let run = Run::new(dem, ws, &feeds, &clock, cores);
        run_as(run, present, urgent_first, n, seed, warmup, period)
    }

    /// Any run.
    fn run_as(
        run: Run,
        present: usize,
        urgent_first: bool,
        n: u64,
        seed: u64,
        warmup: u64,
        period: u64,
    ) -> (Vec<Tally>, Times) {
        let batons: Vec<Baton> = run.feeds.iter().map(|_| Baton::new()).collect();
        batons.iter().for_each(Baton::reset);
        run.clock.prepare();
        let t0 = Instant::now();
        let now = || t0.elapsed().as_nanos() as u64;
        std::thread::scope(|scope| {
            let decoders: Vec<_> = (0..present)
                .map(|core| {
                    let batons = &batons;
                    scope.spawn(move || {
                        let mut times = Times::new();
                        let mut readings = 0; // a counter that counts its readings
                        let tally = decode_shared(
                            run,
                            batons,
                            core,
                            urgent_first,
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
            let all = Run {
                cores: present,
                ..run
            };
            produce(all, n, seed, warmup, period, &mut Scratch::boxed(), now);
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
                let (tallies, f) = run(&dem, &ws, sizes, urgent_first, n, 1, 50, period);
                let fails: u64 = tallies.iter().map(|t| t.fails).sum();
                let expected: u64 = alone[..qubits].iter().sum();
                assert_eq!(fails, expected, "{qubits} qubits on {cores} cores");
                let all = qubits as u64 * n * ws.n_windows() as u64;
                assert_eq!(tallies.iter().map(|t| t.windows).sum::<u64>(), all);
                for h in [&f.latency, &f.on_time, &f.decode] {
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
        let (tallies, _) = run(&dem, &ws, (1, 2, 2), false, n, 1, 0, 400);
        let alone = |q| windowed_seed(&dem, 5, 5, n, feed_seed(1, q));
        assert_eq!(tallies[0].fails, alone(0) + alone(1));
        assert_eq!(tallies[0].windows, 2 * n * ws.n_windows() as u64);
        assert_eq!(tallies[0].counts, Counts([1; 7]), "one batch, counted once");
    }

    /// `reaction` has the last window of each urgent shot that counts, no more and no
    /// fewer, over several batches, whether or not they go first.
    #[test]
    fn urgent_shots_are_timed_apart() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let (n, warmup, qubits) = (20_000, 100, 3);
        let (feeds, clock) = ([], Clock::new());
        let Batches { room, warm } = Run::new(&dem, &ws, &feeds, &clock, 1).batches(warmup);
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
            let (_, f) = run(&dem, &ws, (2, 2, qubits), urgent_first, n, 1, warmup, 100);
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
        let pick = |order: &[usize], complete| {
            let front = Front {
                complete,
                ..Front::default()
            };
            pick(&b, order, &[0; 5], &[front], |_, _| false)
        };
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
        let pick = |complete, urgent_first| {
            let front = Front {
                complete,
                ..Front::default()
            };
            let goes_first = |q, w| urgent_first && urgent(q, w / 3);
            pick(&b, &[0, 1, 2, 3], &[0; 4], &[front], goes_first)
        };
        assert_eq!(pick(w + 9, true), Some((1, w + 1)));
        assert_eq!(pick(w + 9, false), Some((0, w)));
        // but not before its rounds are in; then it's as without
        assert_eq!(pick(w + 1, true), Some((0, w)));
    }
    /// Out of step, windows of the same number fall due one after the other, and that's
    /// the order they are taken in.
    #[test]
    fn of_the_same_number_the_first_due_goes_first() {
        let b = batons(&[Some(4), Some(4), Some(5), Some(4)]);
        let front = [0, 1, 1, 2]; // qubit 0 began first, then 1 and 2, then 3
        let pick = |order: &[usize], complete: [u64; 3]| {
            let fronts = complete.map(|complete| Front {
                complete,
                ..Front::default()
            });
            pick(&b, order, &front, &fronts, |_, _| false)
        };
        assert_eq!(pick(&[3, 2, 1, 0], [6, 6, 6]), Some((0, 4)));
        assert_eq!(pick(&[3, 2, 1], [6, 6, 6]), Some((1, 4)));
        assert_eq!(pick(&[2, 3], [6, 6, 6]), Some((3, 4)), "the older window");
        // each has to wait for its own rounds
        assert_eq!(pick(&[0, 1, 2, 3], [4, 5, 4]), Some((1, 4)));
        assert_eq!(pick(&[0, 1, 2, 3], [4, 4, 5]), Some((3, 4)));
        assert_eq!(pick(&[0, 1, 2, 3], [4, 4, 4]), None);
    }

    /// Out of step, and in a replay: the same answers as with a core each.
    #[test]
    fn staggered_and_replayed() {
        let dem = repetition(5, 29, 0.03);
        for (commit, buffer) in [(5, 5), (7, 4)] {
            let ws = windows(&dem, commit, buffer);
            let n = 3_000;
            let alone: Vec<u64> = (0..7)
                .map(|q| windowed_seed(&dem, commit, buffer, n, feed_seed(1, q)))
                .collect();
            for (cores, qubits, period, urgent_first) in [
                (1, 4, 1, false),
                (3, 6, 400, true),
                (3, 7, 50, false),
                (2, 5, 50, true),
            ] {
                let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
                let clock = Clock::new();
                let run = Run {
                    stagger: true,
                    ..Run::new(&dem, &ws, &feeds, &clock, cores)
                };
                let want: u64 = alone[..qubits].iter().sum();
                let (tallies, t) = run_as(run, cores, urgent_first, n, 1, 50, period);
                assert_eq!(tallies.iter().map(|t| t.fails).sum::<u64>(), want);
                assert_eq!(t.excess.count(), 0);
                let urgent_shots = t.reaction.count();

                // A replay of what fits in a batch, three times. The same shots are
                // urgent each time.
                let run = Run {
                    replay: Some(1_000_000),
                    ..run
                };
                let b = run.batches(50);
                let once = (b.room - b.warm) as u64;
                let (first, t1) = run_as(run, cores, urgent_first, once, 1, 50, period);
                let (tallies, t3) = run_as(run, cores, urgent_first, 3 * once, 1, 50, period);
                let fails = |t: &[Tally]| t.iter().map(|t| t.fails).sum::<u64>();
                assert!(fails(&first) > 0 && urgent_shots > 0);
                assert_eq!(fails(&tallies), 3 * fails(&first));
                assert_eq!(t3.reaction.count(), 3 * t1.reaction.count());
                assert_eq!(t3.latency.count(), 3 * t1.latency.count());
                assert_eq!(t3.excess.count(), 2 * t1.latency.count());
                assert_eq!(t1.excess.count(), 0);
            }
        }
    }

    /// With nothing left to chance (see `simulated`), a pool of one core does exactly
    /// what a core with qubits of its own does, in step or not, held up or not.
    #[test]
    fn a_pool_of_one_is_a_pinned_core() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let feeds: Vec<Feed> = (0..3).map(|_| Feed::new()).collect();
        let clock = Clock::new();
        for stagger in [false, true] {
            for held in [(0, 0), (3411, 100)] {
                let run = Run {
                    stagger,
                    replay: Some(20),
                    ..Run::new(&dem, &ws, &feeds, &clock, 1)
                };
                let results = [false, true].map(|shared| {
                    simulated(run, &[7; 5], 2, 10, held, |run, times, now, idle| {
                        let s = &mut Scratch::boxed();
                        let count = || Counts::ZERO;
                        if !shared {
                            return decode_feeds(run, 0, s, times, now, idle, count);
                        }
                        let batons = [const { Baton::new() }; 3];
                        batons.iter().for_each(Baton::reset);
                        decode_shared(run, &batons, 0, false, s, times, now, idle, count)
                    })
                });
                let [(a, x), (b, y)] = &results;
                assert_eq!(a, b);
                assert_eq!(a.windows, 3 * 5 * 5 * 3);
                assert_eq!(x.stalls.list(), y.stalls.list());
                assert_eq!(x.stalls.list().len(), (held.1 > 0) as usize);
                for (x, y) in [
                    (&x.latency, &y.latency),
                    (&x.on_time, &y.on_time),
                    (&x.decode, &y.decode),
                    (&x.excess, &y.excess),
                ] {
                    let print = |h: &Histogram| {
                        let mut text = String::new();
                        h.dump(&mut text, "all", 1).unwrap();
                        text
                    };
                    assert_eq!(print(x), print(y));
                }
            }
        }
    }
}
