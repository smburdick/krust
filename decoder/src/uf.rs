use crate::{flip, DecodingGraph};

/// All scratch memory for one decode. V = max vertices, E = max edges.
pub struct Workspace<const V: usize, const E: usize> {
    nodes: [Node; V],
    support: [u8; E],
    fused: [u32; E],
    peel: [PeelNode; V],
    order: [u32; V],
    head: [u32; V], // adjacency lists of grown edges, see `Adjacency`
    next: [[u32; 2]; E],
}

impl<const V: usize, const E: usize> Workspace<V, E> {
    /// `const`, so krust can keep a workspace in a static.
    pub const fn new() -> Self {
        Self {
            nodes: [Node::ZERO; V],
            support: [0; E],
            fused: [0; E],
            peel: [PeelNode::ZERO; V],
            order: [0; V],
            head: [0; V],
            next: [[0; 2]; E],
        }
    }
}

impl<const V: usize, const E: usize> Default for Workspace<V, E> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Node {
    parent: u32,
    size: u32,
    parity: bool,
    boundary: bool,
}

impl Node {
    const ZERO: Node = Node {
        parent: 0,
        size: 0,
        parity: false,
        boundary: false,
    };
}

pub(crate) struct Clusters<'a> {
    nodes: &'a mut [Node], // len = number of vertices
}

impl<'a> Clusters<'a> {
    /// Vertices >= n_checks are boundaries; `defects` lists the fired checks.
    pub fn new(nodes: &'a mut [Node], n_checks: usize, defects: &[u32]) -> Self {
        for (v, node) in nodes.iter_mut().enumerate() {
            node.parent = v as u32;
            node.size = 1;
            node.parity = false;
            node.boundary = v >= n_checks;
        }
        for &d in defects {
            nodes[d as usize].parity = true;
        }
        Self { nodes }
    }

    pub fn find(&mut self, mut v: usize) -> usize {
        assert!(v < self.nodes.len());
        while self.nodes[v].parent != v as u32 {
            let gran = self.nodes[self.nodes[v].parent as usize].parent as usize;
            self.nodes[v].parent = gran as u32;
            v = gran;
        }
        v
    }

    pub fn union(&mut self, a: usize, b: usize) -> usize {
        let mut ra = self.find(a);
        let mut rb = self.find(b);
        if ra == rb {
            return ra;
        }
        if self.nodes[ra].size < self.nodes[rb].size {
            core::mem::swap(&mut ra, &mut rb);
        }
        let rb_copy = self.nodes[rb];
        self.nodes[rb].parent = ra as u32;
        self.nodes[ra].size += rb_copy.size;
        self.nodes[ra].parity ^= rb_copy.parity;
        self.nodes[ra].boundary |= rb_copy.boundary;
        ra
    }

    pub fn is_active(&mut self, v: usize) -> bool {
        let r = self.find(v);
        return self.nodes[r].parity && !self.nodes[r].boundary;
    }
}

/// Grow active clusters by half-edges until none are active.
/// support[q]: 0 = untouched, 1 = half grown, 2 = fully grown (in a cluster).
fn grow(g: &DecodingGraph, c: &mut Clusters, support: &mut [u8], fused: &mut [u32]) {
    // grow stage
    support.fill(0);
    let mut n_fused = 0;
    let mut any_active = false;
    for round in 0.. {
        assert!(round <= 2 * g.n_qubits(), "grow did not terminate");
        for (q, &[u, v]) in g.edges.iter().enumerate() {
            if support[q] == 2 {
                continue;
            }
            let inc = (c.is_active(u as usize) as u8) + (c.is_active(v as usize) as u8);
            if inc > 0 {
                any_active = true;
                support[q] = (support[q] + inc).min(2);
                if support[q] == 2 {
                    fused[n_fused] = q as u32;
                    n_fused += 1;
                }
            }
        }
        if !any_active {
            break;
        }
        // merge stage
        for &q in &fused[..n_fused] {
            let [u, v] = g.edges[q as usize];
            c.union(u as usize, v as usize);
        }
        any_active = false;
        n_fused = 0;
    }
}

// // 3. Peeling: turn the grown region into a correction
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Default)]
pub(crate) struct PeelNode {
    parent_edge: u32,
    visited: bool,
    defect: bool,
}

impl PeelNode {
    const ZERO: PeelNode = PeelNode {
        parent_edge: 0,
        visited: false,
        defect: false,
    };
}

/// For each vertex, a linked list of the fully grown edges touching it,
/// threaded through two arrays: `head[v]` is v's first entry, and entry
/// `2q + s` (edge q, endpoint s) continues at `next[q][s]`.
///
/// Building it is O(V + E), and walking a vertex's list costs its degree,
/// which keeps peeling linear instead of scanning every edge per vertex.
/// The lists come out in increasing edge order, the same order a full scan
/// would visit, so peeling picks exactly the same spanning forest.
struct Adjacency<'a> {
    head: &'a mut [u32],
    next: &'a mut [[u32; 2]],
}

impl<'a> Adjacency<'a> {
    fn build(
        g: &DecodingGraph,
        support: &[u8],
        head: &'a mut [u32],
        next: &'a mut [[u32; 2]],
    ) -> Self {
        head.fill(NONE);
        // insert at the front in decreasing edge order -> lists end up increasing
        for (q, &[u, v]) in g.edges.iter().enumerate().rev() {
            if support[q] != 2 {
                continue;
            }
            for (s, w) in [u, v].into_iter().enumerate() {
                next[q][s] = head[w as usize];
                head[w as usize] = (2 * q + s) as u32;
            }
        }
        Self { head, next }
    }

    /// Calls `f(q)` for each grown edge q touching x, in increasing q.
    fn for_each(&self, x: usize, mut f: impl FnMut(usize)) {
        let mut entry = self.head[x];
        while entry != NONE {
            let (q, s) = (entry as usize / 2, entry as usize % 2);
            f(q);
            entry = self.next[q][s];
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn peel(
    g: &DecodingGraph,
    support: &[u8],
    defects: &[u32],
    nodes: &mut [PeelNode],
    order: &mut [u32],
    head: &mut [u32],
    next: &mut [[u32; 2]],
    correction: &mut [u64],
) {
    // Reset every vertex: no parent yet, not visited, no defect
    for n in nodes.iter_mut() {
        *n = PeelNode {
            parent_edge: NONE,
            visited: false,
            defect: false,
        };
    }
    // Mark the fired checks
    for &d in defects {
        nodes[d as usize].defect = true;
    }
    correction.fill(0);
    // BFS spanning forest over the fully grown edges. order[head..tail] is
    // the queue; afterwards order[..tail] is the visit order. Boundaries are
    // tried as roots first, so a cluster touching a boundary is rooted there.
    let adj = Adjacency::build(g, support, head, next);
    let (mut head, mut tail) = (0, 0);
    let seeds = (g.n_checks()..g.n_vertices()).chain(0..g.n_checks());
    for s in seeds {
        if nodes[s].visited {
            continue;
        }
        nodes[s].visited = true;
        order[tail] = s as u32;
        tail += 1;
        while head < tail {
            let x = order[head] as usize;
            head += 1;
            adj.for_each(x, |q| {
                let [u, v] = g.edges[q];
                let (u, v) = (u as usize, v as usize);
                let y = if u == x { v } else { u }; // the other end
                if !nodes[y].visited {
                    nodes[y].parent_edge = q as u32;
                    nodes[y].visited = true;
                    order[tail] = y as u32;
                    tail += 1;
                }
            });
        }
    }
    for i in (0..tail).rev() {
        let v = order[i] as usize;
        let q = nodes[v].parent_edge;

        // roots have no edge to pass along; boundaries absorb;
        // no defect means nothing to pass
        if q == NONE || g.is_boundary(v) || !nodes[v].defect {
            continue;
        }

        flip(correction, q as usize); // take the edge to the parent
        nodes[v].defect = false; // v is now satisfied
        let [a, b] = g.edges[q as usize];
        let p = (if a as usize == v { b } else { a }) as usize; // the parent
        nodes[p].defect ^= true; // the defect moves up to the parent
    }

    debug_assert!(
        (0..g.n_checks()).all(|v| !nodes[v].defect),
        "peel: unmatched defect at a check"
    );
}

/// Union-find decoder (Delfosse & Nickerson 2021).
///
/// `defects` lists the fired checks (see `crate::defects`). The correction
/// is written to `correction`, a bitset over edges of at least
/// `words(g.n_qubits())` words. `ws` is scratch memory, reused across calls.
pub fn decode<const V: usize, const E: usize>(
    g: &DecodingGraph,
    ws: &mut Workspace<V, E>,
    defects: &[u32],
    correction: &mut [u64],
) {
    let (nv, ne) = (g.n_vertices(), g.n_qubits());
    assert!(nv <= V && ne <= E, "decode: graph larger than workspace");
    let mut c = Clusters::new(&mut ws.nodes[..nv], g.n_checks(), defects);
    grow(g, &mut c, &mut ws.support[..ne], &mut ws.fused[..ne]);
    peel(
        g,
        &ws.support[..ne],
        defects,
        &mut ws.peel[..nv],
        &mut ws.order[..nv],
        &mut ws.head[..nv],
        &mut ws.next[..ne],
        correction,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // 4 checks (0..4), boundaries 4 and 5; defects on 0 and 2
    fn setup(buf: &mut [Node; 6]) -> Clusters<'_> {
        Clusters::new(buf, 4, &[0, 2])
    }

    #[test]
    fn starts_as_singletons() {
        let mut buf = [Node::default(); 6];
        let mut c = setup(&mut buf);
        for v in 0..6 {
            assert_eq!(c.find(v), v);
        }
        assert!(c.is_active(0) && c.is_active(2));
        assert!(!c.is_active(1)); // no defect
        assert!(!c.is_active(4)); // boundary
    }

    #[test]
    fn two_defects_neutralize() {
        let mut buf = [Node::default(); 6];
        let mut c = setup(&mut buf);
        c.union(0, 1);
        assert!(c.is_active(1)); // {0,1}: one defect, odd
        c.union(1, 2);
        assert!(!c.is_active(0)); // {0,1,2}: two defects, even
        assert_eq!(c.find(0), c.find(2));
        assert_ne!(c.find(0), c.find(3));
    }

    #[test]
    fn boundary_neutralizes() {
        let mut buf = [Node::default(); 6];
        let mut c = setup(&mut buf);
        c.union(0, 4);
        assert!(!c.is_active(0)); // odd but touches boundary
    }

    #[test]
    fn self_union_is_noop() {
        let mut buf = [Node::default(); 6];
        let mut c = setup(&mut buf);
        c.union(0, 1);
        c.union(1, 0); // same cluster again
        assert!(c.is_active(0)); // parity must still be odd
    }

    #[test]
    fn long_chain_flattens() {
        let mut buf = vec![Node::default(); 10_000]; // tests have std: Vec is fine
        let mut c = Clusters::new(&mut buf, 10_000, &[]);
        for v in 1..10_000 {
            c.union(v - 1, v);
        }
        let r = c.find(0);
        for v in 0..10_000 {
            assert_eq!(c.find(v), r);
        }
    }

    #[test]
    fn grow_d5_two_defects() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical);

        let mut nodes = [Node::default(); 6];
        let mut c = Clusters::new(&mut nodes, g.n_checks(), &[0, 2]);
        let mut support = [0u8; 5];
        let mut fused = [0u32; 5];
        grow(&g, &mut c, &mut support, &mut fused);

        assert_eq!(support, [2, 2, 2, 2, 0]); // q4 never touched
        for v in 0..6 {
            assert!(!c.is_active(v));
        }
    }

    // TODO: by hand, test single defect on check 3

    /// The worked example: errors on q1, q2 of d=5 fire checks 0 and 2;
    /// UF must return exactly {q1, q2}.
    #[test]
    fn decode_d5_worked_example() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical);

        let mut ws = Workspace::<6, 5>::new();
        let mut correction = [0u64; 1];
        decode(&g, &mut ws, &[0, 2], &mut correction);
        assert_eq!(correction, [0b00110]);
    }
}
