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
The rest of the shell is checked too: reading an address that isn't there, what the
page tables allow, colored pages, arguments that must be refused, and last a stack
overflow, which krust must report. `reboot` must bring krust back up.

Exit status 0 if everything was right, 1 otherwise.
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
# In a replay of 8000 shots, by the number of qubits. bench/tests/answers.rs has them too.
REPLAYED = {3: 1251, 4: 1660}
# Each command, and how many logical failures it must report (None: it's not a
# decoding command).
COMMANDS = {
    "el": None,
    f"decode {EXPERIMENT} 100": FAILURES,
    f"decode1 {EXPERIMENT} 100": FAILURES,
    f"stream {EXPERIMENT} 200000 100": FAILURES,
    **{f"mstream {EXPERIMENT} 200000 {cores} 100": FAILURES for cores in (2, 1, 3)},
    # A busy core next to the decoders changes no answer either, and it must be back
    # for the run on three cores.
    f"wstream {WINDOWS} 1 100 busy": sum(QUBITS[:1]),
    f"wstream {WINDOWS} 2 100 busy": sum(QUBITS[:2]),
    # Qubits that change cores: the answers must stay the same.
    f"wstream {WINDOWS} 2 100 move": sum(QUBITS[:2]),
    f"wstream {WINDOWS} 3 100 move": sum(QUBITS[:3]),
    # Cores, and logical qubits for each, or in all. In an order that makes cores 2 and 3
    # sit out a run between two that they are in.
    **{f"wstream {WINDOWS} {shape} 100": sum(QUBITS[:n])
       for shape, n in (("3", 3), ("1", 1), ("3x2", 6), ("1x4", 4), ("2", 2), ("2x3", 6),
                        ("3:4", 4), ("2:5", 5), ("3:5", 5), ("2:3", 3))},
    # A replay: 6453 shots, and then the first 1547 of them again. Which other work a
    # core has changes nothing.
    "wstream 8000 1 20000 5 5 3:4 100 replay": REPLAYED[4],
    "wstream 8000 1 20000 5 5 2:3 100 replay busy": REPLAYED[3],
    "hist excess": None,
    # The code and the distance change from one run to the next; and the largest
    # distance a stream may have, with every shot full of defects.
    "mstream rep 9 200000 1000 1 100000 3 10": 16,
    "mstream surf 7 50000 1000 1 200000 2 10": 25,
    "mstream surf 45 500000 20 1 1000000 3 0": 10,
    "hist latency": None,
    "noise 2 100000": None,
    "ticks": None,
    "peek 0": None,  # QEMU's flash
    "peek 50000000": None,  # beyond the 128 MB of RAM
    "layout": None,
    "calloc f0": None,
    "free 123 x": None,
    "stream surf 47 20000 10 1 1000": None,  # refused: a shot could be too big
    "mstream rep 1026 20000 10 1 1000 3": None,
    "wstream 1000 1 1000 5 5 4": None,  # there is no fourth decoder core
    "wstream 1000 1 1000 5 5 3:2": None,  # nothing for the third core
    "reboot": None,  # comes back to the prompt of the next boot
    "tables": None,
}
TIMEOUT = 120  # seconds per step; QEMU emulates every instruction, so be generous


def read_until_prompt(qemu, what):
    """Copy the guest's output to stdout until the shell prompt appears."""
    return read_until(qemu, PROMPT, what)


def read_until(qemu, end, what):
    seen = b""
    deadline = time.monotonic() + TIMEOUT
    while end not in seen:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError(f"no {end.decode()!r} within {TIMEOUT} s after {what!r}")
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


def start(kernel):
    return subprocess.Popen(
        ["qemu-system-aarch64", "-machine", "virt,gic-version=2",
         "-cpu", "cortex-a57", "-m", "128M", "-smp", "4",
         "-display", "none", "-monitor", "none", "-net", "none",
         "-serial", "stdio", "-kernel", kernel],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, bufsize=0)


def run(qemu, cmd):
    """Type a command and return what comes back, prompt included."""
    qemu.stdin.write(cmd.encode() + b"\r")
    qemu.stdin.flush()
    return read_until_prompt(qemu, cmd)


def drawn_colors(kind, seed, table, n):
    """The colors that a random layout gives the first `n` pages of a table: the same sum
    as `Colors` in kcore/src/pages.rs, done here once more."""
    mask = 2 ** 64 - 1
    x = (seed + (table + 1) * 0x9E3779B97F4A7C15) & mask
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9 & mask
    x = (x ^ x >> 27) * 0x94D049BB133111EB & mask
    x = max(x ^ x >> 31, 1)
    colors = []
    for _ in range(n):
        x ^= x << 13 & mask
        x ^= x >> 7
        x ^= x << 17 & mask
        colors.append((x >> 32) % 16)
    if kind == "shift":
        return [(colors[0] + i) % 16 for i in range(n)]
    return colors


def table_checks(text):
    """`tables` prints where every page of the decoder's tables is. Are they where this
    build should have put them? Yields what is wrong."""
    text = text.replace("\r", "")
    if "!" in text:
        yield f"`tables`: {text.strip()[-200:]}"
    tables = [(name, int(pages), [int(c, 16) for c in re.sub(r"\s", "", colors)])
              for name, pages, colors in
              re.findall(r"^(\w[\w ]*): (\d+) pages, colors\n((?:  [0-9a-f]+\n)+)", text, re.M)]
    layout = re.search(r"^layout: (\w+) .*, seed (\d+)$", text, re.M)
    names = ["core 1", "core 2", "core 3"] + (["experiment", "windows"] if layout else [])
    if [name for name, *_ in tables] != names:
        yield f"`tables` shows {[name for name, *_ in tables]}, not {names}"
        return
    quarters = all(set(c) == set(range(4 * i, 4 * i + 4)) for i, (_, _, c) in enumerate(tables, 1))
    for number, (name, pages, colors) in enumerate(tables, 1):
        if len(colors) != pages:
            yield f"`tables`: {name} has {pages} pages but {len(colors)} colors"
        elif layout and colors != drawn_colors(layout[1], int(layout[2]), number, pages):
            yield f"{name} is not where seed {layout[2]} puts it"
        elif not layout and not quarters and any(
                b != (a + 1) % 16 for a, b in zip(colors, colors[1:])):
            yield f"{name} is not in one piece"


def shell_checks(outputs):
    """What the commands that decode nothing must say. Yields what is wrong."""
    out = {cmd: text.replace("\r", "") for cmd, text in outputs.items()}
    samples = [int(n) for n in re.findall(r"^\d+,\d+,(\d+)$", out["hist latency"], re.M)]
    if sum(samples) != 20 or "histogram latency: 20 samples" not in out["hist latency"]:
        yield f"`hist latency` has {sum(samples)} samples, not the last mstream's 20"
    if not re.search(r"^[1-9]\d*$", out["ticks"], re.M):
        yield "`ticks`: the timer never ticked"
    if not re.search(r"0x0+: 0x", out["peek 0"]):
        yield "`peek 0` read nothing"
    if "Bus error" not in out["peek 50000000"]:
        yield "`peek` of an address without memory: no bus error"
    if not (page := re.search(r"color (\d+)", out["calloc f0"])) or int(page[1]) not in range(4, 8):
        yield "`calloc f0` gave no page of color 4 to 7"
    for cmd in ("free 123 x", "stream surf 47 20000 10 1 1000", "mstream rep 1026 20000 10 1 1000 3",
                "wstream 1000 1 1000 5 5 4"):
        if "usage:" not in out[cmd]:
            yield f"{cmd!r} was not refused"


def main():
    kernel = sys.argv[1] if len(sys.argv) > 1 else "bin/kernel.elf"
    qemu = start(kernel)
    outputs = {}
    try:
        read_until_prompt(qemu, "boot")
        for cmd in COMMANDS:
            outputs[cmd] = run(qemu, cmd)
        # .text may be read and not written; the first address is from `layout`
        text = re.search(r"\.text\s+0x([0-9a-f]+)", outputs["layout"])
        outputs["at"] = run(qemu, f"at {text[1] if text else 0}")
        # Last, because it stops the kernel: there's no prompt to wait for.
        qemu.stdin.write(b"overflow\r")
        qemu.stdin.flush()
        outputs["overflow"] = read_until(qemu, b"Kernel stack overflow.", "overflow")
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
    for problem in [*shell_checks(outputs), *table_checks(outputs["tables"])]:
        print(f"smoke: FAIL: {problem}")
        ok = False
    if not re.search(r"read : PA.*\r?\n.*write: fault", outputs["at"]):
        print(f"smoke: FAIL: .text is not read-only: {outputs['at']}")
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
        if cmd.startswith("wstream") and COMMANDS[cmd]:
            shots, shape = int(cmd.split()[1]), cmd.split()[6]
            cores, _, each = shape.partition("x")
            qubits = int(shape.split(":")[1]) if ":" in shape else int(cores) * int(each or 1)
            windows = 5 * shots * qubits  # 30 rounds: 5 windows
            if cmd.endswith("move"):  # a shot's first window is left out
                kinds = re.findall(r"^  (?:stay|mov)ed .*\((\d+) windows\)", outputs[cmd], re.M)
                if len(kinds) != 2 or sum(map(int, kinds)) != windows * 4 // 5:
                    print(f"smoke: FAIL: {cmd!r}: timed {kinds} windows")
                    ok = False
                continue
            if "replay" in cmd:  # the first 6453 shots have nothing to be compared with
                again = 5 * (shots - 6453) * qubits
                if (f"\nexcess: {again} samples" not in outputs[cmd].replace("\r", "")
                        or not re.search(r"^stalls: \d+ of more than 100 us in 4\.800 s",
                                         outputs[cmd], re.M)):
                    print(f"smoke: FAIL: {cmd!r}: not {again} windows compared")
                    ok = False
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
        print(f"smoke: ok, {right} runs with the right number of logical failures, and the shell "
              "does what it should")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
