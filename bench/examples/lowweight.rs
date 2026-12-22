//! Union-find provably corrects every error of weight <= (d - 1)/2
//! (Delfosse & Nickerson). This checks it: every error up to `exhaustive`
//! qubits, then every straight run of errors and random errors packed into
//! small boxes (the hard cases), up to (d - 1)/2 qubits. Any failure is a bug.
//!
//!     cargo run --release -p bench --example lowweight -- 13 3 300000
//!
//! A control: add `control` at the end to allow one extra error; then some
//! failures must appear, which shows the check can see them.
// TODO(test, P2): run a short version of this in CI (d = 7, exhaustive to
// weight 3), with `control` as well, to show that the check can fail.

use decoder::rng::XorShift64;
use decoder::{decode, defects, flip, words, DecodingGraph, Workspace};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: lowweight <d> <exhaustive_weight> <samples> [control]");
        std::process::exit(2);
    }
    let d: usize = a[1].parse().unwrap();
    let exh: usize = a[2].parse().unwrap();
    let samples: u64 = a[3].parse().unwrap();
    let control = a.get(4).map(|s| s == "control").unwrap_or(false);
    let (mut edges, mut logical) = (vec![[0u32; 2]; d * d], vec![0u32; d]);
    let g = DecodingGraph::rotated_surface(d, &mut edges, &mut logical);
    let (nv, nq) = (g.n_vertices(), g.n_qubits());
    let (mut start, mut inc) = (vec![0u32; nv + 1], vec![0u32; 2 * nq]);
    let g = g.with_incidence(&mut start, &mut inc);
    let mut ws = Box::new(Workspace::<1026, 1024>::new());
    let t = (d - 1) / 2 + control as usize;

    // true if the error on `qs` is corrected: valid correction, no logical flip
    let mut corrected = |qs: &[usize]| -> bool {
        let mut e = vec![0u64; words(nq)];
        for &q in qs {
            flip(&mut e, q);
        }
        let mut s = vec![0u64; words(nv)];
        g.syndrome(&e, &mut s);
        let mut dl = vec![0u32; nv];
        let k = defects(&s, g.n_checks(), &mut dl);
        let mut c = vec![0u64; words(nq)];
        decode(&g, &mut ws, &dl[..k], &mut c);
        let mut s2 = vec![0u64; words(nv)];
        g.syndrome(&c, &mut s2);
        s2 == s && !g.logical_flipped(&e, &c)
    };
    let mut total_bad = 0u64;

    // 1. exhaustive: every subset of 1..=min(exh, t) qubits
    fn subsets(n: usize, k: usize, from: usize, cur: &mut Vec<usize>, f: &mut dyn FnMut(&[usize])) {
        if cur.len() == k {
            f(cur);
            return;
        }
        for q in from..n {
            cur.push(q);
            subsets(n, k, q + 1, cur, f);
            cur.pop();
        }
    }
    for w in 1..=exh.min(t) {
        let (mut count, mut bad) = (0u64, 0u64);
        subsets(nq, w, 0, &mut vec![], &mut |qs| {
            count += 1;
            bad += !corrected(qs) as u64;
        });
        println!("d={d}: all {count} errors of weight {w}: {bad} not corrected");
        total_bad += bad;
    }
    // 2. every horizontal and vertical run of 1..=t errors, at every position
    let (mut runs, mut bad) = (0u64, 0u64);
    for len in 1..=t.min(d) {
        for r in 0..d {
            for c0 in 0..=d - len {
                let h: Vec<usize> = (0..len).map(|i| r * d + c0 + i).collect();
                let v: Vec<usize> = (0..len).map(|i| (c0 + i) * d + r).collect();
                for qs in [h, v] {
                    runs += 1;
                    bad += !corrected(&qs) as u64;
                }
            }
        }
    }
    println!("d={d}: {runs} straight runs of <= {t} errors: {bad} not corrected");
    total_bad += bad;
    // 3. random errors of 1..=t qubits packed into a random box of side 2..=t+1
    let mut rng = XorShift64::new(99);
    let mut bad = 0u64;
    for _ in 0..samples {
        let side = (2 + (rng.next_u64() % t as u64) as usize).min(d);
        let r0 = (rng.next_u64() % (d - side + 1) as u64) as usize;
        let c0 = (rng.next_u64() % (d - side + 1) as u64) as usize;
        let w = (1 + (rng.next_u64() % t as u64) as usize).min(side * side);
        let mut qs: Vec<usize> = vec![];
        while qs.len() < w {
            let q = (r0 + (rng.next_u64() % side as u64) as usize) * d
                + c0
                + (rng.next_u64() % side as u64) as usize;
            if !qs.contains(&q) {
                qs.push(q);
            }
        }
        bad += !corrected(&qs) as u64;
    }
    println!("d={d}: {samples} packed errors of <= {t} qubits: {bad} not corrected");
    total_bad += bad;
    if control {
        println!("control (one error beyond the guarantee): {total_bad} failures; expect > 0");
    } else {
        println!("d={d}: {total_bad} failures in total; expect 0");
        if total_bad > 0 {
            std::process::exit(1);
        }
    }
}
