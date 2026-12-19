#!/usr/bin/env python3
"""Boot krust in QEMU, run each decoding command once, and check the results.

    python3 kernel/smoke.py [bin/kernel.elf]

Used by CI (.github/workflows/ci.yml) after it builds the kernel; it runs the
same way on a Mac or Linux machine with qemu-system-aarch64 installed.

The four decoding commands (decode, decode1, stream, mstream) all run the
same experiment, so for the same arguments they must report the same number
of logical failures; a difference means one of the paths decoded a shot
wrongly. Exit status 0 if every command came back to the prompt and the
counts agree, 1 otherwise.
"""
import os
import re
import select
import subprocess
import sys
import time

PROMPT = b"krust> "
EXPERIMENT = "surf 5 20000 2000 1"  # code, distance, p in ppm, shots, seed
COMMANDS = [
    "el",
    f"decode {EXPERIMENT} 100",
    f"decode1 {EXPERIMENT} 100",
    f"stream {EXPERIMENT} 200000 100",
    f"mstream {EXPERIMENT} 200000 2 100",
]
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
    failures = {}
    for cmd in COMMANDS[1:]:
        found = re.findall(r"logical failures: (\d+)", outputs[cmd])
        if len(found) != 1:
            print(f"smoke: FAIL: {cmd!r} printed {len(found)} 'logical failures' lines")
            ok = False
        else:
            failures[cmd.split()[0]] = int(found[0])
    if len(set(failures.values())) > 1:
        print(f"smoke: FAIL: logical failure counts differ: {failures}")
        ok = False
    if ok:
        print(f"smoke: ok, every command agrees: {failures}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
