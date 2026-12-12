
pub struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    /// Creates a new generator. Panics if the seed is 0.
    pub fn new(seed: u64) -> Self {
        assert!(seed != 0, "XorShift64 seed cannot be zero");
        Self { state: seed }
    }

    /// Generates the next pseudo-random 64-bit integer.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }
}
