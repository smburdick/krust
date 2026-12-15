//! QEC decoding experiments on krust. The experiment itself (sampling,
//! union-find, checking, timing) is `decoder::sim`, shared with the Linux
//! bench so both run identical code; krust supplies the clock and memory.

use crate::stats::Histogram;
use crate::sync::SpinLock;
use decoder::sim::Scratch;

pub use decoder::sim::Code;

/// The experiment's working memory (~60 KB: graph, decoder workspace,
/// per-shot buffers). Far too big for a 16 KB kernel stack, so it lives
/// here. One run at a time; a run on core 1 would get its own.
static SCRATCH: SpinLock<Scratch> = SpinLock::new(Scratch::new());

/// Run `n` shots of `code` at distance `d` and error rate `p_ppm` parts per
/// million, after `warmup` untimed ones, timing each decode with the
/// generic timer. Returns the number of logical failures; per-decode times
/// go into `hist`.
pub fn run(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    hist: &mut Histogram,
) -> u64 {
    let mut scratch = SCRATCH.lock();
    decoder::sim::run(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        &mut scratch,
        hist,
        crate::timer::now,
    )
}
