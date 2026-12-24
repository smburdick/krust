//! Work for a core that isn't decoding.
//!
//! The cores share the L2 cache and the memory, so decoders slow down when something
//! else runs next to them, on any operating system. `Load` is that something: it
//! changes one word in every cache line of a block four times as large as the Pi 4's
//! L2 cache, over and over, and so keeps taking room and memory bandwidth away. Few
//! real programs are such bad neighbours. krust and the bench run the same one, so
//! that what differs between them is the operating system and not the work.
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const BYTES: usize = 4 << 20;
const LINE: usize = 64 / 8; // words in a cache line
const LINES: usize = BYTES / 64;
/// Lines between two looks at whether to stop.
const STRIDE: usize = 256;

/// 4 MB, so it lives in a static.
pub struct Load {
    words: [AtomicU64; BYTES / 8],
    wanted: AtomicBool,
    running: AtomicBool,
    lines: AtomicU64,
    ticks: AtomicU64,
}

/// What a `Load` got done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    /// Cache lines read and written.
    pub lines: u64,
    pub ticks: u64,
}

impl Load {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Load {
            words: [const { AtomicU64::new(0) }; BYTES / 8],
            wanted: AtomicBool::new(false),
            running: AtomicBool::new(false),
            lines: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
        }
    }

    /// Before the core that will `run` it is told to.
    pub fn prepare(&self) {
        self.running.store(true, Ordering::Relaxed);
        self.wanted.store(true, Ordering::Release);
    }

    /// Keep this core busy until another one calls `stop`.
    pub fn run(&self, now: impl Fn() -> u64) {
        let start = now();
        let (mut line, mut lines) = (0, 0);
        while self.wanted.load(Ordering::Acquire) {
            for l in line..line + STRIDE {
                let word = &self.words[l * LINE];
                word.store(word.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            }
            line = (line + STRIDE) % LINES;
            lines += STRIDE as u64;
        }
        self.lines.store(lines, Ordering::Relaxed);
        self.ticks.store(now() - start, Ordering::Relaxed);
        self.running.store(false, Ordering::Release); // publishes both
    }

    /// Stop it, wait until it has, and say what it did.
    pub fn stop(&self, relax: impl Fn()) -> Done {
        self.wanted.store(false, Ordering::Release);
        while self.running.load(Ordering::Acquire) {
            relax();
        }
        Done {
            lines: self.lines.load(Ordering::Relaxed),
            ticks: self.ticks.load(Ordering::Relaxed),
        }
    }
}

impl Done {
    /// One line, the same on krust and Linux. `who` is the core it ran on.
    pub fn write(&self, w: &mut dyn fmt::Write, who: &str, freq: u64) -> fmt::Result {
        let bytes = self.lines as u128 * 64;
        let rate = bytes * freq as u128 / self.ticks.max(1) as u128 / 1_000_000;
        writeln!(
            w,
            "load: {who} changed a word in each cache line of {} KB, {} times over, {rate} MB/s",
            BYTES / 1024,
            self.lines / LINES as u64
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static LOAD: Load = Load::new();

    #[test]
    fn runs_until_stopped_and_again() {
        for _ in 0..2 {
            let before: u64 = LOAD.words.iter().map(|w| w.load(Ordering::Relaxed)).sum();
            LOAD.prepare();
            let clock = AtomicU64::new(0);
            let done = std::thread::scope(|s| {
                s.spawn(|| LOAD.run(|| clock.fetch_add(1000, Ordering::Relaxed)));
                std::thread::sleep(std::time::Duration::from_millis(20));
                LOAD.stop(std::thread::yield_now)
            });
            let after: u64 = LOAD.words.iter().map(|w| w.load(Ordering::Relaxed)).sum();
            assert_eq!(done.lines, after - before);
            assert_eq!(done.lines % STRIDE as u64, 0);
            assert_eq!(done.ticks, 1000);
        }
        // one word in each line, and all lines about equally often
        for (l, line) in LOAD.words.chunks(LINE).enumerate() {
            let first = LOAD.words[0].load(Ordering::Relaxed);
            assert!(
                line[0].load(Ordering::Relaxed).abs_diff(first) <= 2,
                "line {l}"
            );
            assert!(line[1..].iter().all(|w| w.load(Ordering::Relaxed) == 0));
        }
    }

    #[test]
    fn stopped_before_it_began() {
        static LATE: Load = Load::new();
        LATE.prepare();
        std::thread::scope(|s| {
            let stop = s.spawn(|| LATE.stop(std::thread::yield_now));
            while LATE.wanted.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            LATE.run(|| 5);
            assert_eq!(stop.join().unwrap(), Done { lines: 0, ticks: 0 });
        });
    }

    #[test]
    fn the_line() {
        let done = Done {
            lines: 3 * LINES as u64,
            ticks: 54_000,
        };
        let mut s = String::new();
        done.write(&mut s, "core 3", 54_000_000).unwrap();
        assert_eq!(
            s,
            "load: core 3 changed a word in each cache line of 4096 KB, 3 times over, 12582 MB/s\n"
        );
    }
}
