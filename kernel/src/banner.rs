//! The boot banner: what is running and on what, so every log from an
//! experiment records the build and the machine that produced it.

use crate::{println, read_sysreg, smp};

/// Print the banner. Call after SMP and the GIC are up, so the core count
/// and GIC version are known.
pub fn print_banner(gic_version: u32) {
    let commit = option_env!("KRUST_GIT").unwrap_or("unknown commit");
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "krust {} ({}, {}) on aarch64",
        env!("CARGO_PKG_VERSION"),
        commit,
        profile
    );

    let midr = read_sysreg!("MIDR_EL1");
    let el = read_sysreg!("CurrentEL") >> 2;
    let mhz = read_sysreg!("CNTFRQ_EL0") / 1_000_000;
    let cores = smp::online();
    match cpu_name(midr) {
        Some(name) => println!(
            "cpu: {} x{}, timer {} MHz, GICv{}, EL{}, MMU on",
            name, cores, mhz, gic_version, el
        ),
        None => println!(
            "cpu: MIDR {:#010x} x{}, timer {} MHz, GICv{}, EL{}, MMU on",
            midr, cores, mhz, gic_version, el
        ),
    }
}

/// Arm cores by MIDR_EL1 part number (bits 15:4), when the implementer
/// (bits 31:24) is Arm (0x41).
fn cpu_name(midr: u64) -> Option<&'static str> {
    if (midr >> 24) & 0xff != 0x41 {
        return None;
    }
    match (midr >> 4) & 0xfff {
        0xd03 => Some("Cortex-A53"),
        0xd07 => Some("Cortex-A57"),
        0xd08 => Some("Cortex-A72"),
        0xd0b => Some("Cortex-A76"),
        _ => None,
    }
}
