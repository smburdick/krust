    pub fn planar(d: usize) -> Self {
        let n_checks = d * (d - 1);
        let n_qubits = (d - 1).pow(2) + d.pow(2);
        let check = |r: usize, c: usize| -> u32 { (r * (d - 1) + c) as u32 }; // index of qubit at row/column
        let left = |r: usize| -> u32 { (n_checks + r) as u32 }; // boundary
        let right = |r: usize| -> u32 { (n_checks + d + r) as u32 }; // boundary

        let mut edges: Vec<[u32; 2]> = Vec::with_capacity(n_qubits);
        let mut is_logical: Vec<bool> = vec![false; n_qubits];
        for r in 0..d {
            // horizontal edges
            edges.push([left(r), check(r, 0)]);
            for k in 1..=d-2 {
                edges.push([check(r, k - 1), check(r, k) as u32]);
            }
            edges.push([check(r, d - 2), right(r)]);
            is_logical[r * d] = true;
        }
        // vertical edges
        for r in 0..d-1 {
            for c in 0..d-1 {
                edges.push([check(r, c), check(r + 1, c)]);
            }
        }
        Self {
            n_checks: n_checks,
            is_logical: is_logical,
            edges: edges,
        }
    }

#[cfg(test)]
mod planar_tests {
    use super::*;
    #[test]
    fn structural() {
        for d in 2..=6 {
            let g: DecodingGraph = DecodingGraph::planar(d);
            assert_eq!(g.edges.len(), d*d + (d-1)*(d-1));
            assert_eq!(g.n_checks, d*(d - 1));
            // TODO check degrees
            let n_vertices = 2 * d;
            let mut counts = vec![0; n_vertices];
            for [u, v] in g.edges.iter() {
                counts[u as usize] += 1;
                counts[v as usize] += 1;
            }
            for (v, &deg) in counts.iter().enumerate() {
                // TODO: check counts
            }
        }
    }
}
