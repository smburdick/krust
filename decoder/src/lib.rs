// mod planar;   // TODO: port to no_std (same pattern as repetition.rs)
mod repetition;
// use crate::repetition::*;

use crate::println;

/// Maximum number of data qubits (= edges) a graph can hold.
///
/// Errors, syndromes and corrections are all u64 bitmasks: qubit q <-> bit q,
/// check c <-> bit c. That keeps them Copy and lets them travel inside a Job
/// with no buffers. 64 covers repetition codes up to d = 64 and the planar
/// code up to d = 6 (61 qubits, 30 checks).
pub const MAX_QUBITS: usize = 64;

/// A decoding graph: vertices are checks (stabilizers) plus boundary nodes,
/// edges are data qubits. An error on qubit q flips the two checks at the
/// ends of edge q (boundary endpoints are not real measurements).
pub struct DecodingGraph {
    n_qubits: usize,
    n_checks: usize, // check vertices are 0..n_checks; boundaries are above
    edges: [[u32; 2]; MAX_QUBITS], // edges[q] = the two vertices qubit q touches
    logical: u64,    // qubits in the support of the logical operator
}

impl DecodingGraph {
    pub fn n_qubits(&self) -> usize {
        self.n_qubits
    }
    pub fn n_checks(&self) -> usize {
        self.n_checks
    }

    /// Vertices at or above n_checks are boundary nodes.
    pub fn is_boundary(&self, v: usize) -> bool {
        v >= self.n_checks
    }

    /// What the stabilizer measurements would report for the given errors.
    pub fn syndrome(&self, errors: u64) -> u64 {
        let mut s: u64 = 0;
        for q in 0..self.n_qubits {
            if (errors >> q) & 1 == 1 {
                for &v in &self.edges[q] {
                    if !self.is_boundary(v as usize) {
                        s ^= 1u64 << v; // flip non-boundary checks
                    }
                }
            }
        }
        s
    }

    /// Whether error + correction flipped the encoded qubit: the residual
    /// (errors ^ correction) anticommutes with the logical operator iff it
    /// overlaps the logical's support an odd number of times.
    pub fn logical_flipped(&self, errors: u64, correction: u64) -> bool {
        ((errors ^ correction) & self.logical).count_ones() % 2 == 1
    }

    pub fn dump(&self) {
        let n_boundary = self.edges[..self.n_qubits]
            .iter()
            .flatten()
            .filter(|&&v| self.is_boundary(v as usize))
            .count();
        println!(
            "{} checks, {} boundary vertices, {} qubits",
            self.n_checks, n_boundary, self.n_qubits
        );
        // c = check, b = boundary
        let kind = |v: u32| {
            if self.is_boundary(v as usize) {
                'b'
            } else {
                'c'
            }
        };
        for q in 0..self.n_qubits {
            let [u, v] = self.edges[q];
            let tag = if (self.logical >> q) & 1 == 1 {
                "  <- logical"
            } else {
                ""
            };
            println!(
                "q{:<3} {}{:<3} -- {}{:<3}{}",
                q,
                kind(u),
                u,
                kind(v),
                v,
                tag
            );
        }
    }
}

/// Run the decoder's built-in checks (the old #[cfg(test)] tests; there is no
/// test harness on bare metal). Panics on the first failure.
pub fn self_test() {
    repetition::self_test();
    println!("decoder self-test: ok");
}
