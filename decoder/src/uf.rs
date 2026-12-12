
#[derive(Clone, Copy, Default)]
pub(crate) struct Node {
    parent: u32,
    size: u32,
    parity: bool,
    boundary: bool,
}

pub(crate) struct Clusters<'a> {
    nodes: &'a mut [Node],   // len = number of vertices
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
        return self.nodes[r].parity && !self.nodes[r].boundary
    }

}

// // 2. Growth: grow active clusters by half-edges until none are active
// fn grow(g: &DecodingGraph, c: &mut Clusters) -> [u8; MAX_QUBITS]   // support per edge
// {

// }
// // 3. Peeling: turn the grown region into a correction
// fn peel(g: &DecodingGraph, support: &[u8; MAX_QUBITS], syndrome: u64) -> u64
// {

// }

// // 4. The public entry point
// pub fn decode(g: &DecodingGraph, syndrome: u64) -> u64 {
//     let mut c = Clusters::new(g.n_vertices(), g.n_checks(), syndrome);
//     let support = grow(g, &mut c);
//     peel(g, &support, syndrome)
// }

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
}
