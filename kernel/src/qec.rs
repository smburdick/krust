//! QEC decoding experiments: sample errors, decode with union-find, check
//! for a logical failure, and time each decode.

use crate::stats::Histogram;
use crate::timer::now;
use decoder::rng::XorShift64;
use decoder::{decode, defects, DecodingGraph, Workspace};

/// One shot's errors must fit in a single u64, so graphs have <= 64 qubits.
const MAX_QUBITS: usize = 64;

/// Decoder scratch memory: up to 72 vertices and 64 edges (about 2 KB).
type Ws = Workspace<72, 64>;

#[derive(Clone, Copy)]
pub enum Code {
    /// Repetition code, d in 2..=64.
    Repetition,
    /// Rotated surface code, code capacity, odd d in 3..=7 (d*d <= 64).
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
            Code::Surface => d % 2 == 1 && (3..=7).contains(&d),
        }
    }
}

/// Run `n` shots of `code` at distance `d`. Each qubit flips independently
/// with probability `p_ppm` parts per million; every shot is decoded with
/// union-find, and each `decode` call's duration (counter ticks) is
/// recorded in `hist`. Returns the number of logical failures.
///
/// Deterministic for given arguments: the same failure count on krust and
/// on any other machine.
pub fn run(code: Code, d: usize, p_ppm: u64, n: u64, seed: u64, hist: &mut Histogram) -> u64 {
    assert!(code.valid(d), "distance out of range for this code");
    let mut edges = [[0u32; 2]; MAX_QUBITS];
    let mut logical = [0u32; 8];
    let g = match code {
        Code::Repetition => DecodingGraph::repetition(d, &mut edges[..d], &mut logical[..1]),
        Code::Surface => {
            DecodingGraph::rotated_surface(d, &mut edges[..d * d], &mut logical[..d])
        }
    };
    shots(&g, p_ppm, n, seed, hist)
}

fn shots(g: &DecodingGraph, p_ppm: u64, n: u64, seed: u64, hist: &mut Histogram) -> u64 {
    let mut ws = Ws::new();
    let mut rng = XorShift64::new(seed);
    let mut fails = 0;

    for _ in 0..n {
        // 1. sample: integer math only (softfloat target)
        let mut e = 0u64;
        for q in 0..g.n_qubits() {
            if rng.next_u64() % 1_000_000 < p_ppm {
                e |= 1 << q;
            }
        }
        let errors = [e];

        // 2. syndrome bitset -> defect list
        let mut s = [0u64; 1];
        g.syndrome(&errors, &mut s);
        let mut dl = [0u32; MAX_QUBITS];
        let k = defects(&s, g.n_checks(), &mut dl);

        // 3. decode, timed
        let mut correction = [0u64; 1];
        let t0 = now();
        decode(g, &mut ws, &dl[..k], &mut correction);
        hist.record(now() - t0);

        // 4. did error + correction flip the logical?
        if g.logical_flipped(&errors, &correction) {
            fails += 1;
        }
    }
    fails
}
