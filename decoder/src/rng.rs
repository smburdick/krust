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

#[cfg(test)]
mod tests {
    use super::*;

    /// The first numbers for seed 1, worked out apart from this code, with the three shifts
    /// (13, 7, 17). krust, Linux and FreeRTOS decode the same shots only because
    /// they draw the same numbers. If the generator changed, every known answer
    /// would break at once, and nothing but this would say why.
    #[test]
    fn the_first_numbers() {
        let mut rng = XorShift64::new(1);
        let got: Vec<u64> = (0..3).map(|_| rng.next_u64()).collect();
        assert_eq!(got, [0x40822041, 0x100041060c011441, 0x9b1e842f6e862629]);
    }

    #[test]
    #[should_panic(expected = "seed cannot be zero")]
    fn seed_zero() {
        XorShift64::new(0); // would give nothing but zeros
    }
}
