//! The decoder experiment as a C library (`libqecbench.a`, see
//! `qecbench.h`), for running it under operating systems other than krust
//! and Linux: the FreeRTOS and NuttX benchmarks in bench/freertos and
//! bench/nuttx, and later any RTOS.
//!
//! Built for the same target as krust (aarch64-unknown-none-softfloat) with
//! the workspace's release profile, the decoder (`decoder::decode` and all
//! it calls) is the same compiler output as in krust: same rustc, flags and
//! source. The loop around it (`decoder::sim::run`) is compiled from the
//! same source too, differing only in the clock it inlines. The library also
//! carries Rust's `memset`, `memcpy` and friends (compiler_builtins, as in
//! krust), as weak symbols: a C library linked with it takes precedence;
//! without one (the FreeRTOS build) the whole program uses these.
//!
//! The clock is part of the library too: on AArch64 it reads the generic
//! timer's virtual counter exactly as krust and the Linux bench do. Other
//! hosts (for testing the library) must provide one with
//! `qecbench_set_clock`.
//!
//! One run at a time: the ~95 KB of state (decoder scratch memory and
//! histogram) is static, so the caller needs no big stack or heap.
//!
//! Streaming (`qecbench_stream_*`, krust's `stream` command): one CPU plays
//! the hardware, publishing syndromes on a schedule, and another decodes
//! them as they arrive. The two sides have their own static state (~430 KB
//! in all, most of it the 64-shot channel between them) and their own
//! locks, as they run at the same time.

#![no_std]

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void, CStr};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use decoder::hist::Histogram;
use decoder::sim::{self, Code, Scratch};
use decoder::stream::{self, Channel, ProducerReport};

/// Results of the last run, for `qecbench_report`.
#[derive(Clone, Copy)]
struct Last {
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    fails: u64,
}

struct State {
    scratch: Scratch,
    hist: Histogram,
    last: Option<Last>,
}

/// Static state with its own lock: every entry point that touches it
/// claims `busy` first and gives up (returns QECBENCH_EBUSY) if it can't.
struct Guarded<T> {
    busy: AtomicBool,
    v: UnsafeCell<T>,
}
// SAFETY: `busy` gives one caller at a time the only reference.
unsafe impl<T> Sync for Guarded<T> {}

impl<T> Guarded<T> {
    const fn new(v: T) -> Self {
        Self {
            busy: AtomicBool::new(false),
            v: UnsafeCell::new(v),
        }
    }

    /// Run `f` with exclusive access, or return QECBENCH_EBUSY.
    fn with(&self, f: impl FnOnce(&mut T) -> c_int) -> c_int {
        if self
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return QECBENCH_EBUSY;
        }
        // SAFETY: `busy` gives this call the only reference.
        let r = f(unsafe { &mut *self.v.get() });
        self.busy.store(false, Ordering::Release);
        r
    }
}

static STATE: Guarded<State> = Guarded::new(State {
    scratch: Scratch::new(),
    hist: Histogram::new(),
    last: None,
});

fn with_state(f: impl FnOnce(&mut State) -> c_int) -> c_int {
    STATE.with(f)
}

// Return codes (keep in sync with qecbench.h).
const QECBENCH_OK: c_int = 0;
const QECBENCH_ECODE: c_int = -1;
const QECBENCH_ERANGE: c_int = -2;
const QECBENCH_EBUSY: c_int = -3;
const QECBENCH_ECLOCK: c_int = -4;
const QECBENCH_ENORUN: c_int = -5;
const QECBENCH_EWRITE: c_int = -6;

// -- the clock ------------------------------------------------------------

/// The ARM generic timer, read exactly as krust (timer::now) and the Linux
/// bench (clock::now) read it: `isb` first, so the read can't happen
/// early. Works at EL1 (krust, FreeRTOS, NuttX) and at EL0 under Linux.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn counter() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nostack)) };
    v
}

#[cfg(target_arch = "aarch64")]
fn counter_freq() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) v, options(nomem, nostack, preserves_flags))
    };
    v
}

/// A clock set with qecbench_set_clock (0 = none: use the counter).
static CLOCK: AtomicUsize = AtomicUsize::new(0);
static CLOCK_FREQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn user_clock() -> Option<extern "C" fn() -> u64> {
    match CLOCK.load(Ordering::Acquire) {
        0 => None,
        // SAFETY: only ever stored from a valid `extern "C" fn() -> u64`.
        f => Some(unsafe { core::mem::transmute::<usize, extern "C" fn() -> u64>(f) }),
    }
}

/// Use `now` (ticking at `freq` Hz) instead of the built-in counter, or go
/// back to the counter if `now` is NULL. For testing on non-ARM hosts; on
/// AArch64 leave it alone, so the timing code is the same as krust's.
#[no_mangle]
pub extern "C" fn qecbench_set_clock(now: Option<extern "C" fn() -> u64>, freq: u64) {
    CLOCK_FREQ.store(freq, Ordering::Relaxed);
    CLOCK.store(now.map_or(0, |f| f as usize), Ordering::Release);
}

/// The clock the runs use, in ticks (0 if there is none).
#[no_mangle]
pub extern "C" fn qecbench_now() -> u64 {
    if let Some(f) = user_clock() {
        return f();
    }
    #[cfg(target_arch = "aarch64")]
    return counter();
    #[cfg(not(target_arch = "aarch64"))]
    return 0;
}

/// The clock's frequency in Hz (0 if there is no clock).
#[no_mangle]
pub extern "C" fn qecbench_freq() -> u64 {
    if user_clock().is_some() {
        return CLOCK_FREQ.load(Ordering::Relaxed);
    }
    #[cfg(target_arch = "aarch64")]
    return counter_freq();
    #[cfg(not(target_arch = "aarch64"))]
    return 0;
}

// -- the experiment -------------------------------------------------------

/// `decode <code> <d> <p_ppm> <n> <seed> <warmup>`, as in krust: run `n`
/// timed shots after `warmup` untimed ones, decoding with union-find and
/// recording each decode's duration. Stores the number of logical failures
/// in `*failures` (if not NULL). The histogram stays in the library, for
/// qecbench_report and qecbench_dump.
///
/// # Safety
/// `code` must be a NUL-terminated string; `failures` NULL or valid.
#[no_mangle]
pub unsafe extern "C" fn qecbench_run(
    code: *const c_char,
    d: u32,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    failures: *mut u64,
) -> c_int {
    if code.is_null() {
        return QECBENCH_ECODE;
    }
    let Some(code) = CStr::from_ptr(code).to_str().ok().and_then(Code::parse) else {
        return QECBENCH_ECODE;
    };
    let d = d as usize;
    let shots = (1..=u32::MAX as u64).contains(&n); // what the histogram can count
    if !(code.valid(d) && p_ppm <= 1_000_000 && shots && seed != 0) {
        return QECBENCH_ERANGE;
    }
    if qecbench_freq() == 0 {
        return QECBENCH_ECLOCK;
    }
    with_state(|s| {
        s.hist.reset();
        s.last = None;
        let fails = match user_clock() {
            // the normal case: the counter, inlined into the timing loop
            // as krust inlines its timer::now
            #[cfg(target_arch = "aarch64")]
            None => run_with(code, d, p_ppm, n, seed, warmup, s, counter),
            #[cfg(not(target_arch = "aarch64"))]
            None => unreachable!("no clock (checked above)"),
            Some(f) => run_with(code, d, p_ppm, n, seed, warmup, s, || f()),
        };
        s.last = Some(Last {
            code,
            d,
            p_ppm,
            n,
            seed,
            warmup,
            fails,
        });
        if !failures.is_null() {
            *failures = fails;
        }
        QECBENCH_OK
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn run_with<F: FnMut() -> u64>(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    s: &mut State,
    now: F,
) -> u64 {
    sim::run(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        &mut s.scratch,
        &mut s.hist,
        now,
    )
}

/// The default number of warm-up shots (krust's and the bench's default).
#[no_mangle]
pub extern "C" fn qecbench_default_warmup() -> u64 {
    sim::DEFAULT_WARMUP
}

// -- streaming ------------------------------------------------------------

/// The arguments of a stream run, as each side saw them.
#[derive(Clone, Copy, PartialEq)]
struct StreamRun {
    code: Code,
    d: usize,
    n: u64,
    warmup: u64,
}

struct ProducerState {
    scratch: Scratch,
    /// The last finished run: its arguments, p, seed, period (ns, ticks)
    /// and what the producer saw.
    last: Option<(StreamRun, u64, u64, u64, u64, ProducerReport)>,
}

struct ConsumerState {
    scratch: Scratch,
    latency: Histogram,
    decode: Histogram,
    /// The last finished run and its logical failures.
    last: Option<(StreamRun, u64)>,
}

/// Syndromes between the two sides: 64 shots of ~4 KB, as in krust.
static CHANNEL: Channel<64> = Channel::new();
static PRODUCER: Guarded<ProducerState> = Guarded::new(ProducerState {
    scratch: Scratch::new(),
    last: None,
});
static CONSUMER: Guarded<ConsumerState> = Guarded::new(ConsumerState {
    scratch: Scratch::new(),
    latency: Histogram::new(),
    decode: Histogram::new(),
    last: None,
});

/// Check a stream run's arguments; the parsed code or an error code.
///
/// # Safety
/// `code` must be NULL or a NUL-terminated string.
unsafe fn stream_args(code: *const c_char, d: u32, n: u64) -> Result<(Code, usize), c_int> {
    if code.is_null() {
        return Err(QECBENCH_ECODE);
    }
    let Some(code) = CStr::from_ptr(code).to_str().ok().and_then(Code::parse) else {
        return Err(QECBENCH_ECODE);
    };
    let d = d as usize;
    if !(code.can_stream(d) && (1..=u32::MAX as u64).contains(&n)) {
        return Err(QECBENCH_ERANGE);
    }
    if qecbench_freq() == 0 {
        return Err(QECBENCH_ECLOCK);
    }
    Ok((code, d))
}

/// The hardware side of `stream <code> <d> <p_ppm> <n> <seed> <period_ns>`:
/// publish `warmup` warm-up shots and then `n` timed ones, one due every
/// `period_ns` nanoseconds (0: as fast as the decoder takes them), sampled
/// exactly as qecbench_run samples them. Returns when the last shot is
/// published. Run it on one CPU and qecbench_stream_consume, with the same
/// code, d, n and warmup, on another; either may start first.
///
/// # Safety
/// `code` must be a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn qecbench_stream_produce(
    code: *const c_char,
    d: u32,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period_ns: u64,
) -> c_int {
    let (code, d) = match stream_args(code, d, n) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if !(p_ppm <= 1_000_000 && seed != 0) {
        return QECBENCH_ERANGE;
    }
    let period = (period_ns as u128 * qecbench_freq() as u128 / 1_000_000_000) as u64;
    PRODUCER.with(|s| {
        s.last = None;
        if CHANNEL.in_flight() != 0 {
            // shots left from an earlier run whose consumer gave up
            return QECBENCH_EBUSY;
        }
        let rep = match user_clock() {
            #[cfg(target_arch = "aarch64")]
            None => stream::produce(
                code,
                d,
                p_ppm,
                n,
                seed,
                warmup,
                period,
                &mut s.scratch,
                &CHANNEL,
                counter,
            ),
            #[cfg(not(target_arch = "aarch64"))]
            None => unreachable!("no clock (checked above)"),
            Some(f) => stream::produce(
                code,
                d,
                p_ppm,
                n,
                seed,
                warmup,
                period,
                &mut s.scratch,
                &CHANNEL,
                || f(),
            ),
        };
        let run = StreamRun { code, d, n, warmup };
        s.last = Some((run, p_ppm, seed, period_ns, period, rep));
        QECBENCH_OK
    })
}

/// The decoder side of a stream run: decode `warmup` + `n` shots of `code`
/// at distance `d` as they arrive, recording each timed shot's latency
/// (from when it was due to its correction) and decode time. Stores the number of logical
/// failures in `*failures` (if not NULL). Polls; returns when every shot
/// is decoded, so it waits for the producer as long as it takes.
///
/// # Safety
/// `code` must be a NUL-terminated string; `failures` NULL or valid.
#[no_mangle]
pub unsafe extern "C" fn qecbench_stream_consume(
    code: *const c_char,
    d: u32,
    n: u64,
    warmup: u64,
    failures: *mut u64,
) -> c_int {
    let (code, d) = match stream_args(code, d, n) {
        Ok(a) => a,
        Err(e) => return e,
    };
    CONSUMER.with(|s| {
        s.last = None;
        s.latency.reset();
        s.decode.reset();
        let ConsumerState {
            scratch,
            latency,
            decode,
            ..
        } = s;
        let fails = match user_clock() {
            #[cfg(target_arch = "aarch64")]
            None => stream::consume(
                code, d, n, warmup, scratch, &CHANNEL, latency, decode, counter,
            ),
            #[cfg(not(target_arch = "aarch64"))]
            None => unreachable!("no clock (checked above)"),
            Some(f) => stream::consume(
                code,
                d,
                n,
                warmup,
                scratch,
                &CHANNEL,
                latency,
                decode,
                || f(),
            ),
        };
        s.last = Some((StreamRun { code, d, n, warmup }, fails));
        if !failures.is_null() {
            *failures = fails;
        }
        QECBENCH_OK
    })
}

/// Both sides of the last stream run, if both finished the same run.
fn with_stream(f: impl FnOnce(&ProducerState, &ConsumerState) -> c_int) -> c_int {
    PRODUCER.with(|p| {
        CONSUMER.with(|c| match (p.last, c.last) {
            (Some((a, ..)), Some((b, _))) if a == b => f(p, c),
            _ => QECBENCH_ENORUN,
        })
    })
}

/// Write the last stream run's results line for line as krust's `stream`
/// prints them, except the route of the syndromes (which CPUs, which
/// conditions): that is for the caller to say.
#[no_mangle]
pub extern "C" fn qecbench_stream_report(write: WriteFn, ctx: *mut c_void) -> c_int {
    let freq = qecbench_freq();
    with_stream(|p, c| {
        let (run, p_ppm, seed, period_ns, period, rep) = p.last.unwrap();
        let fails = c.last.unwrap().1;
        let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq as u128) as u64;
        let mut w = Out { write, ctx };
        let r = (|| {
            writeln!(
                w,
                "{} d={} p={} ppm n={} seed={} warmup={}",
                run.code.name(),
                run.d,
                p_ppm,
                run.n,
                seed,
                run.warmup
            )?;
            writeln!(
                w,
                "stream: one syndrome every {} ns ({} ticks)",
                period_ns, period
            )?;
            writeln!(
                w,
                "logical failures: {} ({} ppm)",
                fails,
                fails * 1_000_000 / run.n
            )?;
            c.latency.report(&mut w, "latency", freq)?;
            c.decode.report(&mut w, "decode", freq)?;
            writeln!(
                w,
                "producer: {} shots more than a period late (latest {} ns), {} waited for a free slot, at most {} in flight",
                rep.late,
                ns(rep.max_late),
                rep.blocked,
                rep.max_in_flight
            )?;
            writeln!(
                w,
                "throughput: {} shots in {} ms ({} per second)",
                run.n,
                ns(rep.elapsed) / 1_000_000,
                if rep.elapsed > 0 {
                    run.n as u128 * freq as u128 / rep.elapsed as u128
                } else {
                    0
                }
            )
        })();
        if r.is_ok() {
            QECBENCH_OK
        } else {
            QECBENCH_EWRITE
        }
    })
}

/// Write the last stream run's latency and decode-time histograms as CSV
/// (krust's `hist latency` and `hist`).
#[no_mangle]
pub extern "C" fn qecbench_stream_dump(write: WriteFn, ctx: *mut c_void) -> c_int {
    let freq = qecbench_freq();
    with_stream(|_, c| {
        let mut w = Out { write, ctx };
        match c
            .latency
            .dump(&mut w, "latency", freq)
            .and_then(|()| c.decode.dump(&mut w, "decode", freq))
        {
            Ok(()) => QECBENCH_OK,
            Err(_) => QECBENCH_EWRITE,
        }
    })
}

// -- output ---------------------------------------------------------------

/// `write(ctx, text, len)`: append `len` bytes of text (not NUL-terminated)
/// to the output. Returns 0 on success.
pub type WriteFn = extern "C" fn(ctx: *mut c_void, text: *const c_char, len: usize) -> c_int;

struct Out {
    write: WriteFn,
    ctx: *mut c_void,
}

impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        match (self.write)(self.ctx, s.as_ptr().cast(), s.len()) {
            0 => Ok(()),
            _ => Err(fmt::Error),
        }
    }
}

/// Write the last run's results exactly as krust's `decode` prints them:
/// the experiment line, the logical failures, and the latency summary.
#[no_mangle]
pub extern "C" fn qecbench_report(write: WriteFn, ctx: *mut c_void) -> c_int {
    let freq = qecbench_freq();
    with_state(|s| {
        let Some(l) = s.last else {
            return QECBENCH_ENORUN;
        };
        let mut w = Out { write, ctx };
        let r = (|| {
            writeln!(
                w,
                "{} d={} p={} ppm n={} seed={} warmup={}",
                l.code.name(),
                l.d,
                l.p_ppm,
                l.n,
                l.seed,
                l.warmup
            )?;
            writeln!(
                w,
                "logical failures: {} ({} ppm)",
                l.fails,
                l.fails * 1_000_000 / l.n
            )?;
            s.hist.report(&mut w, "decode", freq)
        })();
        if r.is_ok() {
            QECBENCH_OK
        } else {
            QECBENCH_EWRITE
        }
    })
}

/// Write the last run's whole histogram as CSV, the format of krust's
/// `hist` command and the bench's `--dump` (what bench/plot.py reads).
#[no_mangle]
pub extern "C" fn qecbench_dump(write: WriteFn, ctx: *mut c_void) -> c_int {
    let freq = qecbench_freq();
    with_state(|s| {
        if s.last.is_none() {
            return QECBENCH_ENORUN;
        }
        match s.hist.dump(&mut Out { write, ctx }, "decode", freq) {
            Ok(()) => QECBENCH_OK,
            Err(_) => QECBENCH_EWRITE,
        }
    })
}

// -- panics ---------------------------------------------------------------

extern "C" {
    /// Provided by the program using the library: print the message
    /// (`len` bytes, not NUL-terminated) and stop. Must not return.
    fn qecbench_panic(msg: *const c_char, len: usize) -> !;
}

/// A fixed buffer for the panic message (no allocator here).
struct Buf {
    b: [u8; 256],
    n: usize,
}

impl fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let k = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut b = Buf { b: [0; 256], n: 0 };
    let _ = write!(b, "qecbench: {info}");
    unsafe { qecbench_panic(b.b.as_ptr().cast(), b.n) }
}

// TODO(test, P2): nothing tests this library: `test = false`, and CI only runs
// clippy on it. A small C or Rust program that links it could check that
// qecbench_run gives the golden counts; that every error code comes back when
// it should; that the codes match qecbench.h; and that qecbench_report prints
// what krust's `decode` prints, which is copied by hand in three places.
