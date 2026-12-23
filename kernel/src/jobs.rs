use crate::println;
use crate::qec::{self, Code};
use crate::stats;
use kcore::ringbuf::RingBuffer;

#[derive(Clone, Copy)]
pub enum JobKind {
    Nop, // do nothing: measures pure queue overhead
    #[allow(dead_code)]
    Spin(u32), // busy-loop n iterations: a known amount of work
    PrintTest(u32),
    /// A whole `decode` run on core 1 (the shell's `decode1`): the same
    /// experiment as `decode`, on the core that never takes interrupts.
    /// Per-decode times go to stats::DECODE; the failure count comes back
    /// in JobResult::value.
    Decode {
        code: Code,
        d: u32,
        p_ppm: u32,
        n: u32,
        seed: u64,
        warmup: u32,
    },
    /// The decoder side of a `stream` run: decode shots from
    /// qec::CHANNEL as core 0 publishes them. Due-to-correction times
    /// go to stats::LATENCY, decode times to stats::DECODE; the failure
    /// count comes back in JobResult::value.
    Stream {
        code: Code,
        d: u32,
        n: u32,
        warmup: u32,
    },
    /// The first decoder of an `mstream` run (cores 2 and 3 are the
    /// others): decode shots from qec::POOL until core 0 has released them
    /// all. The number of shots this core decoded comes back in
    /// JobResult::value.
    PoolDecode {
        code: Code,
        d: u32,
    },
    /// Core 1's part in a `wstream` run: decode the windows of its own logical
    /// qubit. Its counts and times go to qec's statics for core 1.
    Windows,
    /// Core 1's part in a `noise` run: watch for gaps.
    Noise,
}

#[derive(Clone, Copy)]
pub struct Job {
    pub id: u32,
    pub kind: JobKind,
}

#[derive(Clone, Copy)]
pub struct JobResult {
    pub id: u32,
    pub start: u64, // counter value when core 1 began the job
    pub end: u64,   // counter value when it finished
    pub value: u64, // what the job computed (Decode: logical failures; else 0)
}

// Producer: core 0 (shell). Consumer: core 1 (worker loop).
pub static JOBS: RingBuffer<Job, 64> = RingBuffer::new();
// Producer: core 1. Consumer: core 0.
pub static RESULTS: RingBuffer<JobResult, 64> = RingBuffer::new();

pub fn submit(job: Job) -> bool {
    JOBS.push(job)
} // false = queue full
pub fn collect() -> Option<JobResult> {
    RESULTS.pop()
}

/// Run a job (on core 1); returns its result value.
pub fn run(kind: JobKind) -> u64 {
    match kind {
        JobKind::Nop => 0,
        JobKind::Spin(n) => {
            for i in 0..n {
                core::hint::black_box(i);
            }
            0
        }
        JobKind::PrintTest(n) => {
            for i in 0..n {
                println!("core 1: line {}", i);
            }
            0
        }
        JobKind::Decode {
            code,
            d,
            p_ppm,
            n,
            seed,
            warmup,
        } => {
            let mut h = stats::DECODE.lock();
            h.reset();
            qec::run(
                code,
                d as usize,
                p_ppm as u64,
                n as u64,
                seed,
                warmup as u64,
                &mut h,
            )
        }
        JobKind::PoolDecode { code, d } => qec::pool_decode(1, code, d as usize),
        JobKind::Windows => {
            qec::decode_windows(1);
            0
        }
        JobKind::Noise => {
            crate::noise::run(1);
            0
        }
        JobKind::Stream { code, d, n, warmup } => {
            let mut lat = stats::LATENCY.lock();
            let mut dec = stats::DECODE.lock();
            lat.reset();
            dec.reset();
            qec::consume(
                code,
                d as usize,
                n as u64,
                warmup as u64,
                &mut lat,
                &mut dec,
            )
        }
    }
}
