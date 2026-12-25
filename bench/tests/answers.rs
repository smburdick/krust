//! Run the built program, and check how many logical failures it finds against
//! known answers. However the work is cut up and shared out, the shots are the
//! same, so the count must be too. krust is held to the same numbers, by
//! kernel/smoke.py.

use std::process::Command;

include!("../../decoder/repetition_dem.rs");

/// The failures that `bench <line>` reports.
fn failures(line: &str) -> u64 {
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args(line.split_whitespace())
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "bench {line}\n{text}");
    let count = text
        .lines()
        .find_map(|l| l.strip_prefix("logical failures: "));
    let count = count.unwrap_or_else(|| panic!("no count: bench {line}\n{text}"));
    count.split(' ').next().unwrap().parse().unwrap()
}

#[test]
fn whole_shots() {
    assert_eq!(failures("surf 5 80000 100000 1"), 9874);
    assert_eq!(failures("surf 5 20000 2000 1"), 6);
    for decoders in 1..=3 {
        let line = format!("surf 5 80000 20000 1 --stream 1000 --decoders {decoders}");
        assert_eq!(failures(&line), 1956, "{decoders} decoders");
    }
}

/// The failures of each of the first six logical qubits, in 2000 shots: the test
/// `answers_for_the_boot_test` in decoder/src/window.rs has them too.
const QUBITS: [u64; 6] = [102, 104, 105, 113, 82, 111];

#[test]
fn sliding_windows() {
    let path = std::env::temp_dir().join(format!("krust-{}.dem", std::process::id()));
    std::fs::write(&path, repetition_dem(5, 29, 0.03)).unwrap();
    let base = format!("--dem {} 2000 1 --window 5 5", path.display());
    assert_eq!(failures(&base), QUBITS[0]);
    for (decoders, qubits) in [(1, 1), (2, 1), (3, 1), (1, 4), (3, 2), (2, 3)] {
        let line = format!("{base} --stream 5000 --decoders {decoders} --qubits {qubits}");
        let expected: u64 = QUBITS[..decoders * qubits].iter().sum();
        assert_eq!(
            failures(&line),
            expected,
            "{decoders} decoders, {qubits} each"
        );
    }
    // and shared out unevenly
    for (decoders, qubits) in [(3, 4), (2, 5), (3, 5), (2, 3)] {
        let line = format!("{base} --stream 5000 --decoders {decoders} --all-qubits {qubits}");
        let expected: u64 = QUBITS[..qubits].iter().sum();
        assert_eq!(failures(&line), expected, "{qubits} on {decoders}");
    }
    // A replay goes through 6453 shots, and then through the first 1547 again.
    let base = format!("--dem {} 8000 1 --window 5 5", path.display());
    for (decoders, qubits, expected) in [(1, 1, 413), (2, 3, 1251), (3, 4, 1660)] {
        let line = format!(
            "{base} --stream 5000 --decoders {decoders} --all-qubits {qubits} --warmup 100 --replay"
        );
        assert_eq!(
            failures(&line),
            expected,
            "replayed, {qubits} on {decoders}"
        );
    }
    std::fs::remove_file(&path).unwrap();
}
