use crate::exception::*;
use crate::jobs::{collect, submit, Job, JobKind, JobResult};
use crate::mmu::*;
use crate::pmm::PMM;
use crate::probe::{probe_read_u32, probe_write_u32};
use crate::qec;
use crate::read_sysreg;
use crate::smp;
use crate::stats;
use crate::timer::now;
use crate::uart::*;
use crate::utils::*;
use crate::{print, println};
use core::arch::asm;
use core::sync::atomic::Ordering;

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
                println!("\tdecode <rep|surf> <d> <p_ppm> <n> <seed> (union-find decoding run)");
                println!();
            }
            "ticks" => {
                println!("{:?}", GLOBAL_TICK_CTR.load(Ordering::Relaxed));
            }
            "el" => {
                let current_el: u64;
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
            "mmu" => {
                let state = read_state();
                println!("SCTLR_EL1 = {:#018x} {}", state.sctlr, state.flags);
                println!("TCR_EL1   = {:#018x}", state.tcr);
                println!("TTBR0_EL1 = {:#018x}", state.ttbr0);
                println!("MAIR_EL1  = {:#018x}", state.mair);
            }
            "layout" => crate::layout::layout().print(),
            "at" => {
                // translate address on demand
                match tokens.next().and_then(parse_hex) {
                    Some(addr) => {
                        let read: Result<Translation, u8> = translate(addr as u64, Access::Read);
                        let write: Result<Translation, u8> = translate(addr as u64, Access::Write);
                        let report = |label: &str, res: Result<Translation, u8>| match res {
                            Ok(tr) => println!(
                                "{:<5}: PA {:#010x}  attr {:#04x}  sh {:#04b}",
                                label, tr.pa, tr.attr, tr.sh
                            ),
                            Err(status) => println!("{:<5}: fault {:#04x}", label, status),
                        };
                        report("read", read);
                        report("write", write);
                    }
                    _ => println!("usage: at <addr>"),
                }
            }
            "overflow" => {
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
                match smp::core1_info() {
                    Some((mpidr, sctlr)) => println!(
                        "core 1: online (MPIDR {:#010x}) {}",
                        mpidr,
                        SctlrFlags::from_raw(sctlr)
                    ),
                    None => println!("core 1: offline"),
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
                let n: usize;
                match tokens.next().and_then(parse_usize) {
                    Some(k) => n = k,
                    _ => n = 1000,
                }
                let mut rtt = stats::RTT.lock();
                rtt.reset();
                let mut c1 = stats::ON_CORE1.lock();
                c1.reset();
                for i in 0..n {
                    let mut t0 = now();
                    submit(Job {
                        id: i as u32,
                        kind: JobKind::Nop,
                    });
                    match wait_result() {
                        Some(r) => {
                            let t1 = now();
                            r.id == i as u32;
                            rtt.record(t1 - t0);
                            c1.record(r.end - r.start);
                        }
                        _ => {}
                    }
                }
                rtt.print("round trip");
                c1.print("on core 1");
            }
            "decode" => {
                // decode <rep|surf> <d> <p_ppm> <n> <seed>: n shots at error
                // rate p_ppm / 1e6, union-find on core 0
                match (
                    tokens.next().and_then(qec::Code::parse),
                    tokens.next().and_then(parse_usize),
                    tokens.next().and_then(parse_usize),
                    tokens.next().and_then(parse_usize),
                    tokens.next().and_then(parse_usize),
                ) {
                    (Some(code), Some(d), Some(p), Some(n), Some(seed))
                        if code.valid(d) && p <= 1_000_000 && n > 0 && seed != 0 =>
                    {
                        let mut h = stats::DECODE.lock();
                        h.reset();
                        let fails = qec::run(code, d, p as u64, n as u64, seed as u64, &mut h);
                        println!("{} d={} p={} ppm n={} seed={}", code.name(), d, p, n, seed);
                        println!(
                            "logical failures: {} ({} ppm)",
                            fails,
                            fails * 1_000_000 / n as u64
                        );
                        h.print("decode");
                    }
                    _ => {
                        println!("usage: decode <rep|surf> <d> <p_ppm> <n> <seed>");
                        println!("  rep: d in 2..=64   surf: odd d in 3..=7");
                        println!("  p_ppm in 0..=1000000, n >= 1, seed != 0");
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

/// Wait for the next result from core 1, giving up after one second.
/// Every submitted job's result must be collected, or a later command
/// (e.g. ping) will pick up the stale result and see the wrong id.
fn wait_result() -> Option<JobResult> {
    let deadline = now() + read_sysreg!("CNTFRQ_EL0");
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
