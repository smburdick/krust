// A small surface code experiment, made instead of read from a file, so that the
// tests need neither Stim nor a .dem file. Like repetition_dem.rs, it is
// `include!`d where it's needed.

/// The DEM of a distance-d rotated surface code over layers 0..=rounds, one kind
/// of check, every error with probability p, as text: noise on the data qubits
/// before each layer and on every measurement but the last layer's
/// ("phenomenological" noise). With n = (d^2 - 1)/2, layer t has detectors
/// t*n..(t+1)*n, and edges:
///
/// * d^2 data errors, laid out as in src/surface.rs: qubit (r, c) is the layer's
///   edge r*d + c, and flips the logical if it's in column 0;
/// * then, except in the last layer, n measurement errors up to the same detector
///   in layer t + 1.
///
/// So layer t's edges start at t * (d^2 + n).
fn surface_dem(d: usize, rounds: usize, p: f64) -> String {
    use std::fmt::Write;
    assert!(d >= 3 && d % 2 == 1);
    let half = (d - 1) / 2; // checks in a row of plaquettes
    let n = (d + 1) * half;
    let mut s = format!("detectors {}\n", n * (rounds + 1));
    for t in 0..=rounds {
        s += &format!("D {t}\n").repeat(n);
    }
    // plaquette (i, j) as a detector of layer 0, or None beyond the left and right sides
    let check = |i: usize, j: usize| (0 < j && j < d).then(|| i * half + (j - 1) / 2);
    for t in 0..=rounds {
        for r in 0..d {
            for c in 0..d {
                let ends = if (r + c) % 2 == 0 {
                    [check(r, c), check(r + 1, c + 1)]
                } else {
                    [check(r, c + 1), check(r + 1, c)]
                };
                let v = |x: usize| t * n + x;
                let logical = (c == 0) as u8;
                match ends {
                    [Some(a), Some(b)] => writeln!(s, "E {} {} {p} {logical}", v(a), v(b)),
                    [Some(a), None] | [None, Some(a)] => writeln!(s, "E {} B {p} {logical}", v(a)),
                    [None, None] => unreachable!("d >= 3"),
                }
                .unwrap();
            }
        }
        for x in (0..n).filter(|_| t < rounds) {
            writeln!(s, "E {} {} {p} 0", t * n + x, (t + 1) * n + x).unwrap();
        }
    }
    for e in 0..d * d * (rounds + 1) + n * rounds {
        writeln!(s, "M {p} {e}").unwrap();
    }
    s
}
