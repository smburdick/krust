//! Parsing the shell's arguments. Each parser takes the words after the
//! command and returns None if anything is missing, extra or out of range;
//! the shell then prints the command's usage.

use decoder::rounds::MAX_PER_CORE;
use decoder::sim::{Code, DEFAULT_WARMUP};

/// A number in hexadecimal, with or without `0x` in front.
pub fn parse_hex(s: &str) -> Option<usize> {
    let digits = s.strip_prefix("0x").unwrap_or(s);
    usize::from_str_radix(digits, 16).ok()
}

/// What every decoding command starts with: `<rep|surf> <d> <p_ppm> <n>
/// <seed>`. At most u32::MAX shots: the histograms count samples in a u32.
fn experiment<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Option<(Code, usize, u64, u64, u64)> {
    let code = Code::parse(tokens.next()?)?;
    let d = number(tokens)? as usize;
    let (p, n, seed) = (number(tokens)?, number(tokens)?, number(tokens)?);
    let ok = code.valid(d) && p <= 1_000_000 && seed != 0;
    (ok && (1..=u32::MAX as u64).contains(&n)).then_some((code, d, p, n, seed))
}

fn number<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    tokens.next()?.parse().ok()
}

/// What every decoding command ends with: `[warmup]`, and nothing after it.
/// At most u32::MAX, since jobs carry it to core 1 in a u32.
fn warmup<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    let warmup = match tokens.next() {
        None => DEFAULT_WARMUP,
        Some(s) => s.parse().ok()?,
    };
    (tokens.next().is_none() && warmup <= u32::MAX as u64).then_some(warmup)
}

/// `<period_ns>`: at most a second.
fn period<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    number(tokens).filter(|&ns| ns <= 1_000_000_000)
}

/// `<rep|surf> <d> <p_ppm> <n> <seed> [warmup]`, for decode and decode1.
pub fn decode_args<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Option<(Code, usize, u64, u64, u64, u64)> {
    let (code, d, p, n, seed) = experiment(tokens)?;
    Some((code, d, p, n, seed, warmup(tokens)?))
}

/// `<rep|surf> <d> <p_ppm> <n> <seed> <period_ns> [warmup]`.
#[allow(clippy::type_complexity)]
pub fn stream_args<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Option<(Code, usize, u64, u64, u64, u64, u64)> {
    let (code, d, p, n, seed) = experiment(tokens)?;
    let period_ns = period(tokens)?;
    let warmup = warmup(tokens)?;
    code.can_stream(d)
        .then_some((code, d, p, n, seed, period_ns, warmup))
}

/// `<rep|surf> <d> <p_ppm> <n> <seed> <period_ns> <cores> [warmup]`, with
/// 1..=`max_cores` decoder cores.
#[allow(clippy::type_complexity)]
pub fn mstream_args<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
    max_cores: usize,
) -> Option<(Code, usize, u64, u64, u64, u64, usize, u64)> {
    let (code, d, p, n, seed) = experiment(tokens)?;
    let period_ns = period(tokens)?;
    let cores = usize::try_from(number(tokens)?).ok()?;
    let warmup = warmup(tokens)?;
    (code.can_stream(d) && (1..=max_cores).contains(&cores))
        .then_some((code, d, p, n, seed, period_ns, cores, warmup))
}

/// `<seconds> [threshold_ns]`: how long to watch for gaps, up to a day, and the
/// shortest that counts.
pub fn noise_args<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Option<(u64, u64)> {
    let seconds = number(tokens)?;
    let threshold_ns = match tokens.next() {
        Some(t) => t.parse().ok()?,
        None => 500,
    };
    let ok = (1..=86_400).contains(&seconds)
        && (1..=1_000_000_000).contains(&threshold_ns)
        && tokens.next().is_none();
    ok.then_some((seconds, threshold_ns))
}

/// The arguments of `wstream`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowArgs {
    pub n: u64,
    pub seed: u64,
    /// Between rounds.
    pub period_ns: u64,
    /// Rounds each window commits, and how many more it looks at.
    pub commit: usize,
    pub buffer: usize,
    /// Decoder cores, and the logical qubits that they share out between them.
    pub cores: usize,
    pub qubits: usize,
    pub warmup: u64,
    /// Count cache misses and the like.
    pub count: bool,
    /// Measure what it costs to move a qubit to another core.
    pub moves: bool,
    /// Keep the next core after the decoders' busy (decoder/src/load.rs).
    pub busy: bool,
    /// Draw one batch, and stream it over and over (decoder/src/times.rs).
    pub replay: bool,
}

/// `<n> <seed> <period_ns> <commit> <buffer> <cores>[x<each>|:<qubits>]
/// [warmup [count] [busy] [replay]]`, or `move` instead of the last three,
/// with 1..=`max_cores` decoder cores that look after one logical qubit each, or
/// after `qubits`: `3x2` is three cores with two each. No code, distance or error rate: they are in
/// the DEM. The rounds need a clock, so the period can't be 0.
pub fn wstream_args<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
    max_cores: usize,
) -> Option<WindowArgs> {
    let (n, seed) = (number(tokens)?, number(tokens)?);
    let period_ns = period(tokens)?;
    let mut size = || usize::try_from(number(tokens)?).ok();
    let (commit, buffer) = (size()?, size()?);
    let token = tokens.next()?;
    // 3 is a qubit for each of three cores, 3x2 two for each, and 3:7 seven in all
    let size = |s: &str| s.parse::<usize>().ok();
    let (cores, qubits) = if let Some((cores, each)) = token.split_once('x') {
        (size(cores)?, size(cores)?.checked_mul(size(each)?)?)
    } else if let Some((cores, all)) = token.split_once(':') {
        (size(cores)?, size(all)?)
    } else {
        (size(token)?, size(token)?)
    };
    let ok = (1..=u32::MAX as u64).contains(&n)
        && seed != 0
        && period_ns > 0
        && (1..=1024).contains(&commit)
        && buffer <= 1024
        && (1..=max_cores).contains(&cores)
        && (cores..=cores * MAX_PER_CORE).contains(&qubits);
    let warmup = tokens
        .next()
        .map_or(Some(DEFAULT_WARMUP), |w| w.parse().ok())?;
    let [mut count, mut busy, mut replay, mut moves] = [false; 4];
    for word in tokens {
        let flag = match word {
            "count" => &mut count,
            "busy" => &mut busy,
            "replay" => &mut replay,
            "move" => &mut moves,
            _ => return None,
        };
        if core::mem::replace(flag, true) {
            return None; // twice
        }
    }
    // It takes a core that doesn't decode.
    let ok = ok && !(busy && cores == max_cores);
    // From one core to another, with a qubit for each, and nothing else.
    let ok = ok && !(moves && (cores == 1 || qubits != cores || count || busy || replay));
    (ok && warmup <= u32::MAX as u64).then_some(WindowArgs {
        n,
        seed,
        period_ns,
        commit,
        buffer,
        cores,
        qubits,
        warmup,
        count,
        moves,
        busy,
        replay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Code::*;

    #[test]
    fn noise_command() {
        let noise = |s: &str| noise_args(&mut s.split_whitespace());
        assert_eq!(noise("600"), Some((600, 500)));
        assert_eq!(noise("86400 1000"), Some((86_400, 1000)));
        for wrong in ["", "0", "86401", "10 0", "10 x", "10 1000 1", "-1", "1.5"] {
            assert_eq!(noise(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn hex() {
        assert_eq!(parse_hex("0x80000"), Some(0x80000));
        assert_eq!(parse_hex("fe201000"), Some(0xfe20_1000));
        assert_eq!(parse_hex("FFFFFFFFFFFFFFFF"), Some(usize::MAX));
        for bad in ["", "0x", "0xg", "12 ", "-1", "0x0x1", "10000000000000000"] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    fn decode(s: &str) -> Option<(Code, usize, u64, u64, u64, u64)> {
        decode_args(&mut s.split_whitespace())
    }

    #[test]
    fn decode_command() {
        assert_eq!(
            decode("surf 5 20000 2000 1"),
            Some((Surface, 5, 20_000, 2_000, 1, DEFAULT_WARMUP))
        );
        assert_eq!(
            decode("rep 4 0 1 7 0"),
            Some((Repetition, 4, 0, 1, 7, 0)),
            "p = 0 and no warm-up are fine"
        );
        for bad in [
            "",
            "surf",
            "surf 5 20000 2000",         // no seed
            "surf 5 20000 2000 1 10 9",  // one too many
            "toric 5 20000 2000 1",      // no such code
            "surf 4 20000 2000 1",       // even d
            "surf five 20000 2000 1",    // not a number
            "surf 5 1000001 2000 1",     // p above 1
            "surf 5 -1 2000 1",          // p below 0
            "surf 5 20000 0 1",          // no shots
            "surf 5 20000 4294967296 1", // more than the histograms count
            "surf 5 20000 2000 0",       // xorshift can't start from 0
            "surf 5 20000 2000 1 x",     // bad warm-up
            "surf 5 20000 2000 1 4294967296",
        ] {
            assert_eq!(decode(bad), None, "{bad:?}");
        }
        assert!(decode("surf 5 1000000 4294967295 1 4294967295").is_some()); // the limits
    }

    #[test]
    fn stream_command() {
        let stream = |s: &str| stream_args(&mut s.split_whitespace());
        assert_eq!(
            stream("surf 13 50000 100 1 1000"),
            Some((Surface, 13, 50_000, 100, 1, 1000, DEFAULT_WARMUP))
        );
        assert_eq!(
            stream("surf 13 50000 100 1 0 5"),
            Some((Surface, 13, 50_000, 100, 1, 0, 5)),
            "a period of 0 means no schedule"
        );
        assert_eq!(stream("surf 13 50000 100 1"), None); // no period
        assert_eq!(stream("surf 13 50000 100 1 1000 5 6"), None);
        assert!(stream("surf 13 50000 100 1 1000000000").is_some());
        assert_eq!(stream("surf 13 50000 100 1 1000000001"), None);
        // d = 47 has 1104 checks, more than a shot has room for: krust would stop
        assert!(stream("surf 45 1000000 100 1 1000").is_some());
        assert_eq!(stream("surf 47 20000 100 1 1000"), None);
        assert!(decode("surf 47 20000 100 1").is_some()); // no stream, no such limit
    }

    #[test]
    fn mstream_command() {
        let mstream = |s: &str, max| mstream_args(&mut s.split_whitespace(), max);
        assert_eq!(
            mstream("surf 5 20000 100000 1 10000 3", 3),
            Some((Surface, 5, 20_000, 100_000, 1, 10_000, 3, DEFAULT_WARMUP))
        );
        // no period, no cores
        assert_eq!(mstream("surf 5 20000 2000 1", 3), None);
        assert_eq!(mstream("surf 5 20000 2000 1 10000", 3), None);
        assert_eq!(mstream("surf 5 20000 2000 1 10000 0", 3), None);
        assert_eq!(mstream("surf 5 20000 2000 1 10000 4", 3), None);
        assert_eq!(mstream("surf 5 20000 2000 1 10000 2", 1), None); // -smp 2
        assert_eq!(mstream("surf 5 20000 2000 1 10000 1", 0), None); // one core
        assert!(mstream("rep 1025 20000 2000 1 10000 3", 3).is_some());
        assert_eq!(mstream("rep 1026 20000 2000 1 10000 3", 3), None);
    }

    #[test]
    fn wstream_command() {
        let wstream = |s: &str| wstream_args(&mut s.split_whitespace(), 3);
        let args = WindowArgs {
            n: 1000,
            seed: 7,
            period_ns: 2000,
            commit: 5,
            buffer: 3,
            cores: 2,
            qubits: 2,
            warmup: DEFAULT_WARMUP,
            count: false,
            moves: false,
            busy: false,
            replay: false,
        };
        assert_eq!(wstream("1000 7 2000 5 3 2"), Some(args));
        assert_eq!(wstream("1000 7 2000 5 3 2x1"), Some(args));
        assert_eq!(
            wstream("1000 7 2000 5 3 3x4 10"),
            Some(WindowArgs {
                cores: 3,
                qubits: 12,
                warmup: 10,
                ..args
            })
        );
        // the same shapes, by the number in all; and those that have no `x`
        for (shape, cores, qubits) in [
            ("2:2", 2, 2),
            ("3:12", 3, 12),
            ("1:4", 1, 4),
            ("3:4", 3, 4),
            ("3:7", 3, 7),
            ("2:3", 2, 3),
            ("1:1", 1, 1),
            ("2:8", 2, 8),
        ] {
            let line = format!("1000 7 2000 5 3 {shape}");
            let want = WindowArgs {
                cores,
                qubits,
                ..args
            };
            assert_eq!(wstream(&line), Some(want), "{line}");
        }
        for wrong in [
            "2x",
            "x2",
            "2x0",
            "0x2",
            "2x5",
            "4x1",
            "2x2x2",
            "2 x2",
            "2X2",
            "-1x2",
            // more than four for a core, fewer than one, and neither one thing nor the other
            "3:13",
            "2:9",
            "3:2",
            "2:0",
            "0:0",
            "4:4",
            "3:",
            ":3",
            ":",
            "2:2:2",
            "2x2:4",
            "2:4x1",
            "2: 4",
            "2:-4",
            "9223372036854775808x2",
        ] {
            let line = format!("1000 7 2000 5 3 {wrong}");
            assert_eq!(wstream(&line), None, "{line}");
        }
        assert_eq!(
            wstream("1000 7 2000 5 3 2 10 count"),
            Some(WindowArgs {
                warmup: 10,
                count: true,
                ..args
            })
        );
        assert_eq!(
            wstream("1000 7 2000 5 3 2 10 move"),
            Some(WindowArgs {
                warmup: 10,
                moves: true,
                ..args
            })
        );
        let busy = WindowArgs {
            warmup: 10,
            busy: true,
            ..args
        };
        assert_eq!(wstream("1000 7 2000 5 3 2 10 busy"), Some(busy));
        assert_eq!(
            wstream("1000 7 2000 5 3 2:5 10 busy"),
            Some(WindowArgs { qubits: 5, ..busy })
        );
        assert!(
            wstream("1000 7 2000 5 3 3:3 0 move").is_some(),
            "one a core"
        );
        assert_eq!(
            wstream("1000 7 2000 5 3 2 10 count busy"),
            Some(WindowArgs {
                count: true,
                ..busy
            })
        );
        let all = WindowArgs {
            count: true,
            replay: true,
            ..busy
        };
        for words in [
            "count busy replay",
            "replay count busy",
            "busy replay count",
        ] {
            let line = format!("1000 7 2000 5 3 2 10 {words}");
            assert_eq!(wstream(&line), Some(all), "in any order");
        }
        let replay = wstream("1000 7 2000 5 3 3:7 10 replay").unwrap();
        assert!(replay.replay && !replay.count && !replay.busy && replay.qubits == 7);
        for wrong in [
            "3 10 busy", // no core left for it
            "2 busy",
            "2 10 busy busy",
            "3 10 replay replay",
            "2 10 move replay",
            "2 replay",
            "2 10 move busy",
            "2 10 count move",
            "2 10 count busy 1",
        ] {
            let line = format!("1000 7 2000 5 3 {wrong}");
            assert_eq!(wstream(&line), None, "{line}");
        }
        assert_eq!(
            wstream("1000 7 2000 5 3 2 0"),
            Some(WindowArgs { warmup: 0, ..args })
        );
        assert!(wstream("1 1 1 1 0 1").is_some(), "no buffer is allowed");
        for bad in [
            "",
            "1000 7 2000 5 3", // no cores
            "0 7 2000 5 3 2",  // no shots
            "4294967296 7 2000 5 3 2",
            "1000 0 2000 5 3 2", // xorshift can't start from 0
            "1000 7 0 5 3 2",    // rounds need a clock
            "1000 7 2000 0 3 2", // would never advance
            "1000 7 2000 1025 3 2",
            "1000 7 2000 5 1025 2",
            "1000 7 2000 5 -1 2",
            "1000 7 2000 5 3 0",
            "1000 7 2000 5 3 4",       // more cores than there are
            "1000 7 2000 5 3 2 0 0",   // not `count`
            "1000 7 2000 5 3 2 count", // which warm-up?
            "1000 7 2000 5 3 2 4294967296",
            "1000 7 2000 5 3 2 0 count 0", // one too many
            "1000 7 2000 5 3 2 0 move 0",
            "1000 7 2000 5 3 1 0 move",   // no other core to move to
            "1000 7 2000 5 3 2x2 0 move", // one qubit a core
            "1000 7 2000 5 3 2:3 0 move",
        ] {
            assert_eq!(wstream(bad), None, "{bad:?}");
        }
    }
}
