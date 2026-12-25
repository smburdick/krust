//! The decoder experiment under an operating system, for comparison with
//! krust. Runs `decoder::sim::run` -- the same code as krust's `decode`
//! command -- timed with the same ARM generic-timer counter, read from user
//! space. Same arguments give the same logical-failure count as krust, so
//! any difference in the latency histogram comes from the platform.
//!
//! With `--stream`, it runs krust's `mstream` instead: one thread plays the
//! hardware, publishing a syndrome every period, and `--decoders` threads
//! decode them through `decoder::pool`, the same queue and pool krust uses,
//! each thread pinned to its own CPU.
//!
//! With `--dem`, the shots come from a detector error model instead of a
//! built-in code: a file written by `tools/dem_export.py`, sampled and
//! decoded whole by `decoder::dem::run`, or with `--window`, a few rounds at
//! a time by `decoder::window::run`. With `--window` and `--stream` it runs
//! krust's `wstream`: rounds arrive on a clock, and each decoder thread decodes
//! the windows of its own logical qubits (`decoder::rounds`).
//!
//! With `--noise`, it decodes nothing. It runs krust's `noise`: threads that do
//! nothing but watch for moments when they weren't running (`decoder::noise`).
//!
//! As PID 1 (inside the initramfs `run.sh` builds) it also mounts /proc
//! and powers the machine off when it is done.

mod sys;

use decoder::counters::Counts;
use decoder::dem::{self, Dem};
use decoder::hist::Histogram;
use decoder::load::Load;
use decoder::moving::{self, Baton};
use decoder::noise::{self, Watch};
use decoder::options::{Sched, SCHED};
use decoder::pool::{self, Pool, Times};
use decoder::rounds::{self, Clock, Feed};
use decoder::shared;
use decoder::sim::{self, Code, Scratch};
use decoder::window::{self, Windows};
use std::sync::Mutex;

const USAGE: &str = "\
usage: bench <rep|surf> <d> <p_ppm> <n> <seed> [options]
       bench --dem FILE <n> <seed> [options]
       bench --noise SECONDS [options]
  rep: d in 2..=32768 (--stream: 1025)   surf: odd d in 3..=181 (--stream: 45)
  p_ppm in 0..=1000000, n in 1..=4294967295, seed != 0
  --dem FILE  decode shots of a detector error model, a file written by
              tools/dem_export.py
  --window C B  with --dem: decode in windows that each commit C rounds and
              look B rounds further; times are then per window, not per shot
  --warmup N  N untimed shots first (default 1000); with --window and --stream,
              at the start of every batch, up to a quarter of it
  --dump      print every histogram bucket as CSV, for plotting
  --cpu N     pin to CPU N            (Linux)
  --fifo      SCHED_FIFO priority 50, RT throttling off  (Linux, root)
  --mlock     lock all memory          (Linux, root)
  --contiguous  the tables and each thread's working memory in one contiguous
              piece of physical memory, as on krust. Usually Linux gives a
              program pages from anywhere, and which ones decides what the L2
              cache can hold at once     (Linux, root)
  --stream NS krust's mstream: a syndrome every NS ns (0: as fast as
              they're taken), decoded by --decoders threads as they arrive
              With --dem and --window, krust's wstream: a round every NS ns
              (at least 1), and --qubits logical qubits for each decoder
              thread
  --decoders K decoder threads for --stream, 1..=8 (default 1); with --cpu N
              the producer is pinned to CPU N and the decoders to N+1..N+K.
              On CPU 0 the producer doesn't get SCHED_FIFO, because it never
              sleeps and Linux needs that CPU: its rounds may then be late,
              which `ontime` makes up for
  --move      with --window and --stream, and at least 2 decoders: krust's
              wstream ... move. At random, the qubits stay on their threads or
              change over before each window, to see what a move costs
  --qubits Q  with --window and --stream: logical qubits for each decoder
              thread, 1..=4 (default 1)
  --all-qubits Q  or that many in all, at least one for each thread
  --busy      with --window and --stream: krust's wstream ... busy. An ordinary
              thread keeps the L2 cache and the memory busy meanwhile, on the CPU
              before the producer's
  --noise S   krust's noise: --decoders threads, pinned to CPUs N, N+1, ..
              with --cpu N, watch for S seconds for gaps of 500 ns or more in
              which they weren't running
  --count     with --window and --stream: count the decoder threads' cache
              misses and the like (Linux on ARM, root)";

struct Opts {
    code: Code, // code, d and p_ppm are unused with `dem`
    d: usize,
    p_ppm: u64,
    dem: Option<String>,            // path of a DEM file
    window: Option<(usize, usize)>, // rounds to commit, rounds of buffer
    n: u64,
    seed: u64,
    warmup: u64,
    dump: bool,
    cpu: Option<usize>,
    fifo: bool,
    mlock: bool,
    contiguous: bool,
    stream: Option<u64>, // period in ns
    decoders: usize,
    qubits: usize, // in all
    count: bool,
    moves: bool,
    busy: bool,
    noise: Option<u64>, // seconds
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let (mut pos, mut cpu, mut fifo, mut mlock) = (Vec::new(), None, false, false);
    let (mut warmup, mut dump, mut count) = (sim::DEFAULT_WARMUP, false, false);
    let (mut stream, mut decoders, mut dem, mut window) = (None, 1, None, None);
    let (mut each, mut in_all, mut noise, mut moves) = (1, None, None, false);
    let (mut contiguous, mut busy) = (false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dem" => dem = Some(it.next().ok_or("--dem needs a file")?.clone()),
            "--window" => {
                let mut rounds = || {
                    let v = it.next().ok_or("--window needs two numbers of rounds")?;
                    v.parse().map_err(|_| format!("bad number of rounds: {v}"))
                };
                window = Some((rounds()?, rounds()?));
            }
            "--warmup" => {
                let v = it.next().ok_or("--warmup needs a number of shots")?;
                warmup = v.parse().map_err(|_| format!("bad warm-up count: {v}"))?;
            }
            "--dump" => dump = true,
            "--count" => count = true,
            "--move" => moves = true,
            "--busy" => busy = true,
            "--cpu" => {
                let v = it.next().ok_or("--cpu needs a CPU number")?;
                cpu = Some(v.parse().map_err(|_| format!("bad CPU number: {v}"))?);
            }
            "--fifo" => fifo = true,
            "--mlock" => mlock = true,
            "--contiguous" => contiguous = true,
            "--stream" => {
                let v = it.next().ok_or("--stream needs a period in ns")?;
                stream = Some(v.parse().map_err(|_| format!("bad period: {v}"))?);
            }
            "--decoders" => {
                let v = it.next().ok_or("--decoders needs a number of threads")?;
                decoders = v.parse().map_err(|_| format!("bad decoder count: {v}"))?;
                if !(1..=pool::MAX_WORKERS).contains(&decoders) {
                    return Err(format!("--decoders must be 1..={}", pool::MAX_WORKERS));
                }
            }
            "--noise" => {
                let v = it.next().ok_or("--noise needs a number of seconds")?;
                let seconds = v
                    .parse()
                    .map_err(|_| format!("bad number of seconds: {v}"))?;
                if !(1..=86_400).contains(&seconds) {
                    return Err("--noise must be 1..=86400".into());
                }
                noise = Some(seconds);
            }
            "--qubits" => {
                let v = it.next().ok_or("--qubits needs a number")?;
                each = v.parse().map_err(|_| format!("bad qubit count: {v}"))?;
                if !(1..=rounds::MAX_PER_CORE).contains(&each) {
                    return Err(format!("--qubits must be 1..={}", rounds::MAX_PER_CORE));
                }
            }
            "--all-qubits" => {
                let v = it.next().ok_or("--all-qubits needs a number")?;
                in_all = Some(v.parse().map_err(|_| format!("bad qubit count: {v}"))?);
            }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}")),
            s => pos.push(s),
        }
    }
    if count && (window.is_none() || stream.is_none()) {
        return Err("--count needs --window and --stream".into());
    }
    if (each > 1 || in_all.is_some()) && (window.is_none() || stream.is_none()) {
        return Err("--qubits needs --window and --stream".into());
    }
    if each > 1 && in_all.is_some() {
        return Err("--qubits is for each decoder, --all-qubits in all: say one of them".into());
    }
    let qubits = in_all.unwrap_or(decoders * each);
    if !(decoders..=decoders * rounds::MAX_PER_CORE).contains(&qubits) {
        return Err(format!(
            "--all-qubits must be 1 to {} for each decoder",
            rounds::MAX_PER_CORE
        ));
    }
    if moves
        && (window.is_none() || stream.is_none() || decoders < 2 || qubits != decoders || count)
    {
        return Err("--move needs --window, --stream and 2 or more --decoders, \
                    and doesn't go with --qubits or --count"
            .into());
    }
    if busy && (window.is_none() || stream.is_none() || moves || cpu == Some(0)) {
        return Err(
            "--busy needs --window, --stream and a free CPU before --cpu, \
                    and doesn't go with --move"
                .into(),
        );
    }
    if window.is_some() && qubits > rounds::MAX_FEEDS {
        let most = rounds::MAX_FEEDS;
        return Err(format!("at most {most} logical qubits over all decoders"));
    }
    if window.is_some() && dem.is_none() {
        return Err("--window needs --dem".into());
    }
    let num = |s: &str| s.parse::<u64>().map_err(|_| format!("not a number: {s}"));
    let (code, d, p_ppm, n, seed) = if noise.is_some() {
        if !pos.is_empty() || dem.is_some() || stream.is_some() {
            return Err("--noise decodes nothing: it takes no experiment as an argument".into());
        }
        (Code::Surface, 3, 0, 1, 1)
    } else if dem.is_some() {
        if stream.is_some() && window.is_none() {
            return Err("--dem with --stream needs --window".into());
        }
        if stream == Some(0) {
            return Err("--stream with --window needs a period: rounds come on a clock".into());
        }
        let [n, seed] = pos[..] else {
            return Err("--dem takes 2 arguments: <n> <seed>".into());
        };
        (Code::Surface, 3, 0, num(n)?, num(seed)?)
    } else {
        let [code, d, p, n, seed] = pos[..] else {
            return Err("expected 5 arguments".into());
        };
        let code = Code::parse(code).ok_or(format!("unknown code: {code} (rep or surf)"))?;
        (code, num(d)? as usize, num(p)?, num(n)?, num(seed)?)
    };
    // no more shots than the histograms count
    let shots = (1..=u32::MAX as u64).contains(&n);
    if !(code.valid(d) && p_ppm <= 1_000_000 && shots && seed != 0) {
        return Err("argument out of range".into());
    }
    if stream.is_some() && dem.is_none() && !code.can_stream(d) {
        let most = code.max_stream_d();
        return Err(format!("--stream takes this code only up to d = {most}"));
    }
    Ok(Opts {
        code,
        d,
        p_ppm,
        dem,
        window,
        n,
        seed,
        warmup,
        dump,
        cpu,
        fifo,
        mlock,
        contiguous,
        stream,
        decoders,
        qubits,
        count,
        moves,
        busy,
        noise,
    })
}

/// The ARM generic timer, the same counter krust uses: ticks at CNTFRQ_EL0
/// (62.5 MHz under QEMU, 24 MHz on Apple silicon, 54 MHz on a Pi 4).
#[cfg(target_arch = "aarch64")]
mod clock {
    pub fn now() -> u64 {
        let v: u64;
        // isb: don't let the read happen early (same as krust's timer::now)
        unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nostack)) };
        v
    }
    pub fn freq() -> u64 {
        let v: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) v, options(nomem, nostack, preserves_flags))
        };
        v
    }
}

/// Fallback for non-ARM hosts (only useful for testing the bench itself).
#[cfg(not(target_arch = "aarch64"))]
mod clock {
    use std::sync::OnceLock;
    use std::time::Instant;
    static T0: OnceLock<Instant> = OnceLock::new();
    pub fn now() -> u64 {
        T0.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
    pub fn freq() -> u64 {
        1_000_000_000
    }
}

/// The large structs that `placed` made: where each is and its size, for
/// `print_memory`.
static PLACED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// With --contiguous, what is left of the one piece: from where to where.
static PIECE: Mutex<Option<(usize, usize)>> = Mutex::new(None);
/// Each struct starts on a page of its own, whatever the size of a page is.
const PLACE_ALIGN: usize = 16384;

/// Room for `--contiguous`: the tables, and working memory for `threads` threads.
fn reserve_contiguous(threads: usize) -> Result<(), String> {
    let room = |size: usize| size.next_multiple_of(PLACE_ALIGN);
    let len =
        room(size_of::<Dem>()) + room(size_of::<Windows>()) + threads * room(size_of::<Scratch>());
    let start = sys::contiguous(len + PLACE_ALIGN)
        .map_err(|e| format!("--contiguous: no {} KB in one piece: {e}", len / 1024))?;
    *PIECE.lock().unwrap() = Some((start as usize, start as usize + len + PLACE_ALIGN));
    Ok(())
}

/// A `T` built in place by `init_at`, for the rest of the program.
/// `Box::new(T::new())` may build it on the stack first, and the decoder's
/// structs are over a megabyte each, which overflows a thread's stack.
///
/// # Safety
/// `init_at` must initialize the whole `T` it is given.
unsafe fn placed<T>(init_at: impl FnOnce(*mut T)) -> &'static mut T {
    let layout = std::alloc::Layout::new::<T>();
    let p = match PIECE.lock().unwrap().as_mut() {
        Some((next, end)) => {
            let p = next.next_multiple_of(PLACE_ALIGN.max(layout.align()));
            *next = p + layout.size();
            assert!(*next <= *end, "--contiguous: more structs than expected");
            p as *mut T
        }
        None => std::alloc::alloc(layout) as *mut T,
    };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    init_at(p);
    PLACED.lock().unwrap().push((p as usize, layout.size()));
    &mut *p
}

/// How the large structs lie in physical memory. Without --contiguous it's up to
/// Linux, and differs from boot to boot.
fn print_memory() {
    let placed = PLACED.lock().unwrap();
    let pieces = if PIECE.lock().unwrap().is_some() {
        Some(1) // what Linux promised: it doesn't let a program look at this memory
    } else {
        placed
            .iter()
            .map(|&(at, len)| sys::physical_pieces(at, len))
            .sum()
    };
    if let Some(pieces) = pieces {
        println!(
            "bench: memory: {} structs, {} KB, in {pieces} contiguous piece{}",
            placed.len(),
            placed.iter().map(|&(_, len)| len).sum::<usize>() / 1024,
            if pieces == 1 { "" } else { "s" }
        );
    }
}

fn placed_scratch() -> &'static mut Scratch {
    // Safety: init_at initializes all of it.
    unsafe {
        placed(|p| {
            Scratch::init_at(p);
        })
    }
}

/// Read and parse a DEM file.
fn load_dem(path: &str) -> Result<&'static mut Dem, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    // Safety: init_at initializes all of it.
    let dem = unsafe {
        placed(|p| {
            Dem::init_at(p);
        })
    };
    dem.parse(&text).map_err(|e| format!("{path}: {e}"))?;
    Ok(dem)
}

/// Cut a DEM into windows.
fn cut(dem: &Dem, commit: usize, buffer: usize) -> Result<&'static mut Windows, String> {
    // Safety: init_at initializes all of it.
    let windows = unsafe {
        placed(|p| {
            Windows::init_at(p);
        })
    };
    windows
        .build(dem, commit, buffer)
        .map_err(|e| format!("--window {commit} {buffer}: {e}"))?;
    Ok(windows)
}

/// The files and tables that the options ask for.
type Loaded = (Option<&'static mut Dem>, Option<&'static mut Windows>);

fn load(o: &Opts) -> Result<Loaded, String> {
    if o.contiguous {
        reserve_contiguous(o.decoders + 1)?;
    }
    let dem = o.dem.as_deref().map(load_dem).transpose()?;
    let windows = match (&dem, o.window) {
        (Some(dem), Some((commit, buffer))) => Some(cut(dem, commit, buffer)?),
        _ => None,
    };
    if let Some(w) = &windows {
        // the histograms count in a u32
        let k = match o.stream {
            Some(_) => o.qubits,
            None => 1,
        };
        if o.n.saturating_mul((w.n_windows() * k) as u64) > u32::MAX as u64 {
            return Err("too many windows to count: at most 4294967295".into());
        }
    }
    Ok((dem, windows))
}

fn main() {
    let pid1 = sys::is_pid1();
    if pid1 {
        if let Err(e) = sys::mount_proc() {
            println!("bench: mounting /proc failed: {e}");
        }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let status = match parse(&args) {
        Ok(opts) => match load(&opts) {
            Ok((dem, windows)) => {
                run(&opts, dem.as_deref(), windows.as_deref());
                print_memory();
                0
            }
            Err(e) => {
                println!("bench: {e}");
                2
            }
        },
        Err(e) => {
            println!("bench: {e}\n{USAGE}");
            2
        }
    };

    if pid1 {
        sys::power_off(); // PID 1 must never exit: the kernel would panic
    }
    std::process::exit(status);
}

/// `dem` is the parsed `o.dem`, if one was given, and `windows` what
/// `o.window` cuts it into.
fn run(o: &Opts, dem: Option<&Dem>, windows: Option<&Windows>) {
    // -- environment ------------------------------------------------------
    if let Ok(v) = std::fs::read_to_string("/proc/version") {
        println!("bench: {}", v.trim());
    } else {
        println!(
            "bench: {} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
    }
    if let Ok(c) = std::fs::read_to_string("/proc/cmdline") {
        println!("bench: cmdline: {}", c.trim());
    }
    let freq = clock::freq();
    println!("bench: counter {} Hz", freq);

    // -- tuning (order matters: pin first, so the rest happens on that CPU)
    let mut config = Vec::new();
    if let Some(cpu) = o.cpu {
        report("pin to CPU", sys::pin_to_cpu(cpu));
        config.push(format!("cpu={cpu}"));
    }
    if o.mlock {
        report("mlockall", sys::lock_memory());
        config.push("mlock".into());
    }
    if o.contiguous {
        config.push("contiguous".into());
    }
    if o.fifo {
        report("RT throttling off", sys::disable_rt_throttling());
        // Decoder threads set their own priority (`settle`). This thread is the
        // producer then, and on CPU 0 it must leave Linux some time to run.
        if o.stream.is_some() && o.cpu == Some(0) {
            println!("bench: the producer shares CPU 0 with Linux: no SCHED_FIFO for it");
        } else {
            report("SCHED_FIFO 50", sys::set_fifo(50));
        }
        config.push("fifo".into());
    }
    if config.is_empty() {
        config.push("untuned".into());
    }
    println!("bench: config: {}", config.join(" "));

    if let Some(seconds) = o.noise {
        run_noise(o, seconds, freq);
        return;
    }
    if let Some(period_ns) = o.stream {
        match (dem, windows) {
            (Some(dem), Some(windows)) if o.moves => run_moving(o, dem, windows, period_ns, freq),
            (Some(dem), Some(windows)) => run_windows(o, dem, windows, period_ns, freq),
            _ => run_stream(o, period_ns, freq),
        }
        return;
    }

    // -- the experiment ---------------------------------------------------
    let irq_before = sys::interrupts();
    let cs_before = sys::context_switches();
    let cpu_before = sys::current_cpu();

    let scratch = placed_scratch();
    let mut hist = Box::new(Histogram::new());
    let fails = match (dem, windows) {
        (Some(dem), Some(windows)) => window::run(
            dem,
            windows,
            o.n,
            o.seed,
            o.warmup,
            scratch,
            &mut hist,
            clock::now,
        ),
        (Some(dem), None) => dem::run(dem, o.n, o.seed, o.warmup, scratch, &mut hist, clock::now),
        (None, _) => sim::run(
            o.code,
            o.d,
            o.p_ppm,
            o.n,
            o.seed,
            o.warmup,
            scratch,
            &mut hist,
            clock::now,
        ),
    };

    let cpu_after = sys::current_cpu();
    let cs_after = sys::context_switches();
    let irq_after = sys::interrupts();

    // -- results: the first lines match krust's `decode` output exactly ---
    match (dem, &o.dem) {
        (Some(dem), Some(path)) => println!(
            "{path}: {} detectors, {} edges, {} mechanisms n={} seed={} warmup={}",
            dem.n_detectors(),
            dem.n_edges(),
            dem.n_mechanisms(),
            o.n,
            o.seed,
            o.warmup
        ),
        _ => println!(
            "{} d={} p={} ppm n={} seed={} warmup={}",
            o.code.name(),
            o.d,
            o.p_ppm,
            o.n,
            o.seed,
            o.warmup
        ),
    }
    if let Some(windows) = windows {
        println!("{windows}; decode times are per window");
    }
    println!(
        "logical failures: {} ({} ppm)",
        fails,
        fails * 1_000_000 / o.n
    );
    let mut text = String::new();
    hist.report(&mut text, "decode", freq)
        .expect("formatting to a String");
    print!("{text}");

    // -- what the OS did meanwhile ----------------------------------------
    if let (Some(a), Some(b)) = (cpu_before, cpu_after) {
        println!("bench: ran on CPU {a} (start) / {b} (end)");
    }
    if let (Some((v0, i0)), Some((v1, i1))) = (cs_before, cs_after) {
        println!(
            "bench: context switches during run: {} voluntary, {} involuntary",
            v1 - v0,
            i1 - i0
        );
    }
    if let (Some(before), Some(after)) = (irq_before, irq_after) {
        print_interrupt_deltas(&before, &after);
    }

    // -- the full distribution, last so the summary above stays together --
    if o.dump {
        let mut text = String::new();
        hist.dump(&mut text, "decode", freq)
            .expect("formatting to a String");
        print!("{text}");
    }
}

/// Shots of a `--stream` run in flight: 64, as in krust's mstream.
static POOL: Pool<64> = Pool::new();

/// `--stream`: krust's `mstream`. This thread (already pinned and made
/// SCHED_FIFO by `run`, if asked) produces and releases; `o.decoders`
/// threads, pinned to the next CPUs with the same priority, decode.
fn run_stream(o: &Opts, period_ns: u64, freq: u64) {
    let period = (period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    POOL.prepare(); // before any decoder starts

    // New threads inherit this one's CPU and SCHED_FIFO priority, so each
    // starts on the producer's CPU, where a spinning SCHED_FIFO producer
    // would never let it run. So the producer blocks (sleeps) on `ready`
    // until every decoder has moved to its own CPU.
    let ready = std::sync::Arc::new(std::sync::Barrier::new(o.decoders + 1));
    let decoders: Vec<_> = (0..o.decoders)
        .map(|w| {
            let (code, d, cpu, fifo) = (o.code, o.d, o.cpu.map(|c| c + 1 + w), o.fifo);
            let ready = ready.clone();
            std::thread::spawn(move || {
                let notes = settle(cpu, fifo);
                let scratch = placed_scratch();
                ready.wait();
                let before = sys::current_cpu();
                let count = pool::decode_worker(
                    code,
                    d,
                    w,
                    scratch,
                    &POOL,
                    clock::now,
                    std::hint::spin_loop,
                );
                (count, before, sys::current_cpu(), notes)
            })
        })
        .collect();

    let scratch = placed_scratch();
    let (mut lat, mut dec, mut dt) = (
        Box::new(Histogram::new()),
        Box::new(Histogram::new()),
        Box::new(Histogram::new()),
    );
    ready.wait(); // every decoder on its own CPU
    let irq_before = sys::interrupts();
    let producer_cpu = sys::current_cpu();
    let (rep, fails) = pool::produce(
        o.code,
        o.d,
        o.p_ppm,
        o.n,
        o.seed,
        o.warmup,
        period,
        scratch,
        &POOL,
        Times {
            latency: &mut lat,
            decoded: &mut dec,
            decode_time: &mut dt,
        },
        clock::now,
    );
    let results: Vec<_> = decoders.into_iter().map(|h| h.join().unwrap()).collect();
    let irq_after = sys::interrupts();

    // -- results: the first lines match krust's `mstream` output ----------
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq as u128) as u64;
    println!(
        "{} d={} p={} ppm n={} seed={} warmup={}",
        o.code.name(),
        o.d,
        o.p_ppm,
        o.n,
        o.seed,
        o.warmup
    );
    println!(
        "mstream: one syndrome every {} ns ({} ticks), producer -> {} decoder thread{}",
        period_ns,
        period,
        o.decoders,
        if o.decoders > 1 { "s" } else { "" }
    );
    println!(
        "logical failures: {} ({} ppm)",
        fails,
        fails * 1_000_000 / o.n
    );
    let mut text = String::new();
    lat.report(&mut text, "latency", freq).unwrap();
    dec.report(&mut text, "decoded", freq).unwrap();
    dt.report(&mut text, "decode", freq).unwrap();
    print!("{text}");
    println!(
        "producer: {} shots more than a period late (latest {} ns), {} waited for a free slot, at most {} in flight",
        rep.late,
        ns(rep.max_late),
        rep.blocked,
        rep.max_in_flight
    );
    println!(
        "throughput: {} shots in {} ms ({} per second)",
        o.n,
        ns(rep.elapsed) / 1_000_000,
        if rep.elapsed > 0 {
            o.n as u128 * freq as u128 / rep.elapsed as u128
        } else {
            0
        }
    );
    print!("decoded per core:");
    for (w, (count, ..)) in results.iter().enumerate() {
        print!(" decoder {}: {}", w + 1, count);
    }
    println!();
    println!("latency: from each syndrome's due time until its correction is available in order;");
    println!("decoded: until its own decode finished");

    // -- where everything ran, and what the OS did meanwhile -------------
    let cpu = |c: Option<usize>| c.map_or("?".to_string(), |c| c.to_string());
    println!("bench: producer on CPU {}", cpu(producer_cpu));
    for (w, (_, a, b, notes)) in results.iter().enumerate() {
        println!(
            "bench: decoder {} on CPU {} (start) / {} (end)",
            w + 1,
            cpu(*a),
            cpu(*b)
        );
        for n in notes {
            println!("bench: decoder {}: {}", w + 1, n);
        }
    }
    if let (Some(before), Some(after)) = (irq_before, irq_after) {
        print_interrupt_deltas(&before, &after);
    }
    if o.dump {
        let mut text = String::new();
        lat.dump(&mut text, "latency", freq).unwrap();
        dec.dump(&mut text, "decoded", freq).unwrap();
        dt.dump(&mut text, "decode", freq).unwrap();
        print!("{text}");
    }
}

/// Put this decoder thread on its own CPU and make it SCHED_FIFO, if asked.
/// Returns what went wrong.
fn settle(cpu: Option<usize>, fifo: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(cpu) = cpu {
        if let Err(e) = sys::pin_to_cpu(cpu) {
            notes.push(format!("pin to CPU {cpu} FAILED ({e})"));
        }
    }
    if fifo {
        if let Err(e) = sys::set_fifo(50) {
            notes.push(format!("SCHED_FIFO FAILED ({e})"));
        }
    }
    notes
}

/// What `--busy` runs.
static LOAD: Load = Load::new();

/// `--dem`, `--window` and `--stream` together: krust's `wstream`. This thread
/// publishes the rounds; `o.decoders` threads, each on the next CPU, decode the
/// windows of `o.qubits` logical qubits in all.
fn run_windows(o: &Opts, dem: &Dem, windows: &Windows, period_ns: u64, freq: u64) {
    let period = (period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    if period == 0 {
        println!("bench: the period is shorter than a tick of the {freq} Hz counter");
        return;
    }
    let feeds: Vec<Feed> = (0..o.qubits).map(|_| Feed::new()).collect();
    let batons: Vec<Baton> = (0..o.qubits).map(|_| Baton::new()).collect();
    let clock = Clock::new();
    clock.prepare(); // before any decoder starts

    // Why a barrier: see `run_stream`.
    let ready = std::sync::Barrier::new(o.decoders + 1);
    std::thread::scope(|scope| {
        if o.busy {
            // Threads begin with their parent's priority and CPU, so both must go.
            let cpu = o.cpu.map(|c| c - 1);
            LOAD.prepare();
            scope.spawn(move || {
                let mut notes = settle(cpu, false);
                if let Err(e) = sys::set_ordinary() {
                    notes.push(format!("ordinary priority FAILED ({e})"));
                }
                for n in notes {
                    println!("bench: load: {n}");
                }
                LOAD.run(clock::now);
            });
        }
        let decoders: Vec<_> = (0..o.decoders)
            .map(|w| {
                let (cpu, fifo) = (o.cpu.map(|c| c + 1 + w), o.fifo);
                let (feeds, batons, clock) = (&feeds, &batons, &clock);
                let (ready, count) = (&ready, o.count);
                scope.spawn(move || {
                    let mut notes = settle(cpu, fifo);
                    // Only this thread's events, and only if asked: the timed
                    // runs go without.
                    let counters = count.then(sys::arm_counters).transpose();
                    let mut failed = counters.as_ref().err().map(|e| e.to_string());
                    let counters = counters.ok().flatten();
                    let scratch = placed_scratch();
                    let mut latency = Box::new(Histogram::new());
                    let mut on_time = Box::new(Histogram::new());
                    let mut decode_time = Box::new(Histogram::new());
                    let mut reaction = Box::new(Histogram::new());
                    let read_counters = || match counters.as_ref().map(|c| c.read()) {
                        Some(Ok(now)) if failed.is_none() => Counts(now),
                        Some(Err(e)) => {
                            failed = Some(e.to_string());
                            Counts::ZERO
                        }
                        _ => Counts::ZERO,
                    };
                    ready.wait();
                    let before = sys::current_cpu();
                    let tally = match SCHED {
                        None | Some(Sched::Pinned) => rounds::decode_feeds(
                            dem,
                            windows,
                            feeds,
                            w,
                            o.decoders,
                            clock,
                            scratch,
                            &mut latency,
                            &mut on_time,
                            &mut decode_time,
                            &mut reaction,
                            clock::now,
                            std::hint::spin_loop,
                            read_counters,
                        ),
                        Some(sched) => shared::decode_shared(
                            dem,
                            windows,
                            feeds,
                            batons,
                            w,
                            o.decoders,
                            sched == Sched::Urgent,
                            clock,
                            scratch,
                            &mut latency,
                            &mut on_time,
                            &mut decode_time,
                            &mut reaction,
                            clock::now,
                            std::hint::spin_loop,
                            read_counters,
                        ),
                    };
                    if let Some(e) = failed {
                        notes.push(format!("counting events FAILED ({e})"));
                    }
                    let cpus = (before, sys::current_cpu());
                    let times = [latency, on_time, decode_time, reaction];
                    (tally, times, cpus, notes)
                })
            })
            .collect();

        let scratch = placed_scratch();
        ready.wait(); // every decoder on its own CPU
        let irq_before = sys::interrupts();
        let producer_cpu = sys::current_cpu();
        let punctuality = rounds::produce(
            dem,
            windows,
            &feeds,
            o.decoders,
            &clock,
            o.n,
            o.seed,
            o.warmup,
            period,
            scratch,
            clock::now,
        );
        let results: Vec<_> = decoders.into_iter().map(|h| h.join().unwrap()).collect();
        let load = o.busy.then(|| LOAD.stop(std::thread::yield_now));
        let irq_after = sys::interrupts();

        // -- results, as krust prints them --------------------------------
        let mut tally = rounds::Tally::default();
        let mut latency = Box::new(Histogram::new());
        let mut on_time = Box::new(Histogram::new());
        let mut decode_time = Box::new(Histogram::new());
        let mut reaction = Box::new(Histogram::new());
        for (t, [l, o, d, r], ..) in &results {
            tally.add(*t);
            latency.merge(l);
            on_time.merge(o);
            decode_time.merge(d);
            reaction.merge(r);
        }
        let path = std::path::Path::new(o.dem.as_deref().unwrap_or(""));
        let mut text = String::new();
        rounds::Report {
            name: &path.file_name().unwrap_or_default().to_string_lossy(),
            dem,
            windows,
            n: o.n,
            seed: o.seed,
            warmup: o.warmup,
            period_ns,
            period,
            decoders: o.decoders,
            qubits: o.qubits,
            producer: "producer",
            decoder: "thread",
            punctuality,
            tally,
            latency: &latency,
            on_time: &on_time,
            decode_time: &decode_time,
            reaction: &reaction,
            freq,
        }
        .write(&mut text)
        .expect("formatting to a String");
        if let Some(done) = load {
            let who = o
                .cpu
                .map_or("a thread".into(), |c| format!("CPU {}", c - 1));
            done.write(&mut text, &who, freq)
                .expect("formatting to a String");
        }
        print!("{text}");

        // -- where everything ran, and what the OS did meanwhile ----------
        let cpu = |c: Option<usize>| c.map_or("?".to_string(), |c| c.to_string());
        println!("bench: producer on CPU {}", cpu(producer_cpu));
        for (w, (_, _, (a, b), notes)) in results.iter().enumerate() {
            println!(
                "bench: decoder {} on CPU {} (start) / {} (end)",
                w + 1,
                cpu(*a),
                cpu(*b)
            );
            for n in notes {
                println!("bench: decoder {}: {}", w + 1, n);
            }
        }
        if let (Some(before), Some(after)) = (irq_before, irq_after) {
            print_interrupt_deltas(&before, &after);
        }
        if o.dump {
            let mut text = String::new();
            latency.dump(&mut text, "latency", freq).unwrap();
            on_time.dump(&mut text, "ontime", freq).unwrap();
            decode_time.dump(&mut text, "decode", freq).unwrap();
            if SCHED.is_some() {
                reaction.dump(&mut text, "reaction", freq).unwrap();
            }
            print!("{text}");
        }
    });
}

/// `--move`: krust's `wstream ... move`. Like `run_windows` with a logical qubit
/// for each thread, but the qubits change threads at random (see moving.rs).
fn run_moving(o: &Opts, dem: &Dem, windows: &Windows, period_ns: u64, freq: u64) {
    let period = (period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    if period == 0 {
        println!("bench: the period is shorter than a tick of the {freq} Hz counter");
        return;
    }
    let feeds: Vec<Feed> = (0..o.decoders).map(|_| Feed::new()).collect();
    let batons: Vec<Baton> = (0..o.decoders).map(|_| Baton::new()).collect();
    let clock = Clock::new();
    clock.prepare(); // before any decoder starts

    // Why a barrier: see `run_stream`.
    let ready = std::sync::Barrier::new(o.decoders + 1);
    std::thread::scope(|scope| {
        let decoders: Vec<_> = (0..o.decoders)
            .map(|w| {
                let (cpu, fifo, seed) = (o.cpu.map(|c| c + 1 + w), o.fifo, o.seed);
                let (feeds, batons, clock, ready) = (&feeds, &batons, &clock, &ready);
                scope.spawn(move || {
                    let notes = settle(cpu, fifo);
                    let scratch = placed_scratch();
                    let mut stayed = Box::new(Histogram::new());
                    let mut moved = Box::new(Histogram::new());
                    ready.wait();
                    let before = sys::current_cpu();
                    let tally = moving::decode_moving(
                        dem,
                        windows,
                        feeds,
                        batons,
                        w,
                        clock,
                        seed,
                        scratch,
                        &mut stayed,
                        &mut moved,
                        clock::now,
                        std::hint::spin_loop,
                    );
                    (tally, stayed, moved, (before, sys::current_cpu()), notes)
                })
            })
            .collect();

        let scratch = placed_scratch();
        ready.wait(); // every decoder on its own CPU
        let irq_before = sys::interrupts();
        let producer_cpu = sys::current_cpu();
        let punctuality = rounds::produce(
            dem,
            windows,
            &feeds,
            o.decoders,
            &clock,
            o.n,
            o.seed,
            o.warmup,
            period,
            scratch,
            clock::now,
        );
        let results: Vec<_> = decoders.into_iter().map(|h| h.join().unwrap()).collect();
        let irq_after = sys::interrupts();

        let mut tally = moving::Tally::default();
        let (mut stayed, mut moved) = (Box::new(Histogram::new()), Box::new(Histogram::new()));
        for (t, s, m, ..) in &results {
            tally.add(*t);
            stayed.merge(s);
            moved.merge(m);
        }
        let path = std::path::Path::new(o.dem.as_deref().unwrap_or(""));
        let mut text = String::new();
        moving::Report {
            name: &path.file_name().unwrap_or_default().to_string_lossy(),
            dem,
            windows,
            n: o.n,
            seed: o.seed,
            warmup: o.warmup,
            period_ns,
            period,
            decoders: o.decoders,
            producer: "producer",
            decoder: "thread",
            punctuality,
            tally,
            stayed: &stayed,
            moved: &moved,
            freq,
        }
        .write(&mut text)
        .expect("formatting to a String");
        print!("{text}");

        let cpu = |c: Option<usize>| c.map_or("?".to_string(), |c| c.to_string());
        println!("bench: producer on CPU {}", cpu(producer_cpu));
        for (w, (_, _, _, (a, b), notes)) in results.iter().enumerate() {
            println!(
                "bench: decoder {} on CPU {} (start) / {} (end)",
                w + 1,
                cpu(*a),
                cpu(*b)
            );
            for n in notes {
                println!("bench: decoder {}: {}", w + 1, n);
            }
        }
        if let (Some(before), Some(after)) = (irq_before, irq_after) {
            print_interrupt_deltas(&before, &after);
        }
        if o.dump {
            let mut text = String::new();
            stayed.dump(&mut text, "stayed", freq).unwrap();
            moved.dump(&mut text, "moved", freq).unwrap();
            print!("{text}");
        }
    });
}

/// `--noise`: `o.decoders` threads, on CPU `o.cpu` and the ones after it, watch for
/// gaps. This thread sleeps meanwhile, so it isn't in their way.
fn run_noise(o: &Opts, seconds: u64, freq: u64) {
    let threshold = freq / 2_000_000; // 500 ns, krust's default
    let irq_before = sys::interrupts();
    // All of them start on this thread's CPU, and the first to spin there would
    // never let the others go to theirs. So they sleep until all have moved.
    let ready = std::sync::Arc::new(std::sync::Barrier::new(o.decoders));
    let from = std::sync::Arc::new(std::sync::OnceLock::new());
    let threads: Vec<_> = (0..o.decoders)
        .map(|w| {
            let (cpu, fifo) = (o.cpu.map(|c| c + w), o.fifo);
            let (ready, from) = (ready.clone(), from.clone());
            std::thread::spawn(move || {
                let notes = settle(cpu, fifo);
                let mut watch = Box::new(Watch::new());
                ready.wait();
                // 10 ms for the last of them to wake up
                let from = *from.get_or_init(|| clock::now() + freq / 100);
                noise::watch(
                    from,
                    from + seconds * freq,
                    threshold,
                    &mut watch,
                    clock::now,
                    sys::times_preempted,
                );
                (cpu.unwrap_or(w), watch, notes) // not pinned: it has no CPU
            })
        })
        .collect();
    let seen: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    let irq_after = sys::interrupts();

    for (cpu, _, notes) in &seen {
        for n in notes {
            println!("bench: the watch on CPU {cpu}: {n}");
        }
    }
    if o.cpu.is_none() {
        println!("bench: not pinned: `core` below is only the number of a thread");
    }
    if let (Some(before), Some(after)) = (irq_before, irq_after) {
        print_interrupt_deltas(&before, &after);
    }
    let cores: Vec<(usize, &Watch)> = seen.iter().map(|(cpu, w, _)| (*cpu, &**w)).collect();
    let mut text = String::new();
    noise::Report {
        seconds,
        threshold,
        cores: &cores,
        freq,
    }
    .write(&mut text)
    .expect("formatting to a String");
    print!("{text}");
}

fn report(what: &str, r: std::io::Result<()>) {
    match r {
        Ok(()) => println!("bench: {what}: ok"),
        Err(e) => println!("bench: {what}: FAILED ({e})"),
    }
}

/// Interrupts that arrived during the run, per CPU: on an isolated core
/// this should be (close to) nothing.
fn print_interrupt_deltas(before: &sys::Interrupts, after: &sys::Interrupts) {
    let n = after.ncpu;
    let mut header = format!("bench: interrupts during run:\n  {:>8}", "irq");
    for c in 0..n {
        header += &format!(" {:>8}", format!("CPU{c}"));
    }
    println!("{header}");
    let mut any = false;
    for (irq, counts, desc) in &after.rows {
        let old = before.rows.iter().find(|(i, _, _)| i == irq).map(|r| &r.1);
        let delta: Vec<u64> = (0..n)
            .map(|c| counts[c].saturating_sub(old.map_or(0, |o| o.get(c).copied().unwrap_or(0))))
            .collect();
        if delta.iter().any(|&d| d > 0) {
            any = true;
            let mut line = format!("  {:>8}", irq);
            for d in &delta {
                line += &format!(" {:>8}", d);
            }
            println!("{line}  {desc}");
        }
    }
    if !any {
        println!("  (none)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(line: &str) -> Result<Opts, String> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(&args)
    }

    /// The error that `line` gives.
    fn refused(line: &str) -> String {
        opts(line)
            .err()
            .unwrap_or_else(|| panic!("accepted: {line}"))
    }

    #[test]
    fn a_built_in_code() {
        let o = opts("surf 5 20000 1000 7").unwrap();
        assert!(o.code == Code::Surface && o.dem.is_none() && o.window.is_none());
        assert_eq!((o.d, o.p_ppm, o.n, o.seed), (5, 20_000, 1000, 7));
        assert_eq!(
            (o.warmup, o.decoders, o.qubits),
            (sim::DEFAULT_WARMUP, 1, 1)
        );
        assert!(!(o.dump || o.fifo || o.mlock || o.count || o.moves));
        assert_eq!((o.cpu, o.stream), (None, None));
    }

    /// The command that bench/batch.py runs.
    #[test]
    fn everything_at_once() {
        let o = opts(
            "--dem x.dem 1000 7 --window 5 4 --stream 2000 --decoders 3 --qubits 2 \
             --warmup 9 --dump --count --cpu 0 --fifo --mlock",
        )
        .unwrap();
        assert_eq!(o.dem.as_deref(), Some("x.dem"));
        assert_eq!((o.window, o.stream), (Some((5, 4)), Some(2000)));
        assert_eq!((o.decoders, o.qubits, o.cpu), (3, 6, Some(0)));
        assert_eq!((o.n, o.seed, o.warmup), (1000, 7, 9));
        assert!(o.dump && o.fifo && o.mlock && o.count && !o.contiguous);
        assert!(opts("surf 5 20000 1000 7 --contiguous").unwrap().contiguous);
        let line = "--dem x 1000 7 --window 5 5 --stream 1000 --cpu 1 --busy";
        assert!(opts(line).unwrap().busy);
        for wrong in ["--cpu 0", "--decoders 2 --move"] {
            assert!(
                refused(&format!("{line} {wrong}")).contains("--busy"),
                "{wrong}"
            );
        }
        assert!(refused("--dem x 1000 7 --busy").contains("--busy"));
    }

    #[test]
    fn mistakes_are_named() {
        // an option at the end, without its value
        for option in [
            "--dem",
            "--window",
            "--window 5",
            "--warmup",
            "--cpu",
            "--stream",
            "--decoders",
            "--qubits",
            "--all-qubits",
        ] {
            let error = refused(&format!("surf 5 20000 1000 7 {option}"));
            assert!(error.contains(" needs "), "{option}: {error}");
        }
        // and with one that isn't a number
        for option in [
            "--window 5 x",
            "--warmup x",
            "--cpu -1",
            "--stream x",
            "--decoders x",
        ] {
            let error = refused(&format!("surf 5 20000 1000 7 {option}"));
            assert!(error.starts_with("bad "), "{option}: {error}");
        }
        assert_eq!(
            refused("surf 5 20000 1000 7 --fast"),
            "unknown option: --fast"
        );
        for line in [
            "",
            "surf 5 20000 1000",
            "surf 5 20000 1000 7 8",
            "--dem x 1000",
        ] {
            assert!(refused(line).contains("argument"), "{line}");
        }
        for line in [
            "surf 4 20000 1000 7",
            "surf 5 1000001 1000 7",
            "surf 5 20000 0 7",
            "surf 5 20000 1000 0",
            "surf 5 20000 4294967296 7", // more than the histograms count
            "--dem x 4294967296 7",
        ] {
            assert_eq!(refused(line), "argument out of range", "{line}");
        }
        assert!(opts("surf 47 20000 1000 7").is_ok());
        assert!(opts("surf 45 20000 1000 7 --stream 1000").is_ok());
        let error = refused("surf 47 20000 1000 7 --stream 1000");
        assert!(error.contains("up to d = 45"), "{error}");
    }

    #[test]
    fn a_watch() {
        let o = opts("--noise 600 --decoders 3 --cpu 1 --fifo --mlock").unwrap();
        assert_eq!((o.noise, o.decoders, o.cpu), (Some(600), 3, Some(1)));
        assert!(refused("--noise").contains(" needs "));
        assert!(refused("--noise x").starts_with("bad "));
        assert!(refused("--noise 0").contains("1..=86400"));
        for line in [
            "surf 5 20000 1000 7 --noise 9",
            "--dem x --noise 9",
            "--stream 9 --noise 9",
        ] {
            assert!(refused(line).contains("decodes nothing"), "{line}");
        }
    }

    /// However many qubits are asked for, `Opts` has them all.
    #[test]
    fn qubits_in_all() {
        let qubits = |options: &str| {
            let line = format!("--dem x 1000 7 --window 5 5 --stream 9 {options}");
            let o = parse(
                &line
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            (o.decoders, o.qubits)
        };
        assert_eq!(qubits(""), (1, 1));
        assert_eq!(qubits("--decoders 3"), (3, 3));
        assert_eq!(qubits("--decoders 3 --qubits 2"), (3, 6));
        assert_eq!(qubits("--qubits 2 --decoders 3"), (3, 6), "in any order");
        assert_eq!(qubits("--decoders 3 --all-qubits 7"), (3, 7));
        assert_eq!(qubits("--all-qubits 4"), (1, 4));
        assert_eq!(qubits("--decoders 3 --all-qubits 3 --move"), (3, 3));
    }

    /// Options that make no sense without another one, or together.
    #[test]
    fn combinations() {
        let windows = "--dem x 1000 7 --window 5 5";
        for (line, about) in [
            ("surf 5 20000 1000 7 --window 5 5", "--window needs --dem"),
            ("--dem x 1000 7 --stream 1000", "needs --window"),
            (&format!("{windows} --stream 0"), "needs a period"),
            (&format!("{windows} --count"), "--count needs"),
            (&format!("{windows} --qubits 2"), "--qubits needs"),
            (&format!("{windows} --all-qubits 2"), "--qubits needs"),
            (
                &format!("{windows} --stream 9 --decoders 2 --qubits 2 --all-qubits 4"),
                "say one of them",
            ),
            (
                &format!("{windows} --stream 9 --decoders 3 --all-qubits 2"),
                "1 to 4 for each",
            ),
            (
                &format!("{windows} --stream 9 --decoders 2 --all-qubits 9"),
                "1 to 4 for each",
            ),
            (
                &format!("{windows} --stream 9 --decoders 4 --all-qubits 13"),
                "at most 12",
            ),
            (
                &format!("{windows} --stream 9 --decoders 2 --all-qubits 3 --move"),
                "--move needs",
            ),
            (&format!("{windows} --decoders 2 --move"), "--move needs"),
            (&format!("{windows} --stream 9 --move"), "--move needs"),
            (
                &format!("{windows} --stream 9 --decoders 2 --qubits 2 --move"),
                "--move needs",
            ),
            (
                &format!("{windows} --stream 9 --qubits 5"),
                "--qubits must be 1..=4",
            ),
            (
                &format!("{windows} --stream 9 --decoders 9"),
                "--decoders must be 1..=8",
            ),
            (
                &format!("{windows} --stream 9 --decoders 4 --qubits 4"),
                "at most 12",
            ),
        ] {
            let error = refused(line);
            assert!(error.contains(about), "{line}: {error}");
        }
        assert!(opts(&format!("{windows} --stream 9 --decoders 3 --qubits 4")).is_ok());
        let o = opts(&format!("{windows} --stream 9 --decoders 2 --move")).unwrap();
        assert!(o.moves);
    }
}
