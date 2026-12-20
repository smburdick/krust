//! QEC decoding experiments on krust. The experiment itself (sampling,
//! union-find, checking, timing) is `decoder::sim`, shared with the Linux
//! bench so both run identical code; krust supplies the clock and memory.

use crate::stats::Histogram;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicU64, Ordering};
use decoder::pool::{self, Pool, Times};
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

// -- mstream: one producer, several decoder cores ------------------------

/// Shots of an `mstream` run: 64 in flight at most, decoded in place by
/// whichever decoder core takes each one.
pub static POOL: Pool<64> = Pool::new();

/// Working memory of the decoder cores 1, 2 and 3 in an `mstream` run,
/// used only for a core whose arena couldn't be mapped at boot.
static WORKER_SCRATCH: [SpinLock<Scratch>; 3] = [const { SpinLock::new(Scratch::new()) }; 3];

/// Where each decoder core's Scratch lives in its cache-colored arena
/// (virtual address), set at boot by `use_arena`; 0 = no arena.
static ARENA_SCRATCH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Put decoder core `core`'s (1..=3) mstream Scratch at `va`, the start of
/// its arena, which must be at least `size_of::<Scratch>()` bytes. Call once
/// per core, at boot, before the secondary cores start.
pub fn use_arena(core: usize, va: u64) {
    // Safety: the arena is mapped, page-aligned, big enough (checked by the
    // caller) and used by nothing else; only core `core` touches it later.
    unsafe { Scratch::init_at(va as *mut Scratch) };
    ARENA_SCRATCH[core - 1].store(va, Ordering::Release);
}

/// The `mstream` run cores 2 and 3 should join: core 0 fills it in and
/// bumps `generation`; each idle core sees the new generation and, if the
/// run uses it, decodes until the run ends, then counts itself `exited`.
struct Run {
    generation: AtomicU64,
    code: AtomicU64, // 0: repetition, 1: surface
    d: AtomicU64,
    cores: AtomicU64, // decoder cores in the run: 1..=3
    exited: AtomicU64,
}

static RUN: Run = Run {
    generation: AtomicU64::new(0),
    code: AtomicU64::new(0),
    d: AtomicU64::new(0),
    cores: AtomicU64::new(0),
    exited: AtomicU64::new(0),
};

/// The decoder side of an `mstream` run on `core` (1..=3): decode shots
/// from POOL until core 0 says stop. Returns the shots this core decoded.
pub fn pool_decode(core: usize, code: Code, d: usize) -> u64 {
    let va = ARENA_SCRATCH[core - 1].load(Ordering::Acquire);
    if va != 0 {
        // Safety: only core `core` ever uses its arena, and a core runs one
        // pool_decode at a time, so this is the only reference to it.
        let scratch = unsafe { &mut *(va as *mut Scratch) };
        decode_shots(core, code, d, scratch)
    } else {
        decode_shots(core, code, d, &mut WORKER_SCRATCH[core - 1].lock())
    }
}

fn decode_shots(core: usize, code: Code, d: usize, scratch: &mut Scratch) -> u64 {
    pool::decode_worker(
        code,
        d,
        core - 1,
        scratch,
        &POOL,
        crate::timer::now,
        core::hint::spin_loop,
    )
}

/// Cores 2 and 3, for good: sleep (WFE, no interrupts) until core 0
/// announces an `mstream` run, join it if it uses this core, repeat.
pub fn worker_loop(core: usize) -> ! {
    let mut seen = RUN.generation.load(Ordering::Acquire);
    loop {
        let g = RUN.generation.load(Ordering::Acquire);
        if g == seen {
            // Core 0 sends an event (SEV) after each announcement; a
            // spurious wake-up just loops.
            unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
            continue;
        }
        seen = g;
        if core as u64 <= RUN.cores.load(Ordering::Relaxed) {
            let code = if RUN.code.load(Ordering::Relaxed) == 0 {
                Code::Repetition
            } else {
                Code::Surface
            };
            pool_decode(core, code, RUN.d.load(Ordering::Relaxed) as usize);
            RUN.exited.fetch_add(1, Ordering::Release);
        }
    }
}

/// Announce an `mstream` run of `code` at distance `d` to cores 2..=cores
/// (core 1 is started separately, through the job queue).
pub fn start_workers(code: Code, d: usize, cores: usize) {
    RUN.code
        .store((code == Code::Surface) as u64, Ordering::Relaxed);
    RUN.d.store(d as u64, Ordering::Relaxed);
    RUN.cores.store(cores as u64, Ordering::Relaxed);
    RUN.exited.store(0, Ordering::Relaxed);
    RUN.generation.fetch_add(1, Ordering::Release); // publishes the above
    unsafe { core::arch::asm!("dsb ish", "sev", options(nomem, nostack)) };
}

/// Cores 2 and up that have finished the current run.
pub fn workers_exited() -> u64 {
    RUN.exited.load(Ordering::Acquire)
}

/// The hardware side of an `mstream` run (core 0): publish `warmup` + `n`
/// shots into POOL, one every `period` counter ticks, and release them in
/// order as the decoder cores finish them. Returns the producer's report
/// and the logical failures.
#[allow(clippy::too_many_arguments)]
pub fn produce_pool(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
    latency: &mut Histogram,
    decoded: &mut Histogram,
    decode_time: &mut Histogram,
) -> (ProducerReport, u64) {
    let mut scratch = SCRATCH.lock();
    pool::produce(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        period,
        &mut scratch,
        &POOL,
        Times {
            latency,
            decoded,
            decode_time,
        },
        crate::timer::now,
    )
}
