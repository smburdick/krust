//! The whole way from the text of a detector error model to a count of logical
//! failures, through the crate's public functions only, as krust and the bench use
//! them: parse, cut into windows, send rounds on a clock, decode on several
//! threads. The unit tests in src/ look at the parts.

use decoder::dem::{self, Dem, DemError};
use decoder::hist::Histogram;
use decoder::moving::{decode_moving, Baton};
use decoder::rounds::{decode_feeds, produce, Clock, Feed};
use decoder::shared::decode_shared;
use decoder::sim::Scratch;
use decoder::window::{self, Windows};
use std::alloc::{alloc, handle_alloc_error, Layout};
use std::time::Instant;

include!("../surface_dem.rs");

/// A `T` too big for the stack.
fn boxed<T>(init_at: impl FnOnce(*mut T)) -> Box<T> {
    let layout = Layout::new::<T>();
    // SAFETY: `p` has T's layout, and `init_at` makes it a valid T.
    unsafe {
        let p = alloc(layout) as *mut T;
        if p.is_null() {
            handle_alloc_error(layout);
        }
        init_at(p);
        Box::from_raw(p)
    }
}

fn scratch() -> Box<Scratch> {
    // SAFETY: `boxed` hands out memory for a Scratch
    boxed(|p| unsafe {
        Scratch::init_at(p);
    })
}

fn parse(text: &str) -> Result<Box<Dem>, DemError> {
    // SAFETY: as above
    let mut dem = boxed(|p| unsafe {
        Dem::init_at(p);
    });
    dem.parse(text).map(|()| dem)
}

fn cut(dem: &Dem, commit: usize, buffer: usize) -> Box<Windows> {
    // SAFETY: as above
    let mut windows = boxed(|p| unsafe {
        Windows::init_at(p);
    });
    windows.build(dem, commit, buffer).unwrap();
    windows
}

fn clock() -> impl Fn() -> u64 + Copy {
    let t0 = Instant::now();
    move || t0.elapsed().as_nanos() as u64
}

/// Logical failures of n shots, decoded window by window on this thread.
fn windowed(dem: &Dem, commit: usize, buffer: usize, n: u64) -> u64 {
    let windows = cut(dem, commit, buffer);
    let mut h = Histogram::new();
    let fails = window::run(dem, &windows, n, 1, 0, &mut scratch(), &mut h, clock());
    assert_eq!(h.count() as u64, n * windows.n_windows() as u64);
    fails
}

/// Logical failures on each of `cores` threads, which share out `qubits` qubits, with a
/// round every `period` ns.
fn streamed(dem: &Dem, w: &Windows, cores: usize, qubits: usize, n: u64, period: u64) -> Vec<u64> {
    let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
    let rounds = Clock::new();
    rounds.prepare();
    let now = clock();
    std::thread::scope(|s| {
        let decoders: Vec<_> = (0..cores)
            .map(|core| {
                let (feeds, rounds) = (&feeds, &rounds);
                s.spawn(move || {
                    let mut hists = [(); 3].map(|()| Histogram::new());
                    let [latency, on_time, decode] = &mut hists;
                    let tally = decode_feeds(
                        dem,
                        w,
                        feeds,
                        core,
                        cores,
                        rounds,
                        &mut scratch(),
                        latency,
                        on_time,
                        decode,
                        &mut Histogram::new(),
                        now,
                        std::thread::yield_now,
                        || decoder::counters::Counts::ZERO,
                    );
                    let mine = (core..qubits).step_by(cores).count();
                    let windows = (mine * w.n_windows()) as u64 * n;
                    assert_eq!(tally.windows, windows);
                    assert!(hists.iter().all(|h| h.count() as u64 == windows));
                    tally.fails
                })
            })
            .collect();
        produce(
            dem,
            w,
            &feeds,
            cores,
            &rounds,
            n,
            1,
            10,
            period,
            &mut scratch(),
            now,
        );
        decoders.into_iter().map(|d| d.join().unwrap()).collect()
    })
}

/// Logical failures of `cores` qubits that change threads at random.
fn moved(dem: &Dem, w: &Windows, cores: usize, n: u64, period: u64) -> u64 {
    let feeds: Vec<Feed> = (0..cores).map(|_| Feed::new()).collect();
    let batons: Vec<Baton> = (0..cores).map(|_| Baton::new()).collect();
    let rounds = Clock::new();
    rounds.prepare();
    let now = clock();
    std::thread::scope(|s| {
        let decoders: Vec<_> = (0..cores)
            .map(|core| {
                let (feeds, batons, rounds) = (&feeds, &batons, &rounds);
                s.spawn(move || {
                    let (mut stayed, mut moved) = (Histogram::new(), Histogram::new());
                    let idle = std::thread::yield_now;
                    let (s, seed) = (&mut scratch(), 1);
                    decode_moving(
                        dem,
                        w,
                        feeds,
                        batons,
                        core,
                        rounds,
                        seed,
                        s,
                        &mut stayed,
                        &mut moved,
                        now,
                        idle,
                    )
                    .fails
                })
            })
            .collect();
        produce(
            dem,
            w,
            &feeds,
            cores,
            &rounds,
            n,
            1,
            10,
            period,
            &mut scratch(),
            now,
        );
        decoders.into_iter().map(|d| d.join().unwrap()).sum()
    })
}

/// Logical failures of `qubits` qubits decoded by a pool of `cores` threads.
fn shared(
    dem: &Dem,
    w: &Windows,
    (cores, qubits): (usize, usize),
    urgent_first: bool,
    n: u64,
    period: u64,
) -> u64 {
    let feeds: Vec<Feed> = (0..qubits).map(|_| Feed::new()).collect();
    let batons: Vec<Baton> = (0..qubits).map(|_| Baton::new()).collect();
    let rounds = Clock::new();
    rounds.prepare();
    let now = clock();
    std::thread::scope(|s| {
        let decoders: Vec<_> = (0..cores)
            .map(|core| {
                let (feeds, batons, rounds) = (&feeds, &batons, &rounds);
                s.spawn(move || {
                    let mut hists = [(); 4].map(|()| Histogram::new());
                    let [latency, on_time, decode, reaction] = &mut hists;
                    decode_shared(
                        dem,
                        w,
                        feeds,
                        batons,
                        core,
                        cores,
                        urgent_first,
                        rounds,
                        &mut scratch(),
                        latency,
                        on_time,
                        decode,
                        reaction,
                        now,
                        std::thread::yield_now,
                        || decoder::counters::Counts::ZERO,
                    )
                    .fails
                })
            })
            .collect();
        let s = &mut scratch();
        produce(dem, w, &feeds, cores, &rounds, n, 1, 10, period, s, now);
        decoders.into_iter().map(|d| d.join().unwrap()).sum()
    })
}

/// Each logical qubit has its shots, and so its number of failures. Neither the
/// clock, nor how the qubits are shared out, nor moving them may change it.
#[test]
fn the_same_failures_however_it_is_run() {
    let dem = parse(&surface_dem(5, 24, 0.015)).unwrap();
    let w = cut(&dem, 5, 5);
    let n = 2_000;
    let alone = windowed(&dem, 5, 5, n);
    let mut each = streamed(&dem, &w, 3, 3, n, 2_000);
    assert_eq!(each[0], alone, "qubit 0 has the shots of window::run");
    each.extend(&streamed(&dem, &w, 6, 6, n, 2_000)[3..]);
    assert!(each.iter().all(|&f| f > 20), "nothing to compare: {each:?}");
    for (cores, qubits, period) in [
        (1, 1, 1),
        (1, 4, 1_000),
        (2, 4, 1),
        (3, 6, 1_000),
        (2, 6, 1),
        (3, 4, 1),
        (2, 5, 1_000),
    ] {
        let got = streamed(&dem, &w, cores, qubits, n, period);
        let want: Vec<u64> = (0..cores)
            .map(|c| (c..qubits).step_by(cores).map(|q| each[q]).sum())
            .collect();
        assert_eq!(got, want, "{qubits} qubits on {cores} threads, {period} ns");
    }
    for (cores, period) in [(2, 1), (3, 1_000), (4, 1)] {
        let want: u64 = each[..cores].iter().sum();
        assert_eq!(
            moved(&dem, &w, cores, n, period),
            want,
            "moving between {cores}"
        );
    }
    for (cores, qubits, period) in [(1, 3, 1), (2, 6, 1), (3, 6, 1_000), (3, 4, 1)] {
        let want: u64 = each[..qubits].iter().sum();
        for urgent_first in [false, true] {
            let sizes = (cores, qubits);
            let got = shared(&dem, &w, sizes, urgent_first, n, period);
            assert_eq!(got, want, "a pool of {cores} for {qubits}");
        }
    }
}

/// How far a window has to look: d rounds are as good as seeing everything, and
/// none is much worse.
#[test]
fn what_the_buffer_buys() {
    let dem = parse(&surface_dem(5, 29, 0.012)).unwrap();
    let n = 30_000;
    let mut h = Histogram::new();
    let all = dem::run(&dem, n, 1, 0, &mut scratch(), &mut h, clock());
    let [full, one, none] = [5, 1, 0].map(|b| windowed(&dem, 5, b, n));
    println!("everything at once {all}; buffers of 5, 1 and 0: {full}, {one}, {none}");
    assert!(all > 1_000 && full.abs_diff(all) < all / 20);
    assert!(full < one && one < none && none > all + all / 5);
}

/// As large as the tables allow, and larger: that must be an error, not a panic,
/// which would stop krust.
#[test]
fn the_largest_experiments() {
    let dem = parse(&surface_dem(21, 40, 0.002)).unwrap(); // 26881 edges of 32768
    assert_eq!(windowed(&dem, 21, 19, 20), 0);
    assert_eq!(windowed(&dem, 21, 0, 20), 0);
    match parse(&surface_dem(21, 60, 0.002)).err() {
        Some(DemError::TooLarge { what, .. }) => assert_eq!(what, "edges"),
        other => panic!("{other:?}"),
    }
}
