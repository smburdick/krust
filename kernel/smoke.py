#!/usr/bin/env python3
"""Boot krust in QEMU, run each decoding command once, and check the results.

    python3 kernel/smoke.py [bin/kernel.elf]

Used by CI (.github/workflows/ci.yml) after it builds the kernel; it runs the
same way on a Mac or Linux machine with qemu-system-aarch64 installed.

Every command decodes shots whose answers are known: how many of them end in a
logical failure. decode, decode1, stream and mstream run the same experiment, so
they must all find the same number. wstream decodes sliding windows of the
built-in repetition code, and the test `answers_for_the_boot_test` in
decoder/src/window.rs says how many failures each of its logical qubits has.
Exit status 0 if every command came back to the prompt with the right count, 1
otherwise. `reboot` must bring krust back up.
"""
# TODO(test, P1): run this against the real Pi, over its serial port (a
# --serial /dev/cu.usbserial-0001 option). Both bugs of Dec 21 were invisible
# in QEMU: taking a lock before the MMU was on, and a UART that only
# interrupts once 16 bytes have arrived. QEMU will never catch that kind.
#
# TODO(test, P2): boot the Pi 4 image too (qemu -M raspi4b, QEMU 9 or later;
# CI's Ubuntu may be older). CI only checks that it compiles, so the EL2 to EL1
# drop and the spin-table wake-up never run there.
#
# TODO(test, P2): mstream with the code and distance changing from one run to
# the next, as the experiments on the Pi do, and with the repetition code.
#
# TODO(test, P2): the parts of the kernel the experiments don't touch:
# - `peek` of an unmapped address reports an error and the shell survives;
# - `at` on .text allows reads and refuses writes (addresses from `layout`);
# - `calloc f0` only ever returns colors 4 to 7;
# - `ticks` goes up by about 1 a second;
# - `hist latency` after mstream adds up to n samples;
# - `overflow` reports a stack overflow (last: it stops the kernel).

import os
import re
import select
import subprocess
import sys
import time

PROMPT = b"krust> "
EXPERIMENT = "surf 5 20000 2000 1"  # code, distance, p in ppm, shots, seed
FAILURES = 6  # of those 2000 shots
WINDOWS = "2000 1 20000 5 5"  # shots, seed, ns between rounds, commit, buffer
QUBITS = [102, 104, 105, 113, 82, 111]  # failures of each logical qubit
# Each command, and how many logical failures it must report (None: it's not a
# decoding command).
COMMANDS = {
    "el": None,
    f"decode {EXPERIMENT} 100": FAILURES,
    f"decode1 {EXPERIMENT} 100": FAILURES,
    f"stream {EXPERIMENT} 200000 100": FAILURES,
    **{f"mstream {EXPERIMENT} 200000 {cores} 100": FAILURES for cores in (2, 1, 3)},
    # Qubits that change cores: the answers must stay the same.
    f"wstream {WINDOWS} 2 100 move": sum(QUBITS[:2]),
    f"wstream {WINDOWS} 3 100 move": sum(QUBITS[:3]),
    # Cores, and logical qubits for each. In an order that makes cores 2 and 3
    # sit out a run between two that they are in.
    **{f"wstream {WINDOWS} {shape} 100": sum(QUBITS[:n])
       for shape, n in (("3", 3), ("1", 1), ("3x2", 6), ("1x4", 4), ("2", 2), ("2x3", 6))},
    "noise 2 100000": None,
    "reboot": None,  # comes back to the prompt of the next boot
}
TIMEOUT = 120  # seconds per step; QEMU emulates every instruction, so be generous


def read_until_prompt(qemu, what):
    """Copy the guest's output to stdout until the shell prompt appears."""
    seen = b""
    deadline = time.monotonic() + TIMEOUT
    while PROMPT not in seen:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError(f"no prompt within {TIMEOUT} s after {what!r}")
        ready, _, _ = select.select([qemu.stdout], [], [], left)
        if not ready:
            continue
        chunk = os.read(qemu.stdout.fileno(), 65536)
        if not chunk:
            raise TimeoutError(f"QEMU exited during {what!r}")
        sys.stdout.buffer.write(chunk.replace(b"\r", b""))
        sys.stdout.flush()
        seen += chunk
    return seen.decode(errors="replace")


def main():
    kernel = sys.argv[1] if len(sys.argv) > 1 else "bin/kernel.elf"
    qemu = subprocess.Popen(
        ["qemu-system-aarch64", "-machine", "virt,gic-version=2",
         "-cpu", "cortex-a57", "-m", "128M", "-smp", "4",
         "-display", "none", "-monitor", "none", "-net", "none",
         "-serial", "stdio", "-kernel", kernel],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, bufsize=0)
    outputs = {}
    try:
        read_until_prompt(qemu, "boot")
        for cmd in COMMANDS:
            qemu.stdin.write(cmd.encode() + b"\r")
            qemu.stdin.flush()
            outputs[cmd] = read_until_prompt(qemu, cmd)
    except TimeoutError as e:
        print(f"\nsmoke: FAIL: {e}")
        return 1
    finally:
        qemu.kill()

    print()
    ok = True
    if "EL1" not in outputs["el"]:
        print("smoke: FAIL: `el` did not print EL1")
        ok = False
    if "PMM initialized" not in outputs["reboot"]:
        print("smoke: FAIL: `reboot` did not boot again")
        ok = False
    right = 0
    for cmd, expected in COMMANDS.items():
        if expected is None:
            continue
        found = re.findall(r"logical failures: (\d+)", outputs[cmd])
        if found == [str(expected)]:
            right += 1
        else:
            print(f"smoke: FAIL: {cmd!r}: expected {expected} logical failures, got "
                  f"{' and '.join(found) or 'no count at all'}")
            ok = False
    # Everything a window run measures: each window once, on all three histograms.
    for cmd in COMMANDS:
        if cmd.startswith("wstream"):
            shots, (cores, _, each) = int(cmd.split()[1]), cmd.split()[6].partition("x")
            windows = 5 * shots * int(cores) * int(each or 1)  # 30 rounds: 5 windows
            if cmd.endswith("move"):  # a shot's first window is left out
                kinds = re.findall(r"^  (?:stay|mov)ed .*\((\d+) windows\)", outputs[cmd], re.M)
                if len(kinds) != 2 or sum(map(int, kinds)) != windows * 4 // 5:
                    print(f"smoke: FAIL: {cmd!r}: timed {kinds} windows")
                    ok = False
                continue
            for label in ("latency", "ontime", "decode"):
                if f"\n{label}: {windows} samples" not in outputs[cmd].replace("\r", ""):
                    print(f"smoke: FAIL: {cmd!r}: not {windows} {label} samples")
                    ok = False
    # The noise is QEMU's here, so what it finds means nothing; that every core
    # watched does. One that didn't would report no gaps, and hardly any readings.
    watched = re.findall(r"^core (\d): \d+ gaps, .* a reading every (\d+) ns",
                         outputs["noise 2 100000"], re.M)
    if [core for core, _ in watched] != list("0123") or any(int(ns) > 100_000 for _, ns in watched):
        print(f"smoke: FAIL: `noise` did not watch on every core: {watched}")
        ok = False
    if ok:
        print(f"smoke: ok, {right} runs with the right number of logical failures")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
