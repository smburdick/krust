use crate::exception::*;
use crate::jobs::{collect, submit, Job, JobKind, JobResult};
use crate::mmu::*;
use crate::noise;
use crate::pmm::{color_of, PMM};
use crate::pmu;
use crate::probe::{probe_read_u32, probe_write_u32};
use crate::qec;
use crate::read_sysreg;
use crate::smp;
use crate::stats;
use crate::stats::Print;
use crate::timer::now;
use crate::{print, println};
use core::arch::asm;
use core::sync::atomic::Ordering;
use decoder::rounds::Report;
use decoder::times::STALL_NS;
use kcore::args::{
    decode_args, mstream_args, noise_args, parse_hex, stream_args, wstream_args, WindowArgs,
};

const BUF_LEN: usize = 128;

pub struct Shell {
    buf: [u8; BUF_LEN], // line being typed
    len: usize,         // how many bytes of buf are in use
}

impl Shell {
    pub fn new() -> Self {
        Self {
            buf: [0; BUF_LEN],
            len: 0,
        }
    }
    // Never inlined: kernel_main's stack frame is reserved at boot, before
    // mmu::init() maps the guard page, so anything big inlined into it can
    // overflow the stack silently. Commands get their own frame, allocated
    // when they run, with the guard page in place.
    #[inline(never)]
    pub fn execute(&mut self) {
        let line = core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?");
        let mut tokens = line.split_whitespace();
        let Some(cmd) = tokens.next() else {
            self.escape();
            return;
        };
        let parse_usize = |s: &str| s.parse::<usize>().ok();
        match cmd {
            "help" => {
                println!("The available commands are:\n");
                println!("\tticks (print GLOBAL_TICK_COUNTER)");
                println!("\tel (print current exception level)");
                println!("\tpeek <addr> (inspect addr)");
                println!("\tpoke <addr> <val> (set address)");
                println!(
                    "\tdecode <rep|surf> <d> <p_ppm> <n> <seed> [warmup] (union-find decoding run)"
                );
                println!("\tdecode1 ... (the same, on core 1: no interrupts)");
                println!("\tstream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> [warmup]");
                println!(
                    "\t\t(streaming: core 0 sends a syndrome every period_ns, core 1 decodes)"
                );
                println!(
                    "\tmstream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> <cores> [warmup]"
                );
                println!(
                    "\t\t(the same with 1-3 decoder cores sharing the work, released in order)"
                );
                println!(
                    "\twstream <n> <seed> <period_ns> <commit> <buffer> <cores>[x<each>|:<qubits>] [warmup [count] [busy] [replay] | warmup move]"
                );
                println!(
                    "\t\t(sliding windows of the built-in DEM: a round every period_ns; 3x2: three decoder cores with two logical qubits each; count: cache misses and the like; busy: the next core keeps the L2 cache and the memory busy)"
                );
                println!("\tnoise <seconds> [threshold_ns] (does anything ever stop a core?)");
                println!("\treboot (restart the machine; on the Pi, back into Linux)");
                println!("\thist [latency|ontime|decoded] (last run's decode times, or stream latencies, as CSV)");
                println!();
            }
            "ticks" => {
                println!("{:?}", GLOBAL_TICK_CTR.load(Ordering::Relaxed));
            }
            "el" => {
                let _current_el: u64;
                println!("EL{:x}", read_sysreg!("CurrentEL") >> 2);
            }
            "peek" => {
                // read <addr>
                match tokens.next().and_then(parse_hex) {
                    Some(addr) => {
                        if addr % 4 != 0 {
                            println!("Address {:#010x} is not word-aligned.", addr);
                        } else {
                            match probe_read_u32(addr) {
                                Ok(val) => println!("{:#010x}: {:#010x}", addr, val),
                                Err(dfsc) => println!(
                                    "Bus error at address {:#010x} (DFSC {:#04x})",
                                    addr, dfsc
                                ),
                            }
                        }
                    }
                    _ => {
                        println!("usage: peek <addr>");
                    }
                }
            }
            "poke" => {
                // poke <addr> <val>: set memory address <addr> to have <val>
                match (
                    tokens.next().and_then(parse_hex),
                    tokens
                        .next()
                        .and_then(parse_hex)
                        .and_then(|v| u32::try_from(v).ok()),
                ) {
                    (Some(addr), Some(val)) => match probe_write_u32(addr, val) {
                        true => {}
                        false => println!("Bus error at address {:#010x}", addr),
                    },
                    _ => println!("usage: poke <addr> <val>"),
                }
            }
            "reboot" => {
                println!("rebooting");
                crate::reboot::reboot();
            }
            "mmu" => {
                let state = read_state();
                println!("SCTLR_EL1 = {:#018x} {}", state.sctlr, state.flags);
                println!("TCR_EL1   = {:#018x}", state.tcr);
                println!("TTBR0_EL1 = {:#018x}", state.ttbr0);
                println!("MAIR_EL1  = {:#018x}", state.mair);
            }
            "layout" => crate::layout::print(),
            "at" => {
                // translate address on demand
                match tokens.next().and_then(parse_hex) {
                    Some(addr) => {
                        let read: Result<Translation, u8> = translate(addr as u64, Access::Read);
                        let write: Result<Translation, u8> = translate(addr as u64, Access::Write);
                        let report = |label: &str, res: Result<Translation, u8>| match res {
                            Ok(tr) => println!(
                                "{:<5}: PA {:#010x}  attr {:#04x}  sh {:#04b}  color {}",
                                label,
                                tr.pa,
                                tr.attr,
                                tr.sh,
                                color_of(tr.pa)
                            ),
                            Err(status) => println!("{:<5}: fault {:#04x}", label, status),
                        };
                        report("read", read);
                        report("write", write);
                    }
                    _ => println!("usage: at <addr>"),
                }
            }
            "tables" => qec::print_tables(),
            "overflow" => {
                // Unbounded on purpose: runs into the guard page to test the
                // stack overflow report in exception.rs.
                #[allow(unconditional_recursion)]
                fn recurse(depth: u64) -> u64 {
                    let buf = core::hint::black_box([depth; 64]); // 512 bytes per frame
                    recurse(depth + 1) + buf[0] // work after the call: no tail-call shortcut
                }
                recurse(0);
            }
            "mem" => {
                // print free/total pages in mb
                let (pages, free) = PMM.stats();
                println!(
                    "pages: {} free / {} total  ({} / {} MB)",
                    free,
                    pages,
                    free * 4 / 1024,
                    pages * 4 / 1024
                );
            }
            "alloc" => {
                // alloc <n>: alloc n pages and print address
                match tokens.next().and_then(|s| s.parse::<usize>().ok()) {
                    Some(n) => match PMM.alloc_pages(n) {
                        Some(addr) => println!("allocated {} page(s) at {:#010x}", n, addr),
                        None => println!("out of memory (no run of {} free pages)", n),
                    },
                    _ => println!("usage: alloc <n>"),
                }
            }
            "calloc" => {
                // calloc <mask>: allocate one page, print its address and color
                match tokens.next().and_then(parse_hex) {
                    Some(mask) => match PMM.alloc_page_colored(mask as u32) {
                        Some(addr) => {
                            println!("page {:#010x}, color {}", addr, color_of(addr))
                        }
                        None => println!("Failed."),
                    },
                    _ => println!("usage: calloc <mask>"),
                }
            }
            "free" => {
                // free <addr> <n>
                match (
                    tokens.next().and_then(parse_hex),
                    tokens.next().and_then(parse_usize),
                ) {
                    (Some(addr), Some(n)) => {
                        PMM.free_pages(addr as u64, n);
                        println!("freed {} page(s) at {:#010x}", n, addr);
                    }
                    _ => println!("usage: free <addr> <n>"),
                }
            }
            "cores" => {
                println!("core 0: online (MPIDR {:#010x})", read_sysreg!("MPIDR_EL1"));
                for core in 1..smp::MAX_CORES {
                    match smp::core_info(core) {
                        Some((mpidr, sctlr)) => println!(
                            "core {}: online (MPIDR {:#010x}) {}",
                            core,
                            mpidr,
                            SctlrFlags::from_raw(sctlr)
                        ),
                        None => println!("core {}: offline", core),
                    }
                }
            }
            "smptest" => {
                // both cores print at once: exercises the UART lock
                if !submit(Job {
                    id: 0,
                    kind: JobKind::PrintTest(20),
                }) {
                    println!("job queue full");
                } else {
                    for i in 0..20 {
                        println!("core 0: line {}", i);
                    }
                    // Core 1 posts its result only after its last line, so
                    // once we have it, core 1 is done and the prompt comes last.
                    if wait_result().is_none() {
                        println!("no result from core 1 (timeout)");
                    }
                }
            }
            "job" => {
                // one Nop round trip: checks the job queue end to end
                if !submit(Job {
                    id: 42,
                    kind: JobKind::Nop,
                }) {
                    println!("job queue full");
                } else {
                    match wait_result() {
                        Some(r) => println!(
                            "result: id {} took {} ticks on core 1",
                            r.id,
                            r.end - r.start
                        ),
                        None => println!("no result from core 1 (timeout)"),
                    }
                }
            }
            "ping" => {
                let n: usize = tokens.next().and_then(parse_usize).unwrap_or(1000);
                let mut rtt = stats::RTT.lock();
                rtt.reset();
                let mut c1 = stats::ON_CORE1.lock();
                c1.reset();
                for i in 0..n {
                    let t0 = now();
                    submit(Job {
                        id: i as u32,
                        kind: JobKind::Nop,
                    });
                    if let Some(r) = wait_result() {
                        let t1 = now();
                        debug_assert_eq!(r.id, i as u32);
                        rtt.record(t1 - t0);
                        c1.record(r.end - r.start);
                    }
                }
                rtt.print("round trip");
                c1.print("on core 1");
            }
            "decode" | "decode1" => {
                // decode  <rep|surf> <d> <p_ppm> <n> <seed> [warmup]: n shots
                //         at error rate p_ppm / 1e6, union-find, on core 0
                //         (this core, timer interrupts on), after `warmup`
                //         untimed shots (default 1000)
                // decode1 ...: the same run on core 1, which takes no
                //         interrupts: the fair match for Linux's isolated CPU 1
                match decode_args(&mut tokens) {
                    Some((code, d, p, n, seed, warmup)) => {
                        let fails = if cmd == "decode" {
                            let h = &mut stats::TIMES.lock().decode;
                            h.reset();
                            Some(qec::run(code, d, p, n, seed, warmup, h))
                        } else {
                            run_on_core1(code, d, p, n, seed, warmup)
                        };
                        if let Some(fails) = fails {
                            println!(
                                "{} d={} p={} ppm n={} seed={} warmup={}",
                                code.name(),
                                d,
                                p,
                                n,
                                seed,
                                warmup
                            );
                            println!(
                                "logical failures: {} ({} ppm)",
                                fails,
                                fails * 1_000_000 / n
                            );
                            stats::TIMES.lock().decode.print("decode");
                            if cmd == "decode" {
                                println!("ran on core 0 (timer interrupts on)");
                            } else {
                                println!("ran on core 1 (interrupts masked)");
                            }
                        }
                    }
                    None => {
                        println!(
                            "usage: decode|decode1 <rep|surf> <d> <p_ppm> <n> <seed> [warmup]"
                        );
                        println!(
                            "  rep: d in 2..={}   surf: odd d in 3..={}",
                            qec::Code::Repetition.max_d(),
                            qec::Code::Surface.max_d()
                        );
                        println!("  p_ppm in 0..=1000000, n in 1..=4294967295, seed != 0");
                        println!(
                            "  warmup: untimed shots first (default {})",
                            decoder::sim::DEFAULT_WARMUP
                        );
                        println!("  decode runs on core 0, decode1 on core 1");
                    }
                }
            }
            "hist" => {
                // The last run's full histogram, one CSV line per non-empty
                // bucket, for plotting: decode times (decode, decode1,
                // stream), or with `latency`, a stream run's
                // due-to-correction times. `ontime`, after wstream: the same,
                // had every round been sent when it was due. `stayed` and
                // `moved`, after wstream ... move: the two kinds of window.
                // `reaction`, after wstream, if built with KRUST_SCHED: urgent
                // shots. `excess`, after wstream ... replay: how much longer
                // windows took than at their best.
                let (times, decoded) = (stats::TIMES.lock(), stats::DECODED.lock());
                let (h, label) = match tokens.next() {
                    None => (&times.decode, "decode"),
                    Some("latency") => (&times.latency, "latency"),
                    Some("ontime") => (&times.on_time, "ontime"),
                    Some("reaction") => (&times.reaction, "reaction"),
                    Some("excess") => (&times.excess, "excess"),
                    Some("decoded") => (&*decoded, "decoded"),
                    Some("stayed") => (&times.latency, "stayed"),
                    Some("moved") => (&times.decode, "moved"),
                    Some(_) => {
                        println!(
                            "usage: hist [latency|ontime|reaction|excess|decoded|stayed|moved]"
                        );
                        self.escape();
                        return;
                    }
                };
                if h.count() == 0 {
                    println!("no {} data yet", label);
                } else {
                    h.print_buckets(label);
                }
            }
            "stream" => {
                // stream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> [warmup]:
                // core 0 plays the quantum computer, publishing one syndrome
                // every period_ns; core 1 decodes them as they arrive.
                match stream_args(&mut tokens) {
                    Some((code, d, p, n, seed, period_ns, warmup)) => {
                        run_stream(code, d, p, n, seed, period_ns, warmup)
                    }
                    None => {
                        println!(
                            "usage: stream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> [warmup]"
                        );
                        println!(
                            "  as decode, plus period_ns: time between syndromes (0: no pause)"
                        );
                        stream_distances();
                    }
                }
            }
            "mstream" => {
                // mstream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> <cores> [warmup]:
                // as stream, with `cores` decoder cores (1..=3) pulling
                // shots from a shared queue; core 0 releases them in order.
                match mstream_args(&mut tokens, smp::online() - 1) {
                    Some((code, d, p, n, seed, period_ns, cores, warmup)) => {
                        run_mstream(code, d, p, n, seed, period_ns, cores, warmup)
                    }
                    None => {
                        println!(
                            "usage: mstream <rep|surf> <d> <p_ppm> <n> <seed> <period_ns> <cores> [warmup]"
                        );
                        println!(
                            "  as stream, plus cores: decoder cores (1 to {}; QEMU -smp 4 for 3)",
                            smp::online() - 1
                        );
                        stream_distances();
                    }
                }
            }
            "wstream" => {
                // wstream <n> <seed> <period_ns> <commit> <buffer> <cores>[x<each>|:<qubits>] [warmup [count] [busy] [replay] | warmup move]:
                // core 0 publishes the rounds of all logical qubits, one every
                // period_ns; each decoder core decodes its own qubits in windows,
                // as soon as each window's last round is in.
                match wstream_args(&mut tokens, smp::online() - 1) {
                    Some(args) => run_wstream(args),
                    None => {
                        println!(
                            "usage: wstream <n> <seed> <period_ns> <commit> <buffer> <cores>[x<each>|:<qubits>] [warmup [count] [busy] [replay] | warmup move]"
                        );
                        println!("  period_ns: between rounds, at least 1");
                        println!("  commit, buffer: rounds each window keeps, and looks beyond");
                        println!(
                            "  cores: decoder cores (1 to {}); each: logical qubits for each of them (1 to {}; default 1); qubits: in all, such as 3:7",
                            smp::online() - 1,
                            decoder::rounds::MAX_PER_CORE
                        );
                        println!(
                            "  warmup: shots not recorded, at the start of every batch, up to a quarter of it (default {})",
                            decoder::sim::DEFAULT_WARMUP
                        );
                        println!(
                            "  replay: the first batch over and over, to see what holds up a decoder"
                        );
                        println!(
                            "  the experiment is the DEM in this kernel: {}",
                            qec::DEM_NAME
                        );
                    }
                }
            }
            "noise" => {
                // noise <seconds> [threshold_ns]: every core reads the clock over
                // and over, and notes when it had to wait for the next reading.
                match noise_args(&mut tokens) {
                    Some((seconds, threshold_ns)) => run_noise(seconds, threshold_ns),
                    None => {
                        println!("usage: noise <seconds> [threshold_ns]");
                        println!("  seconds: 1 to 86400; the console is dead meanwhile");
                        println!("  threshold_ns: the shortest gap that counts (default 500)");
                    }
                }
            }
            _ => {
                println!("Unknown command: {}", cmd);
            }
        }
        self.escape();
    }

    fn escape(&mut self) {
        self.len = 0;
        self.prompt();
    }

    pub fn prompt(&self) {
        print!("krust> ");
    }

    pub fn handle_byte(&mut self, b: u8) {
        match b {
            0x20..=0x7E => {
                // printable
                if self.len < self.buf.len() {
                    self.buf[self.len] = b;
                    self.len += 1;
                    print!("{}", b as char);
                } else {
                    // too many characters
                    print!("\x07"); // bell
                }
            }
            0x7F | 0x08 => {
                // backspace
                if self.len > 0 {
                    self.len -= 1;
                    print!("\x08 \x08");
                }
            }
            b'\r' => {
                // enter
                print!("\r\n");
                self.execute();
            }
            _ => {}
        }
    }
}

/// Part of the usage of `stream` and `mstream`: a shot in flight must have room for
/// its defects.
fn stream_distances() {
    println!(
        "  rep: d up to {}   surf: odd d up to {}",
        qec::Code::Repetition.max_stream_d(),
        qec::Code::Surface.max_stream_d()
    );
}

/// Wait for the next result from core 1, giving up after one second.
/// Every submitted job's result must be collected, or a later command
/// (e.g. ping) will pick up the stale result and see the wrong id.
fn wait_result() -> Option<JobResult> {
    wait_result_for(read_sysreg!("CNTFRQ_EL0"))
}

/// Like wait_result, but gives up after `ticks` counter ticks.
fn wait_result_for(ticks: u64) -> Option<JobResult> {
    let deadline = now() + ticks;
    loop {
        if let Some(r) = collect() {
            return Some(r);
        }
        if now() > deadline {
            return None;
        }
        core::hint::spin_loop();
    }
}

/// Like wait_result_for, but core 0 sleeps (WFI) between checks instead of
/// spinning. For long waits such as decode1, where core 0 should sit idle
/// the way Linux's idle CPU 0 does: a spinning core 0 reads the counter
/// millions of times a second, and under QEMU that measurably slowed every
/// decode on core 1. Wakes on each timer tick (1 Hz) or UART interrupt.
fn wait_result_idle(ticks: u64) -> Option<JobResult> {
    let deadline = now() + ticks;
    loop {
        if let Some(r) = collect() {
            return Some(r);
        }
        if now() > deadline {
            return None;
        }
        unsafe { asm!("wfi", options(nostack)) };
    }
}

// TODO(test, P3): Shell::handle_byte: a line longer than the buffer, backspace
// on an empty line, and a line of only spaces. (The line editor could move to
// kcore if it returned what to print instead of printing it.)

const DECODE_JOB_ID: u32 = 0xDEC0;
const STREAM_JOB_ID: u32 = 0x5743;
const MSTREAM_JOB_ID: u32 = 0x3573;
const WSTREAM_JOB_ID: u32 = 0x7573;
const NOISE_JOB_ID: u32 = 0x4015;

/// An `mstream` run: cores 1..=cores decode (core 1 through the job queue,
/// cores 2 and 3 through qec::start_workers) while this core publishes the
/// syndromes and releases the corrections in order, interrupts masked.
#[allow(clippy::too_many_arguments)]
fn run_mstream(
    code: qec::Code,
    d: usize,
    p: u64,
    n: u64,
    seed: u64,
    period_ns: u64,
    cores: usize,
    warmup: u64,
) {
    let freq = read_sysreg!("CNTFRQ_EL0");
    let period = (period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    qec::POOL.prepare(); // before any decoder core starts
    qec::start_workers(code, d, cores);
    let job = Job {
        id: MSTREAM_JOB_ID,
        kind: JobKind::PoolDecode { code, d: d as u32 },
    };
    if !submit(job) {
        println!("job queue full");
        return;
    }

    let (rep, fails) = {
        let times = &mut *stats::TIMES.lock();
        let (lat, dt) = (&mut times.latency, &mut times.decode);
        let mut dec = stats::DECODED.lock();
        lat.reset();
        dec.reset();
        dt.reset();
        let daif = read_sysreg!("DAIF");
        unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
        let r = qec::produce_pool(code, d, p, n, seed, warmup, period, lat, &mut dec, dt);
        unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };
        r
    };

    if !decoders_finished("mstream", MSTREAM_JOB_ID, cores) {
        return;
    }

    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq as u128) as u64;
    println!(
        "{} d={} p={} ppm n={} seed={} warmup={}",
        code.name(),
        d,
        p,
        n,
        seed,
        warmup
    );
    println!(
        "mstream: one syndrome every {} ns ({} ticks), core 0 -> {} decoder core{}",
        period_ns,
        period,
        cores,
        if cores > 1 { "s" } else { "" }
    );
    println!(
        "logical failures: {} ({} ppm)",
        fails,
        fails * 1_000_000 / n
    );
    stats::TIMES.lock().latency.print("latency");
    stats::DECODED.lock().print("decoded");
    stats::TIMES.lock().decode.print("decode");
    println!(
        "producer: {} shots more than a period late (latest {} ns), {} waited for a free slot, at most {} in flight",
        rep.late,
        ns(rep.max_late),
        rep.blocked,
        rep.max_in_flight
    );
    println!(
        "throughput: {} shots in {} ms ({} per second)",
        n,
        ns(rep.elapsed) / 1_000_000,
        if rep.elapsed > 0 {
            n as u128 * freq as u128 / rep.elapsed as u128
        } else {
            0
        }
    );
    print!("decoded per core:");
    for c in 0..cores {
        print!(" core {}: {}", c + 1, qec::POOL.decoded_by(c));
    }
    println!();
    println!("latency: from each syndrome's due time until its correction is available in order;");
    println!("decoded: until its own decode finished");
    println!("ran with interrupts masked on every core");
}

/// Wait for the decoder cores 1..=cores of a run whose work is all done, so
/// that they have only to notice it. If one doesn't within a second, says so
/// and returns false.
fn decoders_finished(command: &str, job_id: u32, cores: usize) -> bool {
    let freq = read_sysreg!("CNTFRQ_EL0");
    match wait_result_for(freq) {
        Some(r) if r.id == job_id => {}
        _ => {
            println!("{}: core 1 did not finish", command);
            return false;
        }
    }
    let deadline = now() + freq;
    while qec::workers_exited() < cores as u64 - 1 {
        if now() > deadline {
            println!("{}: cores 2-{} did not finish", command, cores);
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// A `wstream` run: this core publishes the rounds, interrupts masked, and
/// cores 1..=cores decode windows (core 1 through the job queue, cores 2 and 3
/// through qec::start_window_workers).
fn run_wstream(a: WindowArgs) {
    let Some((_, windows)) = qec::load(a.commit, a.buffer) else {
        return;
    };
    if a.n * (windows.n_windows() * a.qubits) as u64 > u32::MAX as u64 {
        println!("too many windows to count: at most 4294967295");
        return;
    }
    let freq = read_sysreg!("CNTFRQ_EL0");
    let period = (a.period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    if period == 0 {
        println!(
            "the period is shorter than a tick of the {} Hz counter",
            freq
        );
        return;
    }
    if a.count && !pmu::available() {
        println!("this machine can't count events");
        return;
    }
    // before any decoder core starts
    let stall = (STALL_NS as u128 * freq as u128 / 1_000_000_000) as u64;
    qec::prepare_windows(&a, stall);
    let run = qec::this_run();
    if a.busy {
        qec::LOAD.prepare();
    }
    let job = Job {
        id: WSTREAM_JOB_ID,
        kind: JobKind::Windows,
    };
    if !submit(job) {
        println!("job queue full");
        return;
    }
    qec::start_window_workers(a.cores, a.busy);

    let daif = read_sysreg!("DAIF");
    unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
    let punctuality = qec::produce_rounds(a.n, a.seed, a.warmup, period);
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };
    let finished = decoders_finished("wstream", WSTREAM_JOB_ID, a.cores);
    let load = a.busy.then(|| qec::LOAD.stop(core::hint::spin_loop));
    if !finished {
        return;
    }

    // Left there for `hist`.
    let mut times = stats::TIMES.lock();
    qec::collect_times(a.cores, &mut times);
    stats::DECODED.lock().reset(); // an earlier run's
    if a.moves {
        let tally = qec::collect_moves(a.cores);
        stats::print_with(|w| {
            decoder::moving::Report {
                name: qec::DEM_NAME,
                run,
                n: a.n,
                seed: a.seed,
                warmup: a.warmup,
                period_ns: a.period_ns,
                period,
                producer: "core 0",
                decoder: "core",
                punctuality,
                tally,
                stayed: &times.latency,
                moved: &times.decode,
                freq,
            }
            .write(w)
        });
        println!("ran with interrupts masked on every core");
        return;
    }
    stats::print_with(|w| {
        Report {
            name: qec::DEM_NAME,
            run,
            n: a.n,
            seed: a.seed,
            warmup: a.warmup,
            period_ns: a.period_ns,
            period,
            producer: "core 0",
            decoder: "core",
            punctuality,
            tally: qec::collect_windows(a.cores),
            times: &times,
            freq,
        }
        .write(w)
    });
    if decoder::options::COLORS {
        println!("cache: a quarter of the L2 for each core's working memory");
    }
    qec::print_layout();
    if let Some(done) = load {
        let who = ["core 2", "core 3"][a.cores - 1];
        stats::print_with(|w| done.write(w, who, freq));
    }
    println!("ran with interrupts masked on every core");
}

/// A `noise` run on every core, all with interrupts masked, as they are during a
/// `wstream` run: core 1 through the job queue, cores 2 and 3 through
/// qec::start_noise_workers.
fn run_noise(seconds: u64, threshold_ns: u64) {
    let freq = read_sysreg!("CNTFRQ_EL0");
    let threshold = (threshold_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    let cores = smp::online();
    noise::prepare(seconds, threshold.max(2)); // a tick apart is no gap
    let job = Job {
        id: NOISE_JOB_ID,
        kind: JobKind::Noise,
    };
    if !submit(job) {
        println!("job queue full");
        return;
    }
    qec::start_noise_workers(cores - 1);
    let daif = read_sysreg!("DAIF");
    unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
    noise::run(0);
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };
    if !decoders_finished("noise", NOISE_JOB_ID, cores - 1) {
        return;
    }
    let watches = [0, 1, 2, 3].map(|core: usize| noise::WATCHES[core].lock());
    let seen: [(usize, &decoder::noise::Watch); smp::MAX_CORES] =
        core::array::from_fn(|core| (core, &*watches[core]));
    stats::print_with(|w| {
        decoder::noise::Report {
            seconds,
            threshold: threshold.max(2),
            cores: &seen[..cores],
            freq,
        }
        .write(w)
    });
    println!("ran with interrupts masked on every core");
}

/// A `stream` run: core 1 decodes (a Stream job) while this core publishes
/// the syndromes, with its interrupts masked so nothing disturbs the
/// schedule. Prints the results.
fn run_stream(code: qec::Code, d: usize, p: u64, n: u64, seed: u64, period_ns: u64, warmup: u64) {
    if qec::CHANNEL.in_flight() != 0 {
        println!("stream: shots left in the channel from an earlier run; reboot");
        return;
    }
    let freq = read_sysreg!("CNTFRQ_EL0");
    let period = (period_ns as u128 * freq as u128 / 1_000_000_000) as u64;
    let job = Job {
        id: STREAM_JOB_ID,
        kind: JobKind::Stream {
            code,
            d: d as u32,
            n: n as u32,
            warmup: warmup as u32,
        },
    };
    if !submit(job) {
        println!("job queue full");
        return;
    }
    let daif = read_sysreg!("DAIF");
    unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
    let rep = qec::produce(code, d, p, n, seed, warmup, period);
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };

    let fails = match wait_result_idle(600 * freq) {
        Some(r) if r.id == STREAM_JOB_ID => r.value,
        Some(r) => {
            println!("stream: unexpected result from core 1 (job id {})", r.id);
            return;
        }
        None => {
            println!("stream: no result from core 1 within 10 minutes");
            return;
        }
    };
    let ns = |ticks: u64| (ticks as u128 * 1_000_000_000 / freq as u128) as u64;
    println!(
        "{} d={} p={} ppm n={} seed={} warmup={}",
        code.name(),
        d,
        p,
        n,
        seed,
        warmup
    );
    println!(
        "stream: one syndrome every {} ns ({} ticks), core 0 -> core 1",
        period_ns, period
    );
    println!(
        "logical failures: {} ({} ppm)",
        fails,
        fails * 1_000_000 / n
    );
    stats::TIMES.lock().latency.print("latency");
    stats::TIMES.lock().decode.print("decode");
    println!(
        "producer: {} shots more than a period late (latest {} ns), {} waited for a free slot, at most {} in flight",
        rep.late,
        ns(rep.max_late),
        rep.blocked,
        rep.max_in_flight
    );
    let ms = ns(rep.elapsed) / 1_000_000;
    println!(
        "throughput: {} shots in {} ms ({} per second)",
        n,
        ms,
        if rep.elapsed > 0 {
            n as u128 * freq as u128 / rep.elapsed as u128
        } else {
            0
        }
    );
    println!("ran with syndromes from core 0 to core 1, interrupts masked on both");
}

/// Run a decode batch on core 1 and wait for it (up to 10 minutes: a big
/// run takes a while). Returns the failure count; times are in stats::TIMES.
fn run_on_core1(code: qec::Code, d: usize, p: u64, n: u64, seed: u64, warmup: u64) -> Option<u64> {
    // decode_args made sure that n and warmup fit in a u32
    let job = Job {
        id: DECODE_JOB_ID,
        kind: JobKind::Decode {
            code,
            d: d as u32,
            p_ppm: p as u32,
            n: n as u32,
            seed,
            warmup: warmup as u32,
        },
    };
    if !submit(job) {
        println!("job queue full");
        return None;
    }
    match wait_result_idle(600 * read_sysreg!("CNTFRQ_EL0")) {
        Some(r) if r.id == DECODE_JOB_ID => Some(r.value),
        Some(r) => {
            println!("decode1: unexpected result from core 1 (job id {})", r.id);
            None
        }
        None => {
            println!("decode1: no result from core 1 within 10 minutes");
            None
        }
    }
}
