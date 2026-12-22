//! Rotated surface code, code-capacity noise: X errors on data qubits,
//! perfect Z-check measurements.
//!
//! Layout. Data qubit (r, c), r, c in 0..d, is qubit q = r*d + c. Plaquette
//! (i, j), i, j in 0..=d, covers the data qubits (i-1..=i, j-1..=j) that
//! exist. Z checks are the plaquettes with (i + j) even and 1 <= j <= d-1:
//! weight-4 in the bulk, weight-2 along the top (i = 0) and bottom (i = d).
//! The left and right sides carry X-type boundary checks instead, so in
//! the Z-check graph they are boundaries:
//!
//! - every row has exactly (d-1)/2 Z checks, so check (i, j) has
//!   index i*(d-1)/2 + (j-1)/2, for n_checks = (d^2 - 1)/2 in total;
//! - vertex n_checks is the left boundary, n_checks + 1 the right.
//!
//! Logical X is a row of X's (left boundary to right); logical Z is a
//! column of Z's. A residual X error flips the encoded qubit iff it
//! overlaps column 0 an odd number of times, so `logical` = column 0.

use super::DecodingGraph;

impl<'a> DecodingGraph<'a> {
    /// Rotated surface code of odd distance d >= 3. `edges` must hold
    /// d*d entries (one per data qubit) and `logical` d entries.
    pub fn rotated_surface(d: usize, edges: &'a mut [[u32; 2]], logical: &'a mut [u32]) -> Self {
        assert!(
            d >= 3 && d % 2 == 1,
            "rotated surface code needs odd d >= 3"
        );
        assert!(edges.len() == d * d && logical.len() == d);

        let h = (d - 1) / 2; // Z checks per row of plaquettes
        let n_checks = (d + 1) * h;
        let (left, right) = (n_checks as u32, n_checks as u32 + 1);

        // Vertex for plaquette (i, j), which must have (i + j) even.
        let vertex = |i: usize, j: usize| -> u32 {
            match j {
                0 => left,
                j if j == d => right,
                _ => (i * h + (j - 1) / 2) as u32,
            }
        };

        for r in 0..d {
            for c in 0..d {
                // Of the four plaquettes around (r, c), the two with
                // (i + j) even are its Z checks (or boundaries).
                edges[r * d + c] = if (r + c) % 2 == 0 {
                    [vertex(r, c), vertex(r + 1, c + 1)]
                } else {
                    [vertex(r, c + 1), vertex(r + 1, c)]
                };
            }
        }
        for (r, l) in logical.iter_mut().enumerate() {
            *l = (r * d) as u32; // column 0
        }

        Self {
            n_vertices: n_checks + 2,
            n_checks,
            edges,
            logical,
            inc_start: &[],
            inc: &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode, defects, flip, Workspace};

    fn build(d: usize, edges: &mut Vec<[u32; 2]>, logical: &mut Vec<u32>) {
        edges.resize(d * d, [0; 2]);
        logical.resize(d, 0);
    }

    fn syndrome_of(g: &DecodingGraph, qubits: &[usize]) -> Vec<u64> {
        let mut e = vec![0u64; crate::words(g.n_qubits())];
        for &q in qubits {
            flip(&mut e, q);
        }
        let mut s = vec![0u64; crate::words(g.n_vertices())];
        g.syndrome(&e, &mut s);
        s
    }

    /// (d^2-1)/2 checks; every check has weight 2 or 4, with the right
    /// counts of each; boundaries are touched only by edge-column qubits.
    #[test]
    fn structure() {
        for d in [3, 5, 7, 9] {
            let (mut edges, mut logical) = (vec![], vec![]);
            build(d, &mut edges, &mut logical);
            let g = DecodingGraph::rotated_surface(d, &mut edges, &mut logical);
            assert_eq!(g.n_checks(), (d * d - 1) / 2);
            assert_eq!(g.n_vertices(), g.n_checks() + 2);

            let mut deg = vec![0usize; g.n_vertices()];
            for &[u, v] in g.edges {
                assert_ne!(u, v);
                deg[u as usize] += 1;
                deg[v as usize] += 1;
            }
            let w2 = deg[..g.n_checks()].iter().filter(|&&k| k == 2).count();
            let w4 = deg[..g.n_checks()].iter().filter(|&&k| k == 4).count();
            assert_eq!(w2, d - 1); // (d-1)/2 on top + (d-1)/2 on bottom
            assert_eq!(w4, (d - 1) * (d - 1) / 2);
            assert_eq!(w2 + w4, g.n_checks());
            // each boundary is reached once per row
            assert_eq!(deg[g.n_checks()], d);
            assert_eq!(deg[g.n_checks() + 1], d);
        }
    }

    /// Logical X (a full row) has no syndrome and flips the logical;
    /// X-type stabilizers (as X errors) have no syndrome and don't.
    #[test]
    fn logicals_and_stabilizers() {
        for d in [3, 5, 7] {
            let (mut edges, mut logical) = (vec![], vec![]);
            build(d, &mut edges, &mut logical);
            let g = DecodingGraph::rotated_surface(d, &mut edges, &mut logical);
            let zero = vec![0u64; crate::words(g.n_qubits())];

            for r in 0..d {
                let row: Vec<usize> = (0..d).map(|c| r * d + c).collect();
                assert!(syndrome_of(&g, &row).iter().all(|&w| w == 0));
                let mut e = zero.clone();
                row.iter().for_each(|&q| flip(&mut e, q));
                assert!(g.logical_flipped(&e, &zero));
            }
            // X plaquettes: (i + j) odd, bulk, or j in {0, d} on the sides
            for i in 0..=d {
                for j in 0..=d {
                    if (i + j) % 2 == 0 {
                        continue;
                    }
                    let side = j == 0 || j == d;
                    let bulk = (1..d).contains(&i) && (1..d).contains(&j);
                    if !(side && (1..d).contains(&i)) && !bulk {
                        continue;
                    }
                    let mut qs = vec![];
                    for r in i.saturating_sub(1)..=i.min(d - 1) {
                        for c in j.saturating_sub(1)..=j.min(d - 1) {
                            qs.push(r * d + c);
                        }
                    }
                    assert!(
                        syndrome_of(&g, &qs).iter().all(|&w| w == 0),
                        "X plaquette ({i},{j})"
                    );
                    let mut e = zero.clone();
                    qs.iter().for_each(|&q| flip(&mut e, q));
                    assert!(
                        !g.logical_flipped(&e, &zero),
                        "X plaquette ({i},{j}) flips logical"
                    );
                }
            }
        }
    }

    /// Union-find corrects every error of weight <= (d-1)/2.
    #[test]
    fn corrects_up_to_half_distance() {
        for d in [3, 5] {
            let (mut edges, mut logical) = (vec![], vec![]);
            build(d, &mut edges, &mut logical);
            let n_vertices = (d * d - 1) / 2 + 2;
            let (mut start, mut inc) = (vec![0; n_vertices + 1], vec![0; 2 * d * d]);
            let g = DecodingGraph::rotated_surface(d, &mut edges, &mut logical)
                .with_incidence(&mut start, &mut inc);
            let mut ws = Workspace::<32, 32>::new();
            let n = g.n_qubits();
            let mut check = |qs: &[usize]| {
                let mut e = vec![0u64; 1];
                qs.iter().for_each(|&q| flip(&mut e, q));
                let mut s = [0u64; 1];
                g.syndrome(&e, &mut s);
                let mut dl = [0u32; 32];
                let k = defects(&s, g.n_checks(), &mut dl);
                let mut corr = [0u64; 1];
                decode(&g, &mut ws, &dl[..k], &mut corr);
                let mut s2 = [0u64; 1];
                g.syndrome(&corr, &mut s2);
                assert_eq!(s, s2, "round trip, errors {qs:?}");
                assert!(!g.logical_flipped(&e, &corr), "d={d}: failed on {qs:?}");
            };
            for a in 0..n {
                check(&[a]);
                if d >= 5 {
                    for b in a + 1..n {
                        check(&[a, b]);
                    }
                }
            }
        }
    }

    // TODO(test, P2): extend corrects_up_to_half_distance to d = 7 (19,649 error
    // patterns of weight 3 or less, still quick), and check the same guarantee
    // for the repetition code, where nothing does. bench/examples/lowweight.rs
    // goes further, but only when someone remembers to run it.
}
