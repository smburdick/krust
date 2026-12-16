//! QEC decoding experiments on krust. The experiment itself (sampling,
//! union-find, checking, timing) is `decoder::sim`, shared with the Linux
//! bench so both run identical code; krust supplies the clock and memory.

use crate::stats::Histogram;
use crate::sync::SpinLock;
use decoder::sim::Scratch;
use decoder::stream::{self, Channel, ProducerReport};

pub use decoder::sim::Code;

/// The experiment's working memory (~76 KB: graph, decoder workspace,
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

/// Syndromes on their way from core 0 to core 1 in a `stream` run: 64
/// shots of ~4 KB (the defect list has room for every check).
pub static CHANNEL: Channel<64> = Channel::new();

/// Core 1's working memory for `stream` (core 0's is SCRATCH).
static CONSUMER_SCRATCH: SpinLock<Scratch> = SpinLock::new(Scratch::new());

/// The hardware side of a `stream` run (core 0): publish `warmup` + `n`
/// shots on CHANNEL, one every `period` counter ticks.
#[allow(clippy::too_many_arguments)]
pub fn produce(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
) -> ProducerReport {
    let mut scratch = SCRATCH.lock();
    stream::produce(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        period,
        &mut scratch,
        &CHANNEL,
        crate::timer::now,
    )
}

/// The decoder side of a `stream` run (core 1): decode shots from CHANNEL
/// as they arrive. Returns the number of logical failures.
pub fn consume(
    code: Code,
    d: usize,
    n: u64,
    warmup: u64,
    latency: &mut Histogram,
    decode_time: &mut Histogram,
) -> u64 {
    let mut scratch = CONSUMER_SCRATCH.lock();
    stream::consume(
        code,
        d,
        n,
        warmup,
        &mut scratch,
        &CHANNEL,
        latency,
        decode_time,
        crate::timer::now,
    )
}
