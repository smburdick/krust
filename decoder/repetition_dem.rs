// A small experiment, made instead of read from a file. Three places need it, and
// need it to be the same: the tests of the decoder, kernel/build.rs (it's the DEM
// of a krust that was built without one) and the tests of the bench. Each of them
// `include!`s this file.

/// The DEM of a distance-d repetition code over layers 0..=rounds, every error
/// with probability p, as text. Layer t has detectors t*(d-1)..(t+1)*(d-1), and
/// edges:
///
/// * d data errors along the row (B-0, 0-1, .., last-B), the first of which flips
///   the logical;
/// * then, except in the last layer, d - 1 measurement errors up to the same
///   detector in layer t + 1.
///
/// So layer t's edges start at t * (2d - 1). For d = 3:
///
/// ```text
///   layer 1:  B --e5-- 2 --e6-- 3 --e7-- B
///                      |        |
///                     e3       e4
///                      |        |
///   layer 0:  B --e0-- 0 --e1-- 1 --e2-- B
/// ```
fn repetition_dem(d: usize, rounds: usize, p: f64) -> String {
    use std::fmt::Write;
    let checks = d - 1;
    let mut s = format!("detectors {}\n", checks * (rounds + 1));
    for t in 0..=rounds {
        s += &format!("D {t}\n").repeat(checks);
    }
    for t in 0..=rounds {
        let v = |c: usize| t * checks + c;
        writeln!(s, "E {} B {p} 1", v(0)).unwrap();
        for c in 1..checks {
            writeln!(s, "E {} {} {p} 0", v(c - 1), v(c)).unwrap();
        }
        writeln!(s, "E {} B {p} 0", v(checks - 1)).unwrap();
        for c in (0..checks).filter(|_| t < rounds) {
            writeln!(s, "E {} {} {p} 0", v(c), v(c) + checks).unwrap();
        }
    }
    for e in 0..d * (rounds + 1) + checks * rounds {
        writeln!(s, "M {p} {e}").unwrap();
    }
    s
}
