//! The decoding experiment shared by krust's `decode` command and the
//! Linux bench: sample errors, decode with union-find, check for a logical
//! failure, and time each decode.
//!
//! Everything except the clock lives here, so both platforms run identical
//! code: same arguments => same errors, same corrections, same failure
//! count. Only the latency histogram can differ, and that difference is
//! what the experiment measures.

use crate::hist::Histogram;
use crate::rng::XorShift64;
use crate::rounds::{Shot, MAX_PER_CORE};
use crate::stream::MAX_DEFECTS;
use crate::{decode, defects, flip, words, DecodingGraph, Workspace};

/// Largest graph: 32768 edges (one per fault mechanism; in code-capacity
/// graphs, one per qubit). Covers the repetition code up to d = 32768, the
/// rotated surface code up to d = 181, circuit-level noise over 43 rounds at
/// d = 11, and space-time windows such as
/// d = 13 circuit-level noise over 26 rounds. Eight times as many if `LARGE`.
pub const MAX_QUBITS: usize = if crate::LARGE { 262144 } else { 32768 };
/// Vertices: the repetition code has d + 1, the surface code (d^2 + 3) / 2.
pub const MAX_VERTICES: usize = MAX_QUBITS + 2;
/// Enough for any graph within those limits.
pub type LargestWorkspace = Workspace<{ MAX_VERTICES }, { MAX_QUBITS + 1 }>;
pub(crate) const QUBIT_WORDS: usize = MAX_QUBITS.div_ceil(64);
pub(crate) const VERTEX_WORDS: usize = MAX_VERTICES.div_ceil(64);

/// All memory one run needs (~1.6 MB): the graph, the decoder's workspace
/// and the per-shot buffers. Too big for krust's 16 KB stacks, so the
/// caller provides it: krust keeps one in a static, the bench on the heap.
///
/// `Scratch::init_at` relies on every field (here and in `Workspace`) being
/// valid as zero bytes, except the ones it writes explicitly. A new field
/// whose starting value isn't zero bytes (an Option, an enum, a non-zero
/// sentinel) needs its own line there.
pub struct Scratch {
    pub(crate) edges: [[u32; 2]; MAX_QUBITS],
    pub(crate) logical: [u32; MAX_QUBITS],
    pub(crate) inc_start: [u32; MAX_VERTICES + 1], // incidence lists, see
    pub(crate) inc: [u32; 2 * MAX_QUBITS],         // DecodingGraph::with_incidence
    pub(crate) ws: LargestWorkspace,
    pub(crate) errors: [u64; QUBIT_WORDS],
    pub(crate) syndrome: [u64; VERTEX_WORDS],
    pub(crate) correction: [u64; QUBIT_WORDS],
    pub(crate) defects: [u32; MAX_VERTICES],
    pub(crate) shots: [Shot; MAX_PER_CORE], // one for each qubit of a decoder core
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            edges: [[0; 2]; MAX_QUBITS],
            logical: [0; MAX_QUBITS],
            inc_start: [0; MAX_VERTICES + 1],
            inc: [0; 2 * MAX_QUBITS],
            ws: Workspace::new(),
            errors: [0; QUBIT_WORDS],
            syndrome: [0; VERTEX_WORDS],
            correction: [0; QUBIT_WORDS],
            defects: [0; MAX_VERTICES],
            shots: [const { Shot::EMPTY }; MAX_PER_CORE],
        }
    }
}

impl Scratch {
    /// Initialize a `Scratch` in place at `p`, equal to `Scratch::new()`,
    /// without building it on the stack first (it's far bigger than krust's
    /// 16 KB stacks). krust uses this to put each decoder core's scratch in
    /// its cache-colored arena.
    ///
    /// # Safety
    /// `p` must be valid for writes of `size_of::<Scratch>()` bytes, suitably
    /// aligned, and not used by anything else for the returned lifetime.
    pub unsafe fn init_at<'a>(p: *mut Scratch) -> &'a mut Scratch {
        core::ptr::write_bytes(p, 0, 1);
        Workspace::init_at(core::ptr::addr_of_mut!((*p).ws));
        &mut *p
    }
}

#[cfg(test)]
impl Scratch {
    /// A `Scratch` on the heap, built in place, for the tests (the bench has
    /// its own copy). `Box::new(Scratch::new())` may build it on the stack
    /// first, and at over a megabyte that overflows a test thread's stack.
    pub(crate) fn boxed() -> std::boxed::Box<Scratch> {
        let layout = std::alloc::Layout::new::<Scratch>();
        // Safety: freshly allocated memory of Scratch's size and alignment,
        // initialized by init_at before the Box takes ownership of it.
        unsafe {
            let p = std::alloc::alloc(layout) as *mut Scratch;
            if p.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            Scratch::init_at(p);
            std::boxed::Box::from_raw(p)
        }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Repetition code, d in 2..=32768.
    Repetition,
    /// Rotated surface code, code capacity, odd d in 3..=181.
    Surface,
}

impl Code {
    pub fn parse(s: &str) -> Option<Code> {
        match s {
            "rep" => Some(Code::Repetition),
            "surf" => Some(Code::Surface),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Code::Repetition => "repetition",
            Code::Surface => "rotated surface",
        }
    }

    /// Whether distance d is supported for this code.
    pub fn valid(self, d: usize) -> bool {
        match self {
            Code::Repetition => (2..=MAX_QUBITS).contains(&d),
            Code::Surface => d % 2 == 1 && d >= 3 && d * d <= MAX_QUBITS,
        }
    }

    /// The largest supported distance (for usage messages).
    pub fn max_d(self) -> usize {
        (2..=MAX_QUBITS).rev().find(|&d| self.valid(d)).unwrap_or(0)
    }

    /// Whether `stream` and `mstream` can do distance d: a shot in flight must
    /// have room for its defects even if every check fires.
    pub fn can_stream(self, d: usize) -> bool {
        let checks = |d: usize| match self {
            Code::Repetition => d - 1,
            Code::Surface => (d * d - 1) / 2,
        };
        self.valid(d) && checks(d) <= MAX_DEFECTS
    }

    /// The largest distance that `can_stream`.
    pub fn max_stream_d(self) -> usize {
        (2..=self.max_d())
            .rev()
            .find(|&d| self.can_stream(d))
            .unwrap_or(0)
    }
}

/// Untimed shots run before the timed ones, unless the caller asks for a
/// different number.
pub const DEFAULT_WARMUP: u64 = 1000;

/// Run `n` shots of `code` at distance `d`. Each qubit flips independently
/// with probability `p_ppm` parts per million; every shot is decoded with
/// union-find, and the duration of each `decode` call, measured with
/// `now`, is recorded in `hist`. Returns the number of logical failures.
///
/// First, `warmup` shots run exactly the same way but are neither timed
/// into `hist` nor counted. They bring the code and data the decoder uses
/// into the state they'd be in on a decoder that has been running for a
/// while: caches and branch predictors on hardware, translated code under
/// QEMU, mapped pages under Linux. Otherwise the first timed shots pay
/// those one-time costs, and the tail of the histogram measures start-up
/// rather than steady state. Warm-up errors come from a separate random
/// stream, so the timed shots, and the failure count, don't depend on
/// `warmup`.
///
/// `now` should read a free-running counter (krust and the Linux bench
/// both use the ARM generic timer, CNTVCT_EL0).
#[allow(clippy::too_many_arguments)]
pub fn run<F: FnMut() -> u64>(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    scratch: &mut Scratch,
    hist: &mut Histogram,
    mut now: F,
) -> u64 {
    assert!(code.valid(d), "distance out of range for this code");
    let Scratch {
        edges,
        logical,
        inc_start,
        inc,
        ws,
        errors,
        syndrome,
        correction,
        defects: dl,
        ..
    } = scratch;
    let g = graph(code, d, edges, logical, inc_start, inc);
    let errors = &mut errors[..words(g.n_qubits())];
    let correction = &mut correction[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(g.n_vertices())];

    // One shot: returns (logical failure?, decode time in ticks).
    let mut shot = |rng: &mut XorShift64| -> (bool, u64) {
        // 1. sample
        sample(&g, p_ppm, rng, errors);

        // 2. syndrome bitset -> defect list
        g.syndrome(errors, syndrome);
        let k = defects(syndrome, g.n_checks(), dl);

        // 3. decode, timed
        let t0 = now();
        decode(&g, ws, &dl[..k], correction);
        let t1 = now();

        // 4. did error + correction flip the logical?
        (g.logical_flipped(errors, correction), t1 - t0)
    };

    let mut warm_rng = XorShift64::new(warmup_seed(seed));
    for _ in 0..warmup {
        shot(&mut warm_rng);
    }

    let mut rng = XorShift64::new(seed);
    let mut fails = 0;
    for _ in 0..n {
        let (failed, ticks) = shot(&mut rng);
        hist.record(ticks);
        fails += failed as u64;
    }
    fails
}

/// The decoding graph for `code` at distance `d`, built in the given
/// scratch arrays, with its incidence lists.
pub(crate) fn graph<'a>(
    code: Code,
    d: usize,
    edges: &'a mut [[u32; 2]; MAX_QUBITS],
    logical: &'a mut [u32; MAX_QUBITS],
    inc_start: &'a mut [u32; MAX_VERTICES + 1],
    inc: &'a mut [u32; 2 * MAX_QUBITS],
) -> DecodingGraph<'a> {
    let g = match code {
        Code::Repetition => DecodingGraph::repetition(d, &mut edges[..d], &mut logical[..1]),
        Code::Surface => DecodingGraph::rotated_surface(d, &mut edges[..d * d], &mut logical[..d]),
    };
    let (nv, ne) = (g.n_vertices(), g.n_qubits());
    g.with_incidence(&mut inc_start[..nv + 1], &mut inc[..2 * ne])
}

/// One shot's errors: each qubit flips independently with probability
/// `p_ppm` parts per million. Integer math only (krust is a softfloat
/// target).
pub(crate) fn sample(g: &DecodingGraph, p_ppm: u64, rng: &mut XorShift64, errors: &mut [u64]) {
    errors.fill(0);
    for q in 0..g.n_qubits() {
        if rng.next_u64() % 1_000_000 < p_ppm {
            flip(errors, q);
        }
    }
}

/// Seed for the warm-up stream: derived from `seed` but far from it in
/// the generator's sequence, and never 0 (XorShift64 rejects 0).
pub(crate) fn warmup_seed(seed: u64) -> u64 {
    (seed ^ 0x9E37_79B9_7F4A_7C15).rotate_left(29) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_simple(code: Code, d: usize, p: u64, n: u64, seed: u64) -> (u64, Histogram) {
        let mut s = Scratch::boxed();
        let mut h = Histogram::new();
        let mut t = 0u64;
        let fails = run(code, d, p, n, seed, DEFAULT_WARMUP, &mut s, &mut h, || {
            t += 1;
            t
        });
        (fails, h)
    }

    /// Golden values, confirmed on krust (bare metal, QEMU) and on Linux
    /// in QEMU on 2026-12-14. If these change, krust and every earlier run
    /// stop being comparable.
    #[test]
    fn golden_failure_counts() {
        assert_eq!(run_simple(Code::Repetition, 3, 100_000, 100_000, 1).0, 2730);
        let (fails, h) = run_simple(Code::Surface, 5, 80_000, 100_000, 1);
        assert_eq!(fails, 9874);
        assert_eq!(h.count(), 100_000);
    }

    /// A Scratch initialized in place behaves exactly like Scratch::new().
    #[test]
    fn init_at_matches_new() {
        let layout = std::alloc::Layout::new::<Scratch>();
        // Fill the memory with garbage first, so init_at has to do its job.
        let p = unsafe { std::alloc::alloc(layout) } as *mut Scratch;
        assert!(!p.is_null());
        unsafe { core::ptr::write_bytes(p as *mut u8, 0xA5, layout.size()) };
        let s = unsafe { Scratch::init_at(p) };
        let mut h = Histogram::new();
        let mut t = 0u64;
        let fails = run(
            Code::Surface,
            5,
            80_000,
            20_000,
            1,
            DEFAULT_WARMUP,
            s,
            &mut h,
            || {
                t += 1;
                t
            },
        );
        assert_eq!(fails, run_simple(Code::Surface, 5, 80_000, 20_000, 1).0);
        unsafe { std::alloc::dealloc(p as *mut u8, layout) };
    }

    /// Warm-up shots are invisible in the results: any amount of warm-up
    /// gives the same failure count and the same number of samples. (This
    /// also checks that decode leaves no state behind between shots.)
    #[test]
    fn warmup_does_not_change_results() {
        for warmup in [0, 1, 1000] {
            let mut s = Scratch::boxed();
            let mut h = Histogram::new();
            let mut t = 0u64;
            let fails = run(
                Code::Surface,
                5,
                80_000,
                20_000,
                1,
                warmup,
                &mut s,
                &mut h,
                || {
                    t += 1;
                    t
                },
            );
            assert_eq!(
                (fails, h.count()),
                (run_simple(Code::Surface, 5, 80_000, 20_000, 1).0, 20_000)
            );
        }
        assert_ne!(warmup_seed(1), 1);
        assert_ne!(warmup_seed(0x9E37_79B9_7F4A_7C15), 0);
    }

    /// The largest graphs work, and behave like codes should: below
    /// threshold, bigger is better.
    #[test]
    fn large_distances() {
        let (f31, _) = run_simple(Code::Surface, 31, 30_000, 300, 3);
        let (f11, _) = run_simple(Code::Surface, 11, 30_000, 300, 3);
        assert!(f31 <= f11, "d=31: {f31}, d=11: {f11}");
        run_simple(Code::Repetition, 1024, 200_000, 50, 9);
    }

    #[test]
    fn code_parse_and_ranges() {
        assert_eq!(Code::parse("rep"), Some(Code::Repetition));
        assert_eq!(Code::parse("surf"), Some(Code::Surface));
        assert_eq!(Code::parse("toric"), None);
        assert!(Code::Repetition.valid(MAX_QUBITS) && !Code::Repetition.valid(MAX_QUBITS + 1));
        let most = if crate::LARGE { 511 } else { 181 };
        assert!(Code::Surface.valid(most) && !Code::Surface.valid(most + 2));
        assert!(!Code::Surface.valid(4));
        assert_eq!(Code::Repetition.max_d(), MAX_QUBITS);
        assert_eq!(Code::Surface.max_d(), most);
    }

    // TODO(test, P2): the limits went up to d = 181 (surface) and d = 32768
    // (repetition), but the tests stop at 31 and 1024. The larger ones run
    // (up to 127 and 16384 tried by hand, Dec 22); pin a golden count for each, at an error rate
    // high enough that some shots fail.
    //
    // TODO(test, P2): large_distances compares 0 failures with 1, so one shot
    // decides it. Use more shots nearer the threshold, and check both sides of
    // it: well below, d = 11 fails less often than d = 5; well above, more often.
    //
    // TODO(test, P2): check that `sample` flips each qubit at the rate it was
    // asked for (say 5% over 100,000 draws, within a few standard deviations).
    // Nothing would notice if every error rate in the paper were off by 10%.
}
