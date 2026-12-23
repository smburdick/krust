#!/usr/bin/env python3
"""The same experiment on krust and on this machine must give the same answers.

    python3 kernel/integ.py small.dem [bin/kernel.elf [target/release/bench]]

The kernel must have been built with KRUST_DEM=small.dem. Boots it in QEMU, runs
`wstream` on 1 to 3 cores with 1 to 4 logical qubits each, moving and not, and runs
the bench on the same shots here. Compared for each run: the experiment's size, how
it was cut into windows, how many windows were timed, and the logical failures.
QEMU's times mean nothing, so times are not compared.

kernel/smoke.py checks krust against known numbers, but only with the repetition
code that is built in. This is the check to run on an experiment before giving it
hours on the Pi, and it needs no Stim:

    cargo run --release -p bench --example surface_dem -- 5 14 0.02 > small.dem
    KRUST_DEM=small.dem make && cargo build --release -p bench
    python3 kernel/integ.py small.dem
"""
import re
import subprocess
import sys

import smoke  # kernel/smoke.py: talks to QEMU

N, SEED, PERIOD = 1000, 7, 30_000  # shots, seed, ns between rounds
SHAPES = [(1, 1, ""), (2, 1, ""), (3, 1, ""), (1, 4, ""), (3, 2, ""), (2, 1, "move"), (3, 1, "move")]
WINDOWS = [(5, 5), (3, 4), (5, 0)]  # rounds to commit, and to look beyond


def facts(text):
    """What must be the same everywhere."""
    text = text.replace("\r", "")
    size = re.search(r"\d+ detectors, \d+ edges, \d+ mechanisms n=\d+ seed=\d+", text)
    cut = re.search(r"^windows: .*$", text, re.M)
    fails = re.search(r"^logical failures: (\d+)", text, re.M)
    counts = re.findall(r"^(\w+): (\d+) samples", text, re.M)
    # `stayed` and `moved` are drawn at random, but from the seed
    return dict(size=size and size[0], windows=cut and cut[0],
                failures=fails and int(fails[1]), samples=dict(counts))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__.split("\n\n")[1])
    dem, kernel, bench = (sys.argv[1:] + ["bin/kernel.elf", "target/release/bench"][len(sys.argv) - 2:])[:3]
    bad = runs = 0
    qemu = smoke.start(kernel)
    try:
        smoke.read_until_prompt(qemu, "boot")
        for commit, buffer in WINDOWS:
            for cores, qubits, move in SHAPES:
                here = subprocess.run(
                    [bench, "--dem", dem, str(N), str(SEED), "--window", str(commit), str(buffer),
                     "--stream", str(PERIOD), "--decoders", str(cores), "--qubits", str(qubits),
                     "--warmup", "10"] + (["--move"] if move else []),
                    capture_output=True, text=True, timeout=600).stdout
                command = (f"wstream {N} {SEED} {PERIOD} {commit} {buffer} {cores}x{qubits} 10 "
                           f"{move}").strip()
                there = smoke.run(qemu, command)
                a, b = facts(there), facts(here)
                runs += 1
                if a != b or a["failures"] is None:
                    bad += 1
                    print(f"\ninteg: FAIL: {command}\n  krust {a}\n  bench {b}")
    except TimeoutError as e:
        sys.exit(f"\ninteg: FAIL: {e}")
    finally:
        qemu.kill()
    if not a["failures"]:
        bad += 1
        print("\ninteg: FAIL: no logical failures at all: nothing was compared")
    print(f"\ninteg: {runs - bad} of {runs} runs agree with {bench}" + ("" if bad else ": ok"))
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
