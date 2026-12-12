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
    pub fn new(nodes: &'a mut [Node], n_checks: usize, defects: &[u32]) -> Self
    pub fn find(&mut self, v: usize) -> usize
    pub fn union(&mut self, a: usize, b: usize) -> usize
    pub fn is_active(&mut self, v: usize) -> bool
}

// 2. Growth: grow active clusters by half-edges until none are active
fn grow(g: &DecodingGraph, c: &mut Clusters) -> [u8; MAX_QUBITS]   // support per edge
{

}
// 3. Peeling: turn the grown region into a correction
fn peel(g: &DecodingGraph, support: &[u8; MAX_QUBITS], syndrome: u64) -> u64
{

}

// 4. The public entry point
pub fn decode(g: &DecodingGraph, syndrome: u64) -> u64 {
    let mut c = Clusters::new(g.n_vertices(), g.n_checks(), syndrome);
    let support = grow(g, &mut c);
    peel(g, &support, syndrome)
}
