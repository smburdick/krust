#!/usr/bin/env python3
"""Drive NuttX's shell over QEMU's serial console: wait for the `nsh> `
prompt, type one command, wait for it to finish, power the machine off.

    console.py [--timeout S] --run "qecbench surf 5 80000 100000 1" -- \\
        qemu-system-aarch64 ... -serial stdio ...

Everything the guest prints is copied to stdout as it arrives, line by
line, with the shell's terminal escape codes removed, so the output can be
piped to `tee` and read by bench/plot.py. Exit status: 0 if the command ran
and the machine powered off, 1 on timeout.
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

PROMPT = b"nsh> "
ESCAPES = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--run", required=True, help="the shell command to run")
    ap.add_argument("--timeout", type=float, default=3600,
                    help="give up after this many seconds (default 3600)")
    ap.add_argument("qemu", nargs=argparse.REMAINDER, help="-- qemu command line")
    a = ap.parse_args()
    cmd = a.qemu[1:] if a.qemu[:1] == ["--"] else a.qemu
    if not cmd:
        ap.error("no QEMU command given")

    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, bufsize=0)
    out = sys.stdout.buffer
    deadline = time.monotonic() + a.timeout
    line = b""          # output not yet printed (no newline yet)
    seen = b""          # output since the last thing we typed, for prompts
    state = "boot"      # boot -> running -> poweroff

    def send(text):
        p.stdin.write(text.encode() + b"\n")
        p.stdin.flush()

    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            out.write(line + b"\nconsole.py: timed out\n")
            out.flush()
            p.kill()
            return 1
        ready, _, _ = select.select([p.stdout], [], [], min(left, 1.0))
        if not ready:
            if p.poll() is not None:
                break
            continue
        chunk = os.read(p.stdout.fileno(), 65536)
        if not chunk:
            break
        line += chunk
        seen += chunk
        # print complete lines, without escape codes or carriage returns
        *done, line = line.split(b"\n")
        for d in done:
            out.write(ESCAPES.sub(b"", d).rstrip(b"\r") + b"\n")
        out.flush()

        if PROMPT in seen:
            seen = b""
            if state == "boot":
                state = "running"
                send(a.run)
            elif state == "running":
                state = "poweroff"
                send("poweroff")

    if line:
        out.write(ESCAPES.sub(b"", line).rstrip(b"\r") + b"\n")
    out.flush()
    try:
        p.wait(timeout=10)
    except subprocess.TimeoutExpired:
        p.kill()
    return 0 if state == "poweroff" else 1


if __name__ == "__main__":
    sys.exit(main())
