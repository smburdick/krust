//! Replays a decoding run exactly as `decoder::sim::run` samples it and
//! checks every correction: it must reproduce the measured syndrome, and the
//! logical failures must add up to the count the run printed. Optionally
//! writes every shot (failed?, error qubits, correction qubits) for the
//! independent minimum-weight check in `bench/mwpm_check.py`.
//!
//!     cargo run --release -p bench --example replay -- 13 50000 100000 1 shots.txt
//!
//! Prints the logical failures (893 for the arguments above, as every krust
//! and Linux run reports) and the number of invalid corrections (must be 0).
use decoder::rng::XorShift64;
use decoder::{decode, defects, flip, get, words, DecodingGraph, Workspace};
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: replay <d> <p_ppm> <n> <seed> [shots.txt]   (rotated surface code)");
        std::process::exit(2);
    }
    let num = |i: usize| a[i].parse::<u64>().expect("expected a number");
    let (d, p_ppm, n, seed) = (num(1) as usize, num(2), num(3), num(4));
    assert!(d % 2 == 1 && (3..=31).contains(&d), "d must be odd, 3..=31");
    let (mut edges, mut logical) = (vec![[0u32; 2]; d * d], vec![0u32; d]);
    let g = DecodingGraph::rotated_surface(d, &mut edges, &mut logical);
    let (nv, nq) = (g.n_vertices(), g.n_qubits());
    let (mut start, mut inc) = (vec![0u32; nv + 1], vec![0u32; 2 * nq]);
    let g = g.with_incidence(&mut start, &mut inc);
    let mut ws = Box::new(Workspace::<1026, 1024>::new());
    let mut out = a
        .get(5)
        .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("create shots file")));
    let list = |b: &[u64]| {
        (0..nq)
            .filter(|&q| get(b, q))
            .map(|q| q.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };

    let mut rng = XorShift64::new(seed);
    let (mut fails, mut invalid) = (0u64, 0u64);
    for _ in 0..n {
        // sampling: the same draws, in the same order, as sim::run
        let mut errors = vec![0u64; words(nq)];
        for q in 0..nq {
            if rng.next_u64() % 1_000_000 < p_ppm {
                flip(&mut errors, q);
            }
        }
        let mut syn = vec![0u64; words(nv)];
        g.syndrome(&errors, &mut syn);
        let mut dl = vec![0u32; nv];
        let k = defects(&syn, g.n_checks(), &mut dl);
        let mut corr = vec![0u64; words(nq)];
        decode(&g, &mut ws, &dl[..k], &mut corr);

        let mut syn2 = vec![0u64; words(nv)];
        g.syndrome(&corr, &mut syn2);
        invalid += (syn2 != syn) as u64;
        let failed = g.logical_flipped(&errors, &corr);
        fails += failed as u64;
        if let Some(o) = out.as_mut() {
            writeln!(o, "{} {} {}", failed as u8, list(&errors), list(&corr)).unwrap();
        }
    }
    println!("d={d} p={p_ppm} ppm n={n} seed={seed}: logical failures {fails}, invalid corrections {invalid}");
    if invalid > 0 {
        std::process::exit(1);
    }
}
