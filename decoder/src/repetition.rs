use super::{DecodingGraph, MAX_QUBITS};

impl DecodingGraph {
    /// Repetition code of distance d: d qubits in a line, d-1 checks between
    /// neighbors, boundary vertices d-1 (left) and d (right).
    pub fn repetition(d: usize) -> Self {
        assert!(
            d >= 2 && d <= MAX_QUBITS,
            "repetition distance out of range"
        );
        let mut edges = [[0u32; 2]; MAX_QUBITS];
        edges[0] = [d as u32 - 1, 0]; // left boundary
        edges[d - 1] = [d as u32 - 2, d as u32]; // right boundary
        for k in 1..=d - 2 {
            edges[k] = [(k as u32) - 1, k as u32];
        }
        Self {
            n_qubits: d,
            n_checks: d - 1,
            edges,
            logical: 1, // qubit 0
        }
    }
}

/// Bitmask from a list of 0/1 flags: m(&[1,0,1]) == 0b101 (index i -> bit i).
fn m(bits: &[u8]) -> u64 {
    bits.iter()
        .enumerate()
        .fold(0, |acc, (i, &b)| acc | ((b as u64) << i))
}

pub(super) fn self_test() {
    // d5_X1X2
    let g = DecodingGraph::repetition(5);
    let errors = m(&[0, 1, 1, 0, 0]);
    assert_eq!(g.syndrome(errors), m(&[1, 0, 1, 0]));
    assert!(!g.logical_flipped(errors, errors));

    // d5_X0X4
    let errors = m(&[1, 0, 0, 0, 1]);
    assert_eq!(g.syndrome(errors), m(&[1, 0, 0, 1]));
    assert!(!g.logical_flipped(errors, errors));

    // d5_X0X1X2: correcting the other side gives a logical error
    let errors = m(&[1, 1, 1, 0, 0]);
    assert_eq!(g.syndrome(errors), m(&[0, 0, 1, 0]));
    assert!(g.logical_flipped(errors, m(&[0, 0, 0, 1, 1])));

    // d5_X0X1X2X3X4: undetectable, logical error
    let errors = m(&[1, 1, 1, 1, 1]);
    assert_eq!(g.syndrome(errors), 0);
    assert!(g.logical_flipped(errors, 0));

    // d4_X0X1X2X3
    let g4 = DecodingGraph::repetition(4);
    let errors = m(&[1, 1, 1, 1]);
    assert_eq!(g4.syndrome(errors), 0);
    assert!(g4.logical_flipped(errors, 0));

    // is_boundary_v + structural
    for d in 2..=9 {
        let g = DecodingGraph::repetition(d);
        for k in 0..d - 1 {
            assert!(!g.is_boundary(k));
        }
        assert!(g.is_boundary(d - 1));
        assert!(g.is_boundary(d));

        let mut counts = [0usize; MAX_QUBITS + 2]; // vertices 0..=d
        for q in 0..g.n_qubits {
            let [u, v] = g.edges[q];
            counts[u as usize] += 1;
            counts[v as usize] += 1;
        }
        for v in 0..=d {
            let expected = if g.is_boundary(v) { 1 } else { 2 };
            assert_eq!(counts[v], expected);
        }
        assert_eq!(g.n_qubits, d);
        assert_eq!(g.logical.count_ones(), 1);
        assert_eq!(g.logical, 1);
    }
}
