use super::DecodingGraph;

impl<'a> DecodingGraph<'a> {
    /// Repetition code of distance d: d qubits in a line, d-1 checks between
    /// neighbors, boundary vertices d-1 (left) and d (right).
    pub fn repetition(d: usize, edges: &'a mut [[u32; 2]], logical: &'a mut [u32]) -> Self {
        assert!(d >= 2 && edges.len() == d && logical.len() == 1);
        edges[0] = [d as u32 - 1, 0]; // left boundary
        edges[d - 1] = [d as u32 - 2, d as u32]; // right boundary
        for (k, e) in edges.iter_mut().enumerate().take(d - 1).skip(1) {
            *e = [(k as u32) - 1, k as u32];
        }
        logical[0] = 0;
        Self {
            n_vertices: d + 1,
            n_checks: d - 1,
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
    use crate::flip;

    /// Bitmask from a list of 0/1 flags: m(&[1,0,1]) == 0b101 (index i -> bit i).
    fn m(bits: &[u8]) -> u64 {
        bits.iter()
            .enumerate()
            .fold(0, |acc, (i, &b)| acc | ((b as u64) << i))
    }

    #[test]
    fn d5_x1x2() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical);

        let errors = [m(&[0, 1, 1, 0, 0])];
        let mut s = [0u64; 1];
        g.syndrome(&errors, &mut s);
        assert_eq!(s, [m(&[1, 0, 1, 0])]);
        assert!(!g.logical_flipped(&errors, &errors));
    }

    #[test]
    fn d5_x0x4() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical);

        let errors = [m(&[1, 0, 0, 0, 1])];
        let mut s = [0u64; 1];
        g.syndrome(&errors, &mut s);
        assert_eq!(s, [m(&[1, 0, 0, 1])]);
        assert!(!g.logical_flipped(&errors, &errors));
    }

    /// Correcting the other side of a defect gives a logical error.
    #[test]
    fn d5_x0x1x2_wrong_side() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical);

        let errors = [m(&[1, 1, 1, 0, 0])];
        let mut s = [0u64; 1];
        g.syndrome(&errors, &mut s);
        assert_eq!(s, [m(&[0, 0, 1, 0])]);
        assert!(g.logical_flipped(&errors, &[m(&[0, 0, 0, 1, 1])]));
    }

    /// An error on every qubit is undetectable and flips the logical.
    #[test]
    fn all_qubits_undetectable() {
        for d in [4, 5] {
            let mut edges = [[0; 2]; 5];
            let mut logical = [0; 1];
            let g = DecodingGraph::repetition(d, &mut edges[..d], &mut logical);

            let errors = [(1u64 << d) - 1];
            let mut s = [0u64; 1];
            g.syndrome(&errors, &mut s);
            assert_eq!(s, [0]);
            assert!(g.logical_flipped(&errors, &[0]));
        }
    }

    /// Checks are 0..d-1, boundaries d-1 and d; every check touches two
    /// qubits and every boundary one.
    #[test]
    fn structure() {
        for d in 2..=9 {
            let mut edges = [[0; 2]; 9];
            let mut logical = [0; 1];
            let g = DecodingGraph::repetition(d, &mut edges[..d], &mut logical);

            for k in 0..d - 1 {
                assert!(!g.is_boundary(k));
            }
            assert!(g.is_boundary(d - 1));
            assert!(g.is_boundary(d));

            let mut counts = [0usize; 10]; // vertices 0..=d
            for &[u, v] in g.edges {
                counts[u as usize] += 1;
                counts[v as usize] += 1;
            }
            for (v, &count) in counts.iter().enumerate().take(d + 1) {
                let expected = if g.is_boundary(v) { 1 } else { 2 };
                assert_eq!(count, expected);
            }
            assert_eq!(g.n_qubits(), d);
            assert_eq!(g.n_vertices(), d + 1);
            assert_eq!(g.logical, &[0u32][..]);
        }
    }

    /// Bitsets span multiple words once d > 64.
    #[test]
    fn d100_crosses_words() {
        let d = 100;
        let mut edges = [[0; 2]; 100];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(d, &mut edges, &mut logical);

        let mut errors = [0u64; 2]; // 100 bits -> 2 words
        flip(&mut errors, 70);
        let mut s = [0u64; 2];
        g.syndrome(&errors, &mut s);
        // q70 sits between checks 69 and 70: word 1, bits 5 and 6
        assert_eq!(s, [0, (1 << 5) | (1 << 6)]);
        assert!(!g.logical_flipped(&errors, &[0, 0]));
    }
}
