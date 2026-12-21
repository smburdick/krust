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
//! As PID 1 (inside the initramfs `run.sh` builds) it also mounts /proc
//! and powers the machine off when it is done.

mod sys;

use decoder::hist::Histogram;
use decoder::pool::{self, Pool, Times};
use decoder::sim::{self, Code, Scratch};

const USAGE: &str = "\
usage: bench <rep|surf> <d> <p_ppm> <n> <seed> [options]
  rep: d in 2..=1024   surf: odd d in 3..=31
  p_ppm in 0..=1000000, n >= 1, seed != 0
  --warmup N  N untimed shots first (default 1000)
  --dump      print every histogram bucket as CSV, for plotting
  --cpu N     pin to CPU N            (Linux)
  --fifo      SCHED_FIFO priority 50, RT throttling off  (Linux, root)
  --mlock     lock all memory          (Linux, root)
  --stream NS krust's mstream: a syndrome every NS ns (0: as fast as
              they're taken), decoded by --decoders threads as they arrive
  --decoders K decoder threads for --stream, 1..=8 (default 1); with --cpu N
              the producer is pinned to CPU N and the decoders to N+1..N+K";

struct Opts {
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    dump: bool,
    cpu: Option<usize>,
    fifo: bool,
    mlock: bool,
    stream: Option<u64>, // period in ns
    decoders: usize,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let (mut pos, mut cpu, mut fifo, mut mlock) = (Vec::new(), None, false, false);
    let (mut warmup, mut dump) = (sim::DEFAULT_WARMUP, false);
    let (mut stream, mut decoders) = (None, 1);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--warmup" => {
                let v = it.next().ok_or("--warmup needs a number of shots")?;
                warmup = v.parse().map_err(|_| format!("bad warm-up count: {v}"))?;
            }
            "--dump" => dump = true,
            "--cpu" => {
                let v = it.next().ok_or("--cpu needs a CPU number")?;
                cpu = Some(v.parse().map_err(|_| format!("bad CPU number: {v}"))?);
            }
            "--fifo" => fifo = true,
            "--mlock" => mlock = true,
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
            s if s.starts_with('-') => return Err(format!("unknown option: {s}")),
            s => pos.push(s),
        }
    }
    let [code, d, p, n, seed] = pos[..] else {
        return Err("expected 5 arguments".into());
    };
    let code = Code::parse(code).ok_or(format!("unknown code: {code} (rep or surf)"))?;
    let num = |s: &str| s.parse::<u64>().map_err(|_| format!("not a number: {s}"));
    let (d, p_ppm, n, seed) = (num(d)? as usize, num(p)?, num(n)?, num(seed)?);
    if !(code.valid(d) && p_ppm <= 1_000_000 && n > 0 && seed != 0) {
        return Err("argument out of range".into());
    }
    Ok(Opts {
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        dump,
        cpu,
        fifo,
        mlock,
        stream,
        decoders,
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

/// A decoder `Scratch` on the heap, built in place. `Box::new(Scratch::new())`
/// may build it on the stack first, and at over a megabyte that overflows a
/// thread's stack.
fn boxed_scratch() -> Box<Scratch> {
    let layout = std::alloc::Layout::new::<Scratch>();
    // Safety: freshly allocated memory of Scratch's size and alignment,
    // initialized by init_at before the Box takes ownership of it.
    unsafe {
        let p = std::alloc::alloc(layout) as *mut Scratch;
        if p.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Scratch::init_at(p);
        Box::from_raw(p)
    }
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
        Ok(opts) => {
            run(&opts);
            0
        }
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

fn run(o: &Opts) {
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
    if o.fifo {
        report("RT throttling off", sys::disable_rt_throttling());
        report("SCHED_FIFO 50", sys::set_fifo(50));
        config.push("fifo".into());
    }
    if config.is_empty() {
        config.push("untuned".into());
    }
    println!("bench: config: {}", config.join(" "));

    if let Some(period_ns) = o.stream {
        run_stream(o, period_ns, freq);
        return;
    }

    // -- the experiment ---------------------------------------------------
    let irq_before = sys::interrupts();
    let cs_before = sys::context_switches();
    let cpu_before = sys::current_cpu();

    let mut scratch = boxed_scratch();
    let mut hist = Box::new(Histogram::new());
    let fails = sim::run(
        o.code,
        o.d,
        o.p_ppm,
        o.n,
        o.seed,
        o.warmup,
        &mut scratch,
        &mut hist,
        clock::now,
    );

    let cpu_after = sys::current_cpu();
    let cs_after = sys::context_switches();
    let irq_after = sys::interrupts();

    // -- results: the first lines match krust's `decode` output exactly ---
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
                let mut scratch = boxed_scratch();
                ready.wait();
                let before = sys::current_cpu();
                let count = pool::decode_worker(
                    code,
                    d,
                    w,
                    &mut scratch,
                    &POOL,
                    clock::now,
                    std::hint::spin_loop,
                );
                (count, before, sys::current_cpu(), notes)
            })
        })
        .collect();

    let mut scratch = boxed_scratch();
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
        &mut scratch,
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
