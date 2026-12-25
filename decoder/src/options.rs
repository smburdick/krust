//! Choices made when building, the same way for krust and the Linux bench: from the
//! environment, or as arguments to `make`, which hands them on.
//!
//! ```sh
//! make pi4 SCHED=shared NOISY=3 COLORS=1 LARGE=1 DEM=d7r50.dem
//! KRUST_SCHED=shared KRUST_NOISY=3 cargo build -p bench --release
//! python3 bench/batch.py run DIR --sched shared --noisy 3 ...   # builds both
//! ```
//!
//! They are constants, so what isn't chosen isn't in the program: without any of
//! them, both are what they were before there was a choice. Each run prints the ones
//! it was built with.

use core::fmt;

/// Who decodes which window in a `wstream` run (KRUST_SCHED).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sched {
    /// Every core has its own qubits, for good (rounds.rs). What you get without
    /// KRUST_SCHED too, but then no shot is urgent, and none is timed apart.
    Pinned,
    /// Any free core takes the window that has been due the longest (shared.rs).
    Shared,
    /// The same, but windows of an urgent shot go before all others.
    Urgent,
}

pub const SCHED: Option<Sched> = match option_env!("KRUST_SCHED") {
    None => None,
    Some(name) => match name.as_bytes() {
        b"" => None,
        b"pinned" => Some(Sched::Pinned),
        b"shared" => Some(Sched::Shared),
        b"urgent" => Some(Sched::Urgent),
        _ => panic!("KRUST_SCHED is pinned, shared or urgent"),
    },
};

/// Qubit 0's errors are this many times as likely as the DEM says (KRUST_NOISY), as
/// on a chip with a bad spot. Its decoder isn't told.
pub const NOISY: u32 = match option_env!("KRUST_NOISY") {
    None => 1,
    Some(number) => match number.as_bytes() {
        b"" => 1,
        [digit @ b'1'..=b'9'] => (*digit - b'0') as u32,
        _ => panic!("KRUST_NOISY is a number from 1 to 9"),
    },
};

/// Each decoder core's working memory gets a quarter of the L2 cache to itself
/// (KRUST_COLORS=1). Only krust can do that: Linux doesn't let a program choose where
/// in memory its pages lie.
pub const COLORS: bool = on(option_env!("KRUST_COLORS"));

/// Every table is eight to ten times as large (KRUST_LARGE=1), for circuit-level noise
/// up to d = 25 over 74 rounds. krust then needs 512 MB of RAM. Tables further apart
/// can change decode times, so compare runs of one size only.
pub const LARGE: bool = on(option_env!("KRUST_LARGE"));

/// Set, and not to nothing or 0.
const fn on(value: Option<&str>) -> bool {
    match value {
        None => false,
        Some(value) => !matches!(value.as_bytes(), b"" | b"0"),
    }
}

/// One shot in so many is urgent.
pub const URGENT_ONE_IN: u64 = 8;

/// Whether qubit `q`'s shot number `shot`, counted from the start of the run, is
/// urgent: a logical gate can't go on until its last correction is in. Which ones are
/// looks random, but is the same on every system and for every `Sched`, so that the
/// same shots can be compared.
pub fn urgent(q: usize, shot: u64) -> bool {
    // Mix the bits (a round of SplitMix64), then look at the top three.
    let mut x = (shot * 16 + q as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) >> 61 == 0
}

/// The options that change what a `wstream` run does, a line each. Nothing without any.
pub struct Chosen;

impl fmt::Display for Chosen {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(sched) = SCHED {
            writeln!(
                f,
                "scheduling: {}",
                match sched {
                    Sched::Pinned => "pinned (every core has its own qubits)",
                    Sched::Shared => "shared (any free core takes the window due the longest)",
                    Sched::Urgent => "urgent (as shared, but windows of urgent shots go first)",
                }
            )?;
        }
        if NOISY > 1 {
            writeln!(f, "noise: qubit 0 has {NOISY} times the errors")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_option_is_on_unless_it_is_empty_or_zero() {
        assert!(on(Some("1")) && on(Some("yes")));
        assert!(!on(None) && !on(Some("")) && !on(Some("0")));
    }

    /// One in eight, for every qubit, and neither in step with each other nor
    /// evenly spaced.
    #[test]
    fn one_shot_in_eight_is_urgent() {
        const N: u64 = 80_000;
        for q in 0..12 {
            let n = (0..N).filter(|&s| urgent(q, s)).count();
            assert!((9_700..10_300).contains(&n), "qubit {q}: {n}");
            // two in a row, and two qubits at once: one in 64
            let row = (0..N).filter(|&s| urgent(q, s) && urgent(q, s + 1)).count();
            assert!((1_100..1_400).contains(&row), "qubit {q}: {row}");
            let both = (0..N).filter(|&s| urgent(q, s) && urgent(q + 1, s)).count();
            assert!((1_100..1_400).contains(&both), "qubit {q}: {both}");
        }
    }
}
