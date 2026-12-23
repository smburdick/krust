//! The `noise` command: does anything ever stop a core? See decoder/src/noise.rs,
//! which does the watching.

use crate::read_sysreg;
use crate::smp::MAX_CORES;
use crate::sync::SpinLock;
use crate::timer::now;
use core::sync::atomic::{AtomicU64, Ordering};
use decoder::noise::{watch, Watch};

/// What each core saw.
pub static WATCHES: [SpinLock<Watch>; MAX_CORES] =
    [const { SpinLock::new(Watch::new()) }; MAX_CORES];

/// The run: when it begins and ends, by the counter, and the shortest gap that
/// counts, in ticks. Published with the run, like COUNT in qec.rs.
static FROM: AtomicU64 = AtomicU64::new(0);
static UNTIL: AtomicU64 = AtomicU64::new(0);
static THRESHOLD: AtomicU64 = AtomicU64::new(0);

/// Before a run, and before any core starts.
pub fn prepare(seconds: u64, threshold: u64) {
    let freq = read_sysreg!("CNTFRQ_EL0");
    let from = now() + freq / 100; // time for all cores to get there
    FROM.store(from, Ordering::Relaxed);
    UNTIL.store(from + seconds * freq, Ordering::Relaxed);
    THRESHOLD.store(threshold, Ordering::Relaxed);
}

/// This core's part. Its interrupts must be masked, as they are while decoding.
pub fn run(core: usize) {
    let mut w = WATCHES[core].lock();
    w.reset();
    watch(
        FROM.load(Ordering::Relaxed),
        UNTIL.load(Ordering::Relaxed),
        THRESHOLD.load(Ordering::Relaxed),
        &mut w,
        now,
        || 0, // no tasks here
    );
}
