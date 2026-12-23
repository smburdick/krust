use crate::{flip, DecodingGraph};
use core::ops::Range;

// Unchecked indexing, for the few accesses in the innermost loops where
// Rust's bounds checks are a large share of the work (about 15% of a
// decode's instructions). Only for indices that come from the graph: edge
// IDs from `DecodingGraph::incident` (< n_qubits, by construction) and
// vertex IDs from `edges` or from `parent` links (< n_vertices: checked
// when the graph is built, since `with_incidence`, which `decode` requires,
// indexes by every endpoint), into slices of exactly n_qubits or
// n_vertices entries. Debug builds, and so the tests, check every access.

#[inline(always)]
fn at<T>(s: &[T], i: usize) -> &T {
    debug_assert!(i < s.len());
    // SAFETY: see above; checked in debug builds
    unsafe { s.get_unchecked(i) }
}

#[inline(always)]
fn at_mut<T>(s: &mut [T], i: usize) -> &mut T {
    debug_assert!(i < s.len());
    // SAFETY: see above; checked in debug builds
    unsafe { s.get_unchecked_mut(i) }
}

/// All scratch memory for one decode, for graphs of up to V vertices and fewer
/// than E edges. (Not exactly E: `grow` needs a place to write an edge down
/// before it knows whether it counts.)
///
/// Between decodes the workspace is kept *clean*: every vertex a singleton
/// cluster, every edge ungrown, nothing visited. A decode then only touches
/// the vertices and edges near its defects, and afterwards puts back exactly
/// those (see `decode`), so its cost follows the number of defects rather
/// than the size of the graph. That holds when the graph changes, too, as it
/// does from one window to another: see `Clean`.
/// `decode` handles graphs of up to 64 * MAX_VERTEX_WORDS vertices.
const MAX_VERTEX_WORDS: usize = crate::sim::MAX_VERTICES.div_ceil(64);
/// And up to 64 times this many edges.
const MAX_EDGE_WORDS: usize = crate::sim::MAX_QUBITS.div_ceil(64);

pub struct Workspace<const V: usize, const E: usize> {
    nodes: [Node; V],
    support: [u8; E],
    fused: [u32; E],  // fully grown edges, in the order they completed
    grown: [u32; E],  // edges with support > 0: what to put back
    active: [u32; V], // roots of the clusters growing this round
    peel: [PeelNode; V],
    ends: [[End; 2]; E], // of the grown edges, see `peel`
    order: [u32; V],
    taken: [u32; V],                  // the correction: at most one edge per vertex
    touched: [u64; MAX_VERTEX_WORDS], // checks peeling must start from, see `peel`
    sorter: Sorter,
    clean: Clean,
}

/// Puts edges in order, in time that follows how many there are and nothing else:
/// not how large the graph is, and not n log n either, which for the large
/// clusters of a slow window would make it slower still.
///
/// A bit for each edge, and a bit for each word of those that isn't zero. Reading
/// them back from the top gives the edges in decreasing order. All zero between
/// uses.
struct Sorter {
    edges: [u64; MAX_EDGE_WORDS],
    words: [u64; MAX_EDGE_WORDS.div_ceil(64)],
}

impl Sorter {
    const EMPTY: Sorter = Sorter {
        edges: [0; MAX_EDGE_WORDS],
        words: [0; MAX_EDGE_WORDS.div_ceil(64)],
    };

    /// Sort `list`, the largest first. It must not have the same edge twice.
    fn sort_down(&mut self, list: &mut [u32]) {
        for &q in &*list {
            let w = q as usize / 64;
            self.edges[w] |= 1 << (q % 64);
            self.words[w / 64] |= 1 << (w % 64);
        }
        let mut n = 0;
        for i in (0..self.words.len()).rev() {
            let mut words = core::mem::take(&mut self.words[i]);
            while words != 0 {
                let top = 63 - words.leading_zeros();
                words ^= 1 << top;
                let w = i * 64 + top as usize;
                let mut edges = core::mem::take(&mut self.edges[w]);
                while edges != 0 {
                    let top = 63 - edges.leading_zeros();
                    edges ^= 1 << top;
                    list[n] = w as u32 * 64 + top;
                    n += 1;
                }
            }
        }
    }
}

/// How much of a workspace is clean, and for which boundary.
///
/// A clean vertex looks the same in every graph, except that it remembers
/// whether it is a boundary. So to go from one graph to another there's no
/// need to clean everything again: the boundary vertices of the old graph
/// become ordinary ones, those of the new graph become boundaries, and only
/// what no graph has used yet needs cleaning. A window has one boundary vertex,
/// so changing windows is two writes. (Cleaning everything took more than a
/// third as long as the decode itself, for d = 5 and 10 rounds.)
struct Clean {
    vertices: usize,        // vertices 0..vertices are clean,
    edges: usize,           // and so are edges 0..edges
    boundary: Range<usize>, // the vertices marked as boundaries
}

impl Clean {
    /// Nothing is: the workspace is new, or a decode was cut short.
    const NOTHING: Clean = Clean {
        vertices: 0,
        edges: 0,
        boundary: 0..0,
    };
}

impl<const V: usize, const E: usize> Workspace<V, E> {
    /// `const`, so krust can keep a workspace in a static.
    pub const fn new() -> Self {
        Self {
            nodes: [Node::ZERO; V],
            support: [0; E],
            fused: [0; E],
            grown: [0; E],
            active: [0; V],
            peel: [PeelNode::ZERO; V],
            ends: [[End::ZERO; 2]; E],
            order: [0; V],
            taken: [0; V],
            touched: [0; MAX_VERTEX_WORDS],
            sorter: Sorter::EMPTY,
            clean: Clean::NOTHING,
        }
    }

    /// Initialize a workspace in place at `p`, without building it on the
    /// stack (see `Scratch::init_at`).
    ///
    /// # Safety
    /// `p` must be valid for writes of `size_of::<Self>()` bytes and suitably
    /// aligned.
    pub(crate) unsafe fn init_at(p: *mut Self) {
        // Every field is a plain array of integers, bools or structs of them,
        // all valid as zero bytes. `clean` is too, but it holds a `Range`, whose
        // insides are Rust's business, so write it properly.
        core::ptr::write_bytes(p, 0, 1);
        core::ptr::addr_of_mut!((*p).clean).write(Clean::NOTHING);
    }

    /// Get the arrays ready for a graph with `nv` vertices, of which the first
    /// `nc` are checks, and `ne` edges. Returns what will be clean once the
    /// decode has put everything back. Until then `self.clean` says that nothing
    /// is, so that a decode that panics can't leave a mess for the next one.
    fn prepare(&mut self, nv: usize, nc: usize, ne: usize) -> Clean {
        let was = core::mem::replace(&mut self.clean, Clean::NOTHING);

        // 1. What no graph has used yet. That's everything the first time, and
        //    nothing from then on, unless a larger graph comes along.
        if was.vertices == 0 {
            self.touched.fill(0);
            self.sorter = Sorter::EMPTY;
        }
        for v in was.vertices..nv {
            self.nodes[v] = Node::singleton(v, usize::MAX); // not a boundary yet
            self.peel[v] = PeelNode::CLEAN;
        }
        if was.edges < ne {
            self.support[was.edges..ne].fill(0);
        }

        // 2. The boundary. Nothing to do if it's the same vertices as before.
        if was.boundary != (nc..nv) {
            for v in was.boundary {
                self.nodes[v].boundary = false;
            }
            for v in nc..nv {
                self.nodes[v].boundary = true;
            }
        }

        Clean {
            vertices: was.vertices.max(nv),
            edges: was.edges.max(ne),
            boundary: nc..nv,
        }
    }
}

impl<const V: usize, const E: usize> Default for Workspace<V, E> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Node {
    parent: u32,
    size: u32,
    parity: bool,
    boundary: bool,
    // The cluster's frontier: a linked list, threaded through the
    // vertices, of the cluster's vertices that may still have edges that
    // aren't fully grown (see `grow`). fhead/ftail are meaningful at
    // roots only; fnext links a vertex to the next one in its list.
    fhead: u32,
    ftail: u32,
    fnext: u32,
    queued: bool, // already in the next round's active list (`grow`)
}

impl Node {
    const ZERO: Node = Node {
        parent: 0,
        size: 0,
        parity: false,
        boundary: false,
        fhead: 0,
        ftail: 0,
        fnext: 0,
        queued: false,
    };

    /// Vertex v as a cluster of its own, with no defect: the clean state.
    /// Vertices >= n_checks are boundaries.
    fn singleton(v: usize, n_checks: usize) -> Node {
        Node {
            parent: v as u32,
            size: 1,
            parity: false,
            boundary: v >= n_checks,
            // a singleton's frontier is itself
            fhead: v as u32,
            ftail: v as u32,
            fnext: NONE,
            queued: false,
        }
    }
}

pub(crate) struct Clusters<'a> {
    nodes: &'a mut [Node], // len = number of vertices
}

impl<'a> Clusters<'a> {
    /// Vertices >= n_checks are boundaries; `defects` lists the fired checks.
    #[cfg(test)]
    pub fn new(nodes: &'a mut [Node], n_checks: usize, defects: &[u32]) -> Self {
        for (v, node) in nodes.iter_mut().enumerate() {
            *node = Node::singleton(v, n_checks);
        }
        Self::from_clean(nodes, defects)
    }

    /// Like `new`, for nodes that are already all singletons (clean).
    fn from_clean(nodes: &'a mut [Node], defects: &[u32]) -> Self {
        for &d in defects {
            nodes[d as usize].parity = true;
        }
        Self { nodes }
    }

    /// The root of v's cluster. Every vertex passed on the way gets its
    /// grandparent as its parent, so the next search is shorter.
    ///
    /// It goes one step up before it asks whether it is there yet. Nearly always
    /// v is a root (its own parent) or a child of one, and which of the two is
    /// anybody's guess; but after one step the answer is yes for both.
    pub fn find(&mut self, mut v: usize) -> usize {
        assert!(v < self.nodes.len());
        loop {
            let parent = at(self.nodes, v).parent as usize;
            let grandparent = at(self.nodes, parent).parent as usize;
            at_mut(self.nodes, v).parent = grandparent as u32;
            if grandparent == parent {
                return parent;
            }
            v = grandparent;
        }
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
        // the merged cluster's frontier: rb's list joins the end of ra's
        if rb_copy.fhead != NONE {
            if self.nodes[ra].fhead == NONE {
                self.nodes[ra].fhead = rb_copy.fhead;
            } else {
                let tail = self.nodes[ra].ftail as usize;
                self.nodes[tail].fnext = rb_copy.fhead;
            }
            self.nodes[ra].ftail = rb_copy.ftail;
        }
        ra
    }

    pub fn is_active(&mut self, v: usize) -> bool {
        let r = self.find(v);
        self.is_active_root(r)
    }

    /// Like `is_active`, for a vertex already known to be a root.
    fn is_active_root(&self, r: usize) -> bool {
        self.nodes[r].parity && !self.nodes[r].boundary
    }

    /// Remove v from root r's frontier. `prev` is the vertex before v in
    /// the list (NONE if v is first), `next` the one after (NONE if last).
    fn unlink(&mut self, r: usize, prev: u32, v: u32, next: u32) {
        debug_assert_eq!(self.nodes[v as usize].fnext, next);
        if prev == NONE {
            self.nodes[r].fhead = next;
        } else {
            self.nodes[prev as usize].fnext = next;
        }
        if next == NONE {
            self.nodes[r].ftail = prev;
        }
    }
}

/// Grow active clusters by half-edges until none can grow.
/// support[q]: 0 = untouched, 1 = half grown, 2 = fully grown (in a cluster).
///
/// Each round has two stages. Grow: every vertex in an active cluster adds
/// half an edge to each of its edges that isn't fully grown, so an edge
/// gains one half per endpoint in an active cluster. Merge: every edge that
/// reached two halves fuses the clusters at its ends.
///
/// The obvious way to do the grow stage is to scan every edge and check
/// its endpoints (that's `grow_dense`, kept in the tests as the reference),
/// but after the first round or two most clusters are neutral or touch a
/// boundary, so most of that scan finds nothing to do. Here, only active
/// clusters are visited, and in each only the vertices on its frontier:
/// the ones that may still have unfinished edges. The increments are
/// exactly the full scan's, so the grown edges, and therefore the
/// correction, are identical; a round just costs the size of the active
/// clusters' frontiers instead of the size of the graph.
///
/// Invariants: every vertex is in exactly one frontier list, its
/// cluster's, and that list holds every vertex of the cluster that has an
/// edge not fully grown (it may also hold some that don't any more: those
/// are dropped the next time the list is walked).
///
/// `support` must start all 0. Returns (f, k): `fused[..f]` lists every
/// fully grown edge and `grown[..k]` every edge with support > 0.
///
/// What happens to an edge depends on how far it has grown, and a processor
/// guesses that wrong a good part of the time. A wrong guess costs about 15
/// cycles on a Cortex-A72, more than all the work there is to do. So the
/// innermost loop has no branch: it writes each edge at the end of both lists,
/// and then moves an end along only if the edge belongs there. If not, the next
/// one overwrites it. That takes room for one edge more than the graph has.
fn grow(
    g: &DecodingGraph,
    c: &mut Clusters,
    defects: &[u32],
    support: &mut [u8],
    fused: &mut [u32],
    grown: &mut [u32],
    active: &mut [u32],
) -> (usize, usize) {
    let (mut n_fused, mut n_grown) = (0, 0);
    // every defect starts out as an active cluster of its own
    let mut n_active = 0;
    for &d in defects {
        if c.is_active(d as usize) {
            active[n_active] = d;
            n_active += 1;
        }
    }
    for round in 0.. {
        assert!(round <= 2 * g.n_qubits(), "grow did not terminate");
        if n_active == 0 {
            break;
        }

        // grow stage (no unions yet, so every r is still a root)
        let round_start = n_fused;
        let grown_before = n_grown + n_fused;
        for &r in &active[..n_active] {
            let r = r as usize;
            let (mut prev, mut v) = (NONE, c.nodes[r].fhead);
            while v != NONE {
                let next = c.nodes[v as usize].fnext;
                let first = n_grown;
                for &q in g.incident(v as usize) {
                    let sq = at_mut(support, q as usize);
                    let before = *sq;
                    *sq = before + (before < 2) as u8;
                    // Neither list can overflow: an edge joins each at most once.
                    *at_mut(grown, n_grown) = q;
                    n_grown += (before == 0) as usize;
                    *at_mut(fused, n_fused) = q;
                    n_fused += (before == 1) as usize;
                }
                if n_grown > first {
                    prev = v; // v has an edge that is only half grown now
                } else {
                    // all of v's edges are fully grown, and support never
                    // goes down, so v can leave the frontier for good
                    c.unlink(r, prev, v, next);
                }
                v = next;
            }
        }
        if n_grown + n_fused == grown_before {
            break; // active clusters left, but none can grow
        }

        // merge stage
        for &q in &fused[round_start..n_fused] {
            let [u, v] = g.edges[q as usize];
            c.union(u as usize, v as usize);
        }

        // Next round's active clusters. An edge is only completed by a
        // vertex in an active cluster, so every merge involves an active
        // cluster, and every cluster that's active now contains one that
        // was active before: its root is find(r) for some old r.
        let mut n = 0;
        for i in 0..n_active {
            let r = c.find(active[i] as usize);
            if c.is_active_root(r) && !c.nodes[r].queued {
                c.nodes[r].queued = true;
                active[n] = r as u32; // n <= i: safe to compact in place
                n += 1;
            }
        }
        for &r in &active[..n] {
            c.nodes[r as usize].queued = false;
        }
        n_active = n;
    }
    (n_fused, n_grown)
}

// // 3. Peeling: turn the grown region into a correction
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct PeelNode {
    /// The first of this vertex's `End`s, and the End by which the search got here
    /// from its parent (NONE for a root).
    first: u32,
    parent: u32,
    visited: bool,
    defect: bool,
}

impl PeelNode {
    const ZERO: PeelNode = PeelNode {
        first: 0,
        parent: 0,
        visited: false,
        defect: false,
    };
    /// The clean state: no grown edges, no parent, not visited, no defect.
    const CLEAN: PeelNode = PeelNode {
        first: NONE,
        parent: NONE,
        visited: false,
        defect: false,
    };
}

/// One end of a grown edge, as `peel` sees it. The i-th edge has two, numbered 2i
/// and 2i + 1, so `end ^ 1` is the other end of the same edge.
#[derive(Clone, Copy)]
struct End {
    to: u32,   // the vertex at the other end
    next: u32, // the next End at this vertex, or NONE
}

impl End {
    const ZERO: End = End { to: 0, next: 0 };
}

/// Turn the grown edges into a correction: build a spanning forest of them,
/// then push every defect up its tree to the root (or into a boundary).
///
/// The forest is the one a breadth-first search over the whole graph would
/// build when it tries the boundaries as roots first and then the checks
/// in increasing order, and takes each vertex's grown edges in increasing
/// order. Every tree gets the same root and the same edges.
///
/// But nothing here looks at the whole graph, or even at all the edges of the
/// vertices involved. A window of the d = 5 memory experiment typically has two
/// or three grown edges, while 190 edges touch its boundary. So the grown edges
/// get lists of their own, one for each vertex (of `End`s), and the search
/// follows only those.
///
/// As roots, it tries every boundary, but only checks that can be one: the
/// smaller end of a grown edge, or a defect. The other checks would be trees of
/// their own, which change nothing. A bitset (`touched`, all zero on entry and
/// on return) yields them in order without sorting.
///
/// `nodes` must be clean. Leaves `fused` sorted, the largest first. Returns
/// (n, m): `taken[..m]` is the correction, a list of edges, each once, and
/// `order[..n]` every vertex the search visited, each once: exactly the vertices
/// whose state this decode changed (the members of every cluster with a defect
/// or a grown edge, and the boundaries).
#[allow(clippy::too_many_arguments)]
fn peel(
    g: &DecodingGraph,
    touched: &mut [u64],
    sorter: &mut Sorter,
    fused: &mut [u32],
    ends: &mut [[End; 2]],
    defects: &[u32],
    nodes: &mut [PeelNode],
    order: &mut [u32],
    taken: &mut [u32],
) -> (usize, usize) {
    let mut mark = |v: u32| touched[v as usize / 64] |= 1 << (v % 64);
    for &d in defects {
        nodes[d as usize].defect = true; // mark the fired checks
        mark(d);
    }

    // 1. The lists. Each edge goes to the front of two of them, so taking the
    //    edges in decreasing order leaves the lists in increasing order.
    sorter.sort_down(fused);
    let ends = &mut ends[..fused.len()];
    for (i, (pair, &q)) in ends.iter_mut().zip(&*fused).enumerate() {
        let [u, v] = *at(g.edges, q as usize);
        mark(u.min(v));
        let mut push = |x: u32, to: u32, end: usize| End {
            to,
            next: core::mem::replace(&mut at_mut(nodes, x as usize).first, end as u32),
        };
        *pair = [push(u, v, 2 * i), push(v, u, 2 * i + 1)];
    }
    let ends = ends.as_flattened();

    // 2. The search. order[head..tail] is the queue; afterwards order[..tail] is
    //    the visit order. Boundaries are tried as roots first, so a cluster
    //    touching a boundary is rooted there.
    let nc = g.n_checks();
    let (mut head, mut tail) = (0, 0);
    let mut tree = |s: usize| {
        if nodes[s].visited {
            return; // in a tree already
        }
        nodes[s].visited = true;
        order[tail] = s as u32;
        tail += 1;
        while head < tail {
            let mut i = at(nodes, *at(order, head) as usize).first;
            head += 1;
            while i != NONE {
                let End { to, next } = *at(ends, i as usize);
                let node = at_mut(nodes, to as usize);
                if !node.visited {
                    node.visited = true;
                    node.parent = i;
                    *at_mut(order, tail) = to; // each vertex once: there's room
                    tail += 1;
                }
                i = next;
            }
        }
    };
    for b in nc..g.n_vertices() {
        tree(b);
    }
    for (w, word) in touched[..nc.div_ceil(64)].iter_mut().enumerate() {
        let mut bits = core::mem::take(word); // read and clear
        while bits != 0 {
            let v = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            tree(v); // if that's a boundary, it has been visited
        }
    }

    // 3. From the leaves up, each defect takes the edge to its parent and moves
    //    there. Roots have no edge to pass it along, and boundaries absorb it.
    //
    //    About half the vertices do nothing, in no pattern a processor could
    //    guess, so this doesn't branch on it: a vertex that does nothing "takes"
    //    an edge that the next one overwrites, and "moves" no defect to itself.
    let mut m = 0;
    for &v in order[..tail].iter().rev() {
        let node = *at(nodes, v as usize);
        let takes = node.defect & (node.parent != NONE) & !g.is_boundary(v as usize);
        // `parent` is the End at the parent; the one here is its other half, and
        // leads there. (Which End doesn't matter if v takes nothing.)
        let i = if takes { node.parent as usize } else { 0 };
        let up = ends.get(i ^ 1).map_or(v, |end| end.to);
        let p = if takes { up } else { v };
        taken[m] = fused.get(i / 2).copied().unwrap_or(NONE);
        m += takes as usize;
        at_mut(nodes, v as usize).defect ^= takes; // v is now satisfied
        at_mut(nodes, p as usize).defect ^= takes; // the defect moves up
    }

    // boundary bits past the checks' words weren't read: clear them too
    touched[nc.div_ceil(64)..g.n_vertices().div_ceil(64)].fill(0);

    debug_assert!(
        order[..tail]
            .iter()
            .all(|&v| g.is_boundary(v as usize) || !nodes[v as usize].defect),
        "peel: unmatched defect at a check"
    );
    (tail, m)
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
    correction.fill(0);
    for &q in decode_list(g, ws, defects) {
        flip(correction, q as usize);
    }
}

/// The same, with the correction as a list of edges, in no particular order. It
/// is usually a handful, so a list is less to clear and to go through than a bit
/// for every edge there is.
pub fn decode_list<'a, const V: usize, const E: usize>(
    g: &DecodingGraph,
    ws: &'a mut Workspace<V, E>,
    defects: &[u32],
) -> &'a [u32] {
    let (nv, ne) = (g.n_vertices(), g.n_qubits());
    assert!(
        nv <= V && ne < E,
        "decode: graph too large for the workspace"
    );
    assert!(
        nv <= 64 * MAX_VERTEX_WORDS && ne <= 64 * MAX_EDGE_WORDS,
        "decode: graph too large"
    );
    assert!(
        g.has_incidence(),
        "decode: call with_incidence on the graph first"
    );
    let clean = ws.prepare(nv, g.n_checks(), ne);

    let mut c = Clusters::from_clean(&mut ws.nodes[..nv], defects);
    let (n_fused, n_grown) = grow(
        g,
        &mut c,
        defects,
        &mut ws.support[..ne],
        &mut ws.fused[..ne + 1],
        &mut ws.grown[..ne + 1],
        &mut ws.active[..nv],
    );
    let (n_touched, n_taken) = peel(
        g,
        &mut ws.touched,
        &mut ws.sorter,
        &mut ws.fused[..n_fused],
        &mut ws.ends[..ne],
        defects,
        &mut ws.peel[..nv],
        &mut ws.order[..nv],
        &mut ws.taken[..nv],
    );

    // Put back what this decode changed. Cluster and peel state changed
    // only in the clusters that grew or held a defect, and peeling visited
    // exactly their vertices; support changed only at the edges in `grown`.
    for &v in &ws.order[..n_touched] {
        let v = v as usize;
        ws.nodes[v] = Node::singleton(v, g.n_checks());
        ws.peel[v] = PeelNode::CLEAN;
    }
    for &q in &ws.grown[..n_grown] {
        ws.support[q as usize] = 0;
    }
    ws.clean = clean;
    &ws.taken[..n_taken]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The original grow: a full scan of the edges every round. Kept as
    /// the reference that `grow` must match exactly.
    fn grow_dense(g: &DecodingGraph, c: &mut Clusters, support: &mut [u8], fused: &mut [u32]) {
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
        let (mut start, mut inc) = ([0; 7], [0; 10]);
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical)
            .with_incidence(&mut start, &mut inc);

        let mut nodes = [Node::default(); 6];
        let mut c = Clusters::new(&mut nodes, g.n_checks(), &[0, 2]);
        let mut support = [0u8; 5];
        let (mut fused, mut grown) = ([0u32; 6], [0u32; 6]);
        let mut active = [0u32; 6];
        let (nf, ng) = grow(
            &g,
            &mut c,
            &[0, 2],
            &mut support,
            &mut fused,
            &mut grown,
            &mut active,
        );

        assert_eq!(support, [2, 2, 2, 2, 0]); // q4 never touched
        let (mut f, mut gr) = (fused[..nf].to_vec(), grown[..ng].to_vec());
        f.sort();
        gr.sort();
        assert_eq!((f, gr), (vec![0, 1, 2, 3], vec![0, 1, 2, 3]));
        for v in 0..6 {
            assert!(!c.is_active(v));
        }
    }

    // TODO: by hand, test single defect on check 3

    /// Owns a graph's buffers so tests can build one in a line.
    struct TestGraph {
        code: crate::sim::Code,
        d: usize,
        edges: Vec<[u32; 2]>,
        logical: Vec<u32>,
        start: Vec<u32>,
        inc: Vec<u32>,
    }

    impl TestGraph {
        fn new(code: crate::sim::Code, d: usize) -> Self {
            let (nq, nl) = match code {
                crate::sim::Code::Repetition => (d, 1),
                crate::sim::Code::Surface => (d * d, d),
            };
            Self {
                code,
                d,
                edges: vec![[0; 2]; nq],
                logical: vec![0; nl],
                start: vec![],
                inc: vec![0; 2 * nq],
            }
        }

        fn graph(&mut self) -> DecodingGraph<'_> {
            let g = match self.code {
                crate::sim::Code::Repetition => {
                    DecodingGraph::repetition(self.d, &mut self.edges, &mut self.logical)
                }
                crate::sim::Code::Surface => {
                    DecodingGraph::rotated_surface(self.d, &mut self.edges, &mut self.logical)
                }
            };
            self.start = vec![0; g.n_vertices() + 1];
            g.with_incidence(&mut self.start, &mut self.inc)
        }
    }

    /// Every vertex's incidence list is exactly the edges with it as an
    /// endpoint, in increasing order.
    #[test]
    fn incidence_lists() {
        use crate::sim::Code::*;
        for (code, d) in [
            (Repetition, 2),
            (Repetition, 5),
            (Surface, 3),
            (Surface, 13),
        ] {
            let mut tg = TestGraph::new(code, d);
            let g = tg.graph();
            assert!(g.has_incidence());
            let mut total = 0;
            for v in 0..g.n_vertices() {
                let expect: Vec<u32> = (0..g.n_qubits() as u32)
                    .filter(|&q| g.edges[q as usize].contains(&(v as u32)))
                    .collect();
                assert_eq!(g.incident(v), &expect[..], "{code:?} d={d} vertex {v}");
                total += expect.len();
            }
            assert_eq!(total, 2 * g.n_qubits());
        }
    }

    /// Walk root r's frontier list.
    fn frontier(c: &Clusters, r: usize) -> Vec<u32> {
        let mut out = vec![];
        let mut v = c.nodes[r].fhead;
        while v != NONE {
            out.push(v);
            v = c.nodes[v as usize].fnext;
        }
        if let Some(&last) = out.last() {
            assert_eq!(c.nodes[r].ftail, last, "tail out of date");
        }
        out
    }

    /// union joins frontier lists, so a cluster's list holds all its
    /// vertices, each once, including after an empty list is joined.
    #[test]
    fn union_joins_frontiers() {
        let mut buf = [Node::default(); 6];
        let mut c = setup(&mut buf);
        assert_eq!(frontier(&c, 3), [3]); // singletons start as themselves
        let r = c.union(0, 1);
        let r = c.union(r, 2);
        let mut f = frontier(&c, r);
        f.sort();
        assert_eq!(f, [0, 1, 2]);
        // a cluster whose frontier was emptied joins without breaking the list
        c.unlink(3, NONE, 3, NONE);
        assert_eq!(frontier(&c, 3), []);
        let r = c.union(3, r);
        let mut f = frontier(&c, r);
        f.sort();
        assert_eq!(f, [0, 1, 2]);
        // and joining onto an empty list takes the other list whole
        c.unlink(4, NONE, 4, NONE);
        let r2 = c.union(4, 5);
        assert_eq!(frontier(&c, r2), [5]);
        assert_eq!(c.union(r, r), c.find(r)); // self-union changes nothing
        let r0 = c.find(0);
        let mut f = frontier(&c, r0);
        f.sort();
        assert_eq!(f, [0, 1, 2]);
    }

    /// The sparse grow fully grows exactly the same edges as the full
    /// scan, shot for shot, across codes, distances and error rates
    /// (including rates far above threshold, where clusters get large).
    #[test]
    fn sparse_grow_matches_dense() {
        use crate::sim::Code::*;
        let cases = [
            (Repetition, 3, 2000),
            (Repetition, 8, 2000),
            (Repetition, 101, 300),
            (Surface, 3, 2000),
            (Surface, 5, 2000),
            (Surface, 7, 1000),
            (Surface, 13, 500),
            (Surface, 31, 100),
        ];
        let mut rng = crate::rng::XorShift64::new(7);
        for (code, d, shots) in cases {
            let mut tg = TestGraph::new(code, d);
            let g = tg.graph();
            let (nv, ne) = (g.n_vertices(), g.n_qubits());
            for p_ppm in [10_000u64, 50_000, 100_000, 200_000, 400_000] {
                for _ in 0..shots {
                    let mut errors = vec![0u64; crate::words(ne)];
                    for q in 0..ne {
                        if rng.next_u64() % 1_000_000 < p_ppm {
                            flip(&mut errors, q);
                        }
                    }
                    let mut syndrome = vec![0u64; crate::words(nv)];
                    g.syndrome(&errors, &mut syndrome);
                    let mut dl = vec![0u32; nv];
                    let k = crate::defects(&syndrome, g.n_checks(), &mut dl);
                    let dl = &dl[..k];

                    let mut nodes_a = vec![Node::default(); nv];
                    let mut ca = Clusters::new(&mut nodes_a, g.n_checks(), dl);
                    let (mut sa, mut fa) = (vec![0u8; ne], vec![0u32; ne]);
                    grow_dense(&g, &mut ca, &mut sa, &mut fa);

                    let mut nodes_b = vec![Node::default(); nv];
                    let mut cb = Clusters::new(&mut nodes_b, g.n_checks(), dl);
                    let (mut sb, mut fb) = (vec![0u8; ne], vec![0u32; ne + 1]);
                    let (mut gb, mut active) = (vec![0u32; ne + 1], vec![0u32; nv]);
                    let (nf, ng) = grow(&g, &mut cb, dl, &mut sb, &mut fb, &mut gb, &mut active);

                    assert_eq!(sa, sb, "{code:?} d={d} p={p_ppm} ppm defects {dl:?}");
                    // fused and grown list exactly the edges at 2 and at > 0
                    let mut f = fb[..nf].to_vec();
                    f.sort();
                    let mut gr = gb[..ng].to_vec();
                    gr.sort();
                    let at = |pred: fn(u8) -> bool| -> Vec<u32> {
                        (0..ne as u32).filter(|&q| pred(sb[q as usize])).collect()
                    };
                    assert_eq!(f, at(|x| x == 2));
                    assert_eq!(gr, at(|x| x > 0));
                    // and the clusters agree: same partition, parity, boundary
                    for v in 0..nv {
                        let (ra, rb) = (ca.find(v), cb.find(v));
                        assert_eq!(ca.is_active(v), cb.is_active(v));
                        assert_eq!(ca.nodes[ra].size, cb.nodes[rb].size);
                    }
                }
            }
        }
    }

    /// The original peel, which visits the whole graph: every vertex reset,
    /// adjacency built by scanning every edge, every vertex tried as a
    /// root. Kept as the reference that `peel` must match exactly.
    fn peel_full(g: &DecodingGraph, support: &[u8], defects: &[u32], correction: &mut [u64]) {
        let nv = g.n_vertices();
        let mut nodes = vec![PeelNode::CLEAN; nv];
        let mut parent_edge = vec![NONE; nv];
        for &d in defects {
            nodes[d as usize].defect = true;
        }
        correction.fill(0);
        let mut adj: Vec<Vec<usize>> = vec![vec![]; nv];
        for (q, &[u, v]) in g.edges.iter().enumerate() {
            if support[q] == 2 {
                adj[u as usize].push(q);
                adj[v as usize].push(q);
            }
        }
        let mut order = vec![];
        let mut head = 0;
        for s in (g.n_checks()..nv).chain(0..g.n_checks()) {
            if nodes[s].visited {
                continue;
            }
            nodes[s].visited = true;
            order.push(s);
            while head < order.len() {
                let x = order[head];
                head += 1;
                for &q in &adj[x] {
                    let [u, v] = g.edges[q];
                    let y = if u as usize == x {
                        v as usize
                    } else {
                        u as usize
                    };
                    if !nodes[y].visited {
                        parent_edge[y] = q as u32;
                        nodes[y].visited = true;
                        order.push(y);
                    }
                }
            }
        }
        for &v in order.iter().rev() {
            let q = parent_edge[v];
            if q == NONE || g.is_boundary(v) || !nodes[v].defect {
                continue;
            }
            flip(correction, q as usize);
            nodes[v].defect = false;
            let [a, b] = g.edges[q as usize];
            let p = if a as usize == v { b } else { a } as usize;
            nodes[p].defect ^= true;
        }
    }

    /// The correction by the full-graph method, all of it the obvious way: fresh
    /// clusters, full-scan growth, full peel. What `decode` must give.
    pub(crate) fn decode_full(g: &DecodingGraph, defects: &[u32]) -> Vec<u64> {
        let (nv, ne) = (g.n_vertices(), g.n_qubits());
        let mut correction = vec![0u64; crate::words(ne)];
        let mut nodes = vec![Node::default(); nv];
        let mut c = Clusters::new(&mut nodes, g.n_checks(), defects);
        let (mut support, mut fused) = (vec![0u8; ne], vec![0u32; ne]);
        grow_dense(g, &mut c, &mut support, &mut fused);
        peel_full(g, &support, defects, &mut correction);
        correction
    }

    /// `decode_list` as a bitset. No edge may be in the list twice.
    pub(crate) fn as_bits(list: &[u32], n_edges: usize) -> Vec<u64> {
        let mut bits = vec![0u64; crate::words(n_edges)];
        for &q in list {
            assert!(!crate::get(&bits, q as usize), "edge {q} is listed twice");
            flip(&mut bits, q as usize);
        }
        bits
    }

    /// Whether the workspace is clean, and ready for g: what `decode` must
    /// leave. Everything it claims is clean must be, also past the end of g.
    fn is_clean<const V: usize, const E: usize>(ws: &Workspace<V, E>, g: &DecodingGraph) -> bool {
        let (nv, nc, ne) = (g.n_vertices(), g.n_checks(), g.n_qubits());
        let c = &ws.clean;
        (c.vertices >= nv && c.edges >= ne && c.boundary == (nc..nv))
            && (0..c.vertices).all(|v| {
                let boundary = c.boundary.contains(&v);
                ws.nodes[v] == Node::singleton(v, if boundary { v } else { usize::MAX })
            })
            && ws.support[..c.edges].iter().all(|&x| x == 0)
            && ws.peel[..c.vertices].iter().all(|p| *p == PeelNode::CLEAN)
            && ws.touched.iter().all(|&w| w == 0)
            && ws
                .sorter
                .edges
                .iter()
                .chain(&ws.sorter.words)
                .all(|&w| w == 0)
    }

    /// `decode`, which reuses its workspace and only visits what each shot
    /// touches, gives exactly the correction of the full-graph method
    /// (fresh clusters, full-scan growth, full peel), shot for shot, and
    /// leaves the workspace clean. Codes and distances alternate on one
    /// workspace, so going from one graph to another is exercised too, in both
    /// directions: larger and smaller.
    #[test]
    fn decode_matches_full_method() {
        use crate::sim::Code::*;
        let cases = [
            (Repetition, 3, 1000),
            (Surface, 5, 1000),
            (Repetition, 101, 200),
            (Surface, 13, 500),
            (Surface, 3, 1000),
            (Surface, 31, 50),
            (Surface, 13, 200), // smaller again: only the boundary moves
        ];
        let mut ws = Box::new(Workspace::<1026, 1024>::new());
        let mut rng = crate::rng::XorShift64::new(11);
        for (code, d, shots) in cases {
            let mut tg = TestGraph::new(code, d);
            let g = tg.graph();
            let (nv, ne) = (g.n_vertices(), g.n_qubits());
            for p_ppm in [0u64, 10_000, 50_000, 100_000, 200_000, 400_000] {
                for _ in 0..shots {
                    let mut errors = vec![0u64; crate::words(ne)];
                    for q in 0..ne {
                        if rng.next_u64() % 1_000_000 < p_ppm {
                            flip(&mut errors, q);
                        }
                    }
                    let mut syndrome = vec![0u64; crate::words(nv)];
                    g.syndrome(&errors, &mut syndrome);
                    let mut dl = vec![0u32; nv];
                    let k = crate::defects(&syndrome, g.n_checks(), &mut dl);
                    let dl = &dl[..k];

                    let want = decode_full(&g, dl);
                    let mut got = vec![!0u64; crate::words(ne)]; // garbage in
                    decode(&g, &mut ws, dl, &mut got);
                    assert_eq!(got, want, "{code:?} d={d} p={p_ppm} ppm defects {dl:?}");
                    assert!(is_clean(&ws, &g), "{code:?} d={d}: workspace left dirty");
                }
            }
        }
    }

    /// The worked example: errors on q1, q2 of d=5 fire checks 0 and 2;
    /// UF must return exactly {q1, q2}.
    /// A workspace can go from any graph to any other, shot by shot, as it does
    /// between the windows of an experiment, and gives what a new one would.
    /// Now and then a decode is "cut short": the arrays hold garbage, and
    /// `clean` says so.
    #[test]
    fn graphs_can_alternate() {
        use crate::sim::Code::*;
        let mut graphs = [
            TestGraph::new(Surface, 5),
            TestGraph::new(Repetition, 41),
            TestGraph::new(Surface, 7),
            TestGraph::new(Surface, 3),
            TestGraph::new(Repetition, 3),
        ];
        let mut ws = Box::new(Workspace::<130, 128>::new());
        let mut rng = crate::rng::XorShift64::new(5);
        for shot in 0..5000 {
            let g = graphs[(rng.next_u64() % 5) as usize].graph();
            let dl: Vec<u32> = (0..g.n_checks() as u32)
                .filter(|_| rng.next_u64() < u64::MAX / 8)
                .collect();
            if shot % 100 == 99 {
                ws.nodes.fill(Node::singleton(3, 0));
                ws.support.fill(1);
                ws.peel.fill(PeelNode::ZERO);
                ws.touched.fill(!0);
                ws.sorter.edges.fill(!0);
                ws.sorter.words.fill(!0);
                ws.clean = Clean::NOTHING;
            }
            let mut fresh = Box::new(Workspace::<130, 128>::new());
            let (mut got, mut want) = ([!0u64; 2], [0u64; 2]);
            let n = crate::words(g.n_qubits());
            decode(&g, &mut ws, &dl, &mut got[..n]);
            decode(&g, &mut fresh, &dl, &mut want[..n]);
            assert_eq!(got[..n], want[..n], "shot {shot}");
            assert!(is_clean(&ws, &g), "shot {shot}: workspace left dirty");
        }
    }

    #[test]
    fn decode_d5_worked_example() {
        let mut edges = [[0; 2]; 5];
        let mut logical = [0; 1];
        let (mut start, mut inc) = ([0; 7], [0; 10]);
        let g = DecodingGraph::repetition(5, &mut edges, &mut logical)
            .with_incidence(&mut start, &mut inc);

        let mut ws = Workspace::<6, 6>::new();
        let mut correction = [0u64; 1];
        decode(&g, &mut ws, &[0, 2], &mut correction);
        assert_eq!(correction, [0b00110]);
    }

    /// `Sorter` against the standard library, for lists from none to every edge.
    #[test]
    fn sorter_sorts() {
        let mut rng = crate::rng::XorShift64::new(9);
        let mut sorter = Box::new(Sorter::EMPTY);
        for n_edges in [1usize, 63, 64, 65, 1111, 4097, crate::sim::MAX_QUBITS] {
            for sparse in [1, 2, 10, 1000] {
                let mut list: Vec<u32> = (0..n_edges as u32)
                    .filter(|_| rng.next_u64().is_multiple_of(sparse))
                    .collect();
                for i in (1..list.len()).rev() {
                    list.swap(i, rng.next_u64() as usize % (i + 1));
                }
                let mut want = list.clone();
                want.sort_by(|a, b| b.cmp(a));
                sorter.sort_down(&mut list);
                assert_eq!(list, want, "{n_edges} edges, 1 in {sparse}");
                assert!(sorter.edges.iter().chain(&sorter.words).all(|&w| w == 0));
            }
        }
    }

    /// `decode` against the full-graph method on graphs that no code would have.
    /// Repetition and surface codes never show it some things that windows do:
    /// a boundary that a great many edges touch, checks with far more than 4
    /// edges, two edges between the same two vertices. These graphs have them
    /// all, in every combination, and also checks with no edges and up to three
    /// boundaries. One workspace serves for all of them.
    #[test]
    fn decode_matches_full_method_on_any_graph() {
        let mut rng = crate::rng::XorShift64::new(21);
        let mut below = |n: usize| (rng.next_u64() % n as u64) as usize;
        let mut ws = Box::new(Workspace::<128, 700>::new());
        let (mut parallel, mut busiest, mut largest) = (0, 0, 0);
        for round in 0..400 {
            let nc = 2 + below(120);
            let nv = nc + 1 + below(3);
            let ne = 1 + below(if round % 4 == 0 { 40 } else { 600 });
            let to_boundary = [0, 5, 30, 80][below(4)]; // percent of the edges
            let edges: Vec<[u32; 2]> = (0..ne)
                .map(|_| {
                    let u = below(nc);
                    let v = if below(100) < to_boundary {
                        nc + below(nv - nc)
                    } else {
                        (u + 1 + below(nc - 1)) % nc // any check but u
                    };
                    if below(2) == 0 { [u, v] } else { [v, u] }.map(|x| x as u32)
                })
                .collect();
            let (mut start, mut inc) = (vec![0; nv + 1], vec![0; 2 * ne]);
            let g = DecodingGraph {
                n_vertices: nv,
                n_checks: nc,
                edges: &edges,
                logical: &[],
                inc_start: &[],
                inc: &[],
            }
            .with_incidence(&mut start, &mut inc);
            let distinct: std::collections::HashSet<_> =
                edges.iter().map(|&[u, v]| (u.min(v), u.max(v))).collect();
            parallel += ne - distinct.len();
            busiest = busiest.max((nc..nv).map(|b| g.incident(b).len()).max().unwrap());

            for one_in in [2, 5, 20, 100] {
                for _ in 0..5 {
                    let mut errors = vec![0u64; crate::words(ne)];
                    (0..ne)
                        .filter(|_| below(one_in) == 0)
                        .for_each(|q| flip(&mut errors, q));
                    let mut syndrome = vec![0u64; crate::words(nv)];
                    g.syndrome(&errors, &mut syndrome);
                    let mut dl = vec![0u32; nc];
                    let k = crate::defects(&syndrome, nc, &mut dl);
                    let got = as_bits(decode_list(&g, &mut ws, &dl[..k]), ne);
                    assert_eq!(got, decode_full(&g, &dl[..k]), "round {round}");
                    assert!(is_clean(&ws, &g), "round {round}: workspace left dirty");
                    largest = largest.max(got.iter().map(|w| w.count_ones()).sum());
                }
            }
        }
        // That the graphs were as advertised, and the corrections not trivial.
        assert!(parallel > 1000 && busiest > 200 && largest > 30);
    }

    // TODO(test, P3): the same comparison at one large distance (surface 63,
    // say), so `touched` spans many words.
}
