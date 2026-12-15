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
use crate::{decode, defects, flip, words, DecodingGraph, Workspace};

/// Largest graph: 1024 qubits (edges). Covers the repetition code up to
/// d = 1024 and the rotated surface code up to d = 31 (961 qubits).
pub const MAX_QUBITS: usize = 1024;
/// Vertices: the repetition code has d + 1, the surface code (d^2 + 3) / 2.
const MAX_VERTICES: usize = MAX_QUBITS + 2;
const QUBIT_WORDS: usize = MAX_QUBITS.div_ceil(64);
const VERTEX_WORDS: usize = MAX_VERTICES.div_ceil(64);

/// All memory one run needs (~60 KB): the graph, the decoder's workspace
/// and the per-shot buffers. Too big for krust's 16 KB stacks, so the
/// caller provides it: krust keeps one in a static, the bench on the heap.
pub struct Scratch {
    edges: [[u32; 2]; MAX_QUBITS],
    logical: [u32; 32],
    ws: Workspace<MAX_VERTICES, MAX_QUBITS>,
    errors: [u64; QUBIT_WORDS],
    syndrome: [u64; VERTEX_WORDS],
    correction: [u64; QUBIT_WORDS],
    defects: [u32; MAX_VERTICES],
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            edges: [[0; 2]; MAX_QUBITS],
            logical: [0; 32],
            ws: Workspace::new(),
            errors: [0; QUBIT_WORDS],
            syndrome: [0; VERTEX_WORDS],
            correction: [0; QUBIT_WORDS],
            defects: [0; MAX_VERTICES],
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
    /// Repetition code, d in 2..=1024.
    Repetition,
    /// Rotated surface code, code capacity, odd d in 3..=31.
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
        match self {
            Code::Repetition => MAX_QUBITS,
            Code::Surface => 31,
        }
    }
}

/// Run `n` shots of `code` at distance `d`. Each qubit flips independently
/// with probability `p_ppm` parts per million; every shot is decoded with
/// union-find, and the duration of each `decode` call, measured with
/// `now`, is recorded in `hist`. Returns the number of logical failures.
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
    scratch: &mut Scratch,
    hist: &mut Histogram,
    mut now: F,
) -> u64 {
    assert!(code.valid(d), "distance out of range for this code");
    let Scratch {
        edges,
        logical,
        ws,
        errors,
        syndrome,
        correction,
        defects: dl,
    } = scratch;
    let g = match code {
        Code::Repetition => DecodingGraph::repetition(d, &mut edges[..d], &mut logical[..1]),
        Code::Surface => DecodingGraph::rotated_surface(d, &mut edges[..d * d], &mut logical[..d]),
    };
    let errors = &mut errors[..words(g.n_qubits())];
    let correction = &mut correction[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(g.n_vertices())];

    let mut rng = XorShift64::new(seed);
    let mut fails = 0;
    for _ in 0..n {
        // 1. sample: integer math only (krust is a softfloat target)
        errors.fill(0);
        for q in 0..g.n_qubits() {
            if rng.next_u64() % 1_000_000 < p_ppm {
                flip(errors, q);
            }
        }

        // 2. syndrome bitset -> defect list
        g.syndrome(errors, syndrome);
        let k = defects(syndrome, g.n_checks(), dl);

        // 3. decode, timed
        let t0 = now();
        decode(&g, ws, &dl[..k], correction);
        hist.record(now() - t0);

        // 4. did error + correction flip the logical?
        if g.logical_flipped(errors, correction) {
            fails += 1;
        }
    }
    fails
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_simple(code: Code, d: usize, p: u64, n: u64, seed: u64) -> (u64, Histogram) {
        let mut s = Box::new(Scratch::new());
        let mut h = Histogram::new();
        let mut t = 0u64;
        let fails = run(code, d, p, n, seed, &mut s, &mut h, || {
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
        assert!(Code::Repetition.valid(1024) && !Code::Repetition.valid(1025));
        assert!(Code::Surface.valid(31) && !Code::Surface.valid(33) && !Code::Surface.valid(4));
        assert!(Code::Surface.valid(Code::Surface.max_d()));
    }
}
