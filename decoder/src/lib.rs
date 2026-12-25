#![cfg_attr(not(test), no_std)]
use core::fmt;

pub mod counters;
pub mod dem;
pub mod hist;
pub mod load;
pub mod moving;
pub mod noise;
pub mod pool;
pub mod queue;
mod repetition;
pub mod rng;
pub mod rounds;
pub mod sim;
pub mod stream;
mod surface;
mod uf;
pub mod window;

pub use uf::{decode, decode_list, Workspace};

/// Built with KRUST_LARGE=1 in the environment: every table is eight to ten times as large,
/// for circuit-level noise up to d = 25 over 74 rounds. krust then needs 512 MB of RAM.
/// Tables further apart can change decode times, so compare runs of one size only.
pub const LARGE: bool = option_env!("KRUST_LARGE").is_some();

/// A decoding graph: vertices are checks (stabilizers) plus boundary nodes,
/// edges are data qubits. An error on qubit q flips the two checks at the
/// ends of edge q (boundary endpoints are not real measurements).
pub struct DecodingGraph<'a> {
    n_vertices: usize,
    n_checks: usize,       // vertices >= n_checks are boundaries
    edges: &'a [[u32; 2]], // edges.len() == number of qubits
    logical: &'a [u32],    // edge IDs in the logical's support
    // Incidence lists, attached by `with_incidence`: the edges touching
    // vertex v are inc[inc_start[v]..inc_start[v + 1]]. Empty until then.
    inc_start: &'a [u32],
    inc: &'a [u32],
}

impl<'a> DecodingGraph<'a> {
    /// Build the incidence lists (for each vertex, the edges touching it,
    /// in increasing order) into `start` and `inc`, and attach them.
    /// `decode` needs them. The graph doesn't change from shot to shot, so
    /// this runs once per graph, not once per decode.
    ///
    /// `start` must hold n_vertices + 1 entries and `inc` 2 * n_qubits
    /// (each edge is listed at both of its ends).
    pub fn with_incidence(mut self, start: &'a mut [u32], inc: &'a mut [u32]) -> Self {
        let n = self.n_vertices;
        assert!(start.len() == n + 1 && inc.len() == 2 * self.n_qubits());
        // 1. degrees, counted into start[v + 1]; then prefix sums, so that
        //    start[v] is where v's list begins
        start.fill(0);
        for &[u, v] in self.edges {
            start[u as usize + 1] += 1;
            start[v as usize + 1] += 1;
        }
        for v in 0..n {
            start[v + 1] += start[v];
        }
        // 2. fill, using start[w] as w's write cursor; edges are visited in
        //    increasing order, so every list comes out sorted
        for (q, &[u, v]) in self.edges.iter().enumerate() {
            for w in [u as usize, v as usize] {
                inc[start[w] as usize] = q as u32;
                start[w] += 1;
            }
        }
        // 3. each cursor start[w] has moved up to where w + 1's list begins;
        //    shift everything back one place
        for v in (1..=n).rev() {
            start[v] = start[v - 1];
        }
        start[0] = 0;
        self.inc_start = start;
        self.inc = inc;
        self
    }

    /// Whether `with_incidence` has been called.
    pub fn has_incidence(&self) -> bool {
        !self.inc_start.is_empty()
    }

    /// The edges touching vertex v, in increasing order (needs
    /// `with_incidence`).
    pub fn incident(&self, v: usize) -> &[u32] {
        &self.inc[self.inc_start[v] as usize..self.inc_start[v + 1] as usize]
    }

    pub fn n_qubits(&self) -> usize {
        self.edges.len()
    }

    pub fn n_vertices(&self) -> usize {
        self.n_vertices
    }

    pub fn n_checks(&self) -> usize {
        self.n_checks
    }

    /// Vertices at or above n_checks are boundary nodes.
    pub fn is_boundary(&self, v: usize) -> bool {
        v >= self.n_checks
    }

    /// What the stabilizer measurements would report for the given error slice.
    /// Stores the result in out.
    pub fn syndrome(&self, errors: &[u64], out: &mut [u64]) {
        out.fill(0);
        for q in 0..self.n_qubits() {
            if get(errors, q) {
                for &v in &self.edges[q] {
                    if !self.is_boundary(v as usize) {
                        flip(out, v as usize); // flip non-boundary checks
                    }
                }
            }
        }
    }

    /// Whether error + correction flipped the encoded qubit: the residual
    /// (errors ^ correction) anticommutes with the logical operator iff it
    /// overlaps the logical's support an odd number of times.
    pub fn logical_flipped(&self, errors: &[u64], correction: &[u64]) -> bool {
        let mut cnt = 0;
        for &q in self.logical {
            if get(errors, q as usize) != get(correction, q as usize) {
                cnt += 1;
            }
        }
        cnt % 2 == 1
    }

    /// Parity of `bits` on the logical's support. `logical_flipped(e, c)` is
    /// `logical_parity(e) != logical_parity(c)`, so the side that knows the
    /// errors can send this one bit instead of the whole error pattern.
    pub fn logical_parity(&self, bits: &[u64]) -> bool {
        self.logical
            .iter()
            .filter(|&&q| get(bits, q as usize))
            .count()
            % 2
            == 1
    }
}

impl fmt::Display for DecodingGraph<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n_boundary = self.n_vertices - self.n_checks;
        writeln!(
            f,
            "{} checks, {} boundary vertices, {} qubits",
            self.n_checks,
            n_boundary,
            self.n_qubits()
        )?;
        // c = check, b = boundary
        let kind = |v: u32| {
            if self.is_boundary(v as usize) {
                'b'
            } else {
                'c'
            }
        };
        for (q, &[u, v]) in self.edges.iter().enumerate() {
            let tag = if self.logical.contains(&(q as u32)) {
                "  <- logical"
            } else {
                ""
            };
            writeln!(
                f,
                "q{:<3} {}{:<3} -- {}{:<3}{}",
                q,
                kind(u),
                u,
                kind(v),
                v,
                tag
            )?;
        }
        Ok(())
    }
}

/// Number of u64 words needed to hold n bits.
pub fn words(n: usize) -> usize {
    n.div_ceil(64)
}

/// Bit i of b.
pub fn get(b: &[u64], i: usize) -> bool {
    (b[i / 64] >> (i % 64)) & 1 == 1
}

/// Write the indices of the set bits of `syndrome` below `n` into `out`,
/// in increasing order; return how many were written. This turns a
/// syndrome bitset into the defect list that `decode` takes.
pub fn defects(syndrome: &[u64], n: usize, out: &mut [u32]) -> usize {
    let mut k = 0;
    for i in 0..n {
        if get(syndrome, i) {
            assert!(k < out.len(), "more than {} defects in one shot", out.len());
            out[k] = i as u32;
            k += 1;
        }
    }
    k
}

/// Toggle bit i of b.
pub fn flip(b: &mut [u64], i: usize) {
    b[i / 64] ^= 1 << (i % 64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_at_the_edges_of_a_word() {
        assert_eq!([0, 1, 64, 65].map(words), [0, 1, 1, 2]);
        let mut b = [0u64; 2];
        for i in [0, 63, 64, 127] {
            assert!(!get(&b, i));
            flip(&mut b, i);
            assert!(get(&b, i));
        }
        assert_eq!(b, [1 | 1 << 63, 1 | 1 << 63]);
        flip(&mut b, 63);
        assert_eq!(b[0], 1);
    }

    /// Only bits below n count, and a list that is too short stops the run
    /// instead of losing a defect.
    #[test]
    fn defect_lists() {
        let syndrome = [1 << 3 | 1 << 63, 1 | 1 << 5];
        let mut out = [0; 4];
        assert_eq!(defects(&syndrome, 128, &mut out), 4);
        assert_eq!(out, [3, 63, 64, 69]);
        assert_eq!(defects(&syndrome, 69, &mut out), 3);
        let too_short = std::panic::catch_unwind(|| defects(&syndrome, 128, &mut [0; 3]));
        assert!(too_short.is_err());
    }

    /// Streaming sends the errors' parity and compares it with the correction's.
    /// That must say the same as looking at both at once.
    #[test]
    fn parities_agree() {
        let (mut edges, mut logical) = (vec![[0; 2]; 49], vec![0; 7]);
        let g = DecodingGraph::rotated_surface(7, &mut edges, &mut logical);
        let mut rng = rng::XorShift64::new(6);
        let mut flipped = 0;
        for _ in 0..1000 {
            let (e, c) = ([rng.next_u64() >> 15], [rng.next_u64() >> 15]);
            let both = g.logical_flipped(&e, &c);
            assert_eq!(both, g.logical_parity(&e) != g.logical_parity(&c));
            flipped += both as u32;
        }
        assert!((400..600).contains(&flipped));
    }
}
