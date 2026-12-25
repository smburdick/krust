#!/usr/bin/env python3
"""Tests of bench/batch.py: python3 bench/test_batch.py

There is no Pi here. `ssh` and `scp` are replaced by scripts that run
batch.py's real shell commands against a directory laid out like the Pi's file
system, and the serial line by a pseudo-terminal with a stand-in for krust on
the other end. Needs nothing but Python and a Unix shell.
"""
import argparse
import contextlib
import glob
import io
import json
import os
import re
import shutil
import sys
import tempfile
import threading
import time
import tty
import unittest
from unittest import mock

import batch
import plot

RESULTS = os.path.join(batch.ROOT, "results")
CMDLINE = "console=tty1 root=PARTUUID=1-02 isolcpus=domain,1-3 rcu_nocbs=1-3 nowatchdog"

SSH = """#!/bin/sh
[ -e FAKE/down ] && exit 255
sed -E 's#(^| )/(boot|proc|sys)/#\\1FAKE/\\2/#g; s#/dev/shm#FAKE/shm#g' > FAKE/script.$$
cd FAKE/home && HOME=FAKE/home PATH=FAKE/stubs:$PATH exec sh FAKE/script.$$
"""
SCP = """#!/bin/sh
for last; do from=$to; to=$last; done
cp "$from" "FAKE/home/${to#*:}"
"""
SUDO = """#!/bin/sh
shift
exec "$@"
"""
REBOOT = """#!/bin/sh
cd FAKE/boot/firmware
file=cmdline.txt
if [ "$1" = '0 tryboot' ]; then
  if grep -q kernel=krust.img tryboot.txt; then touch FAKE/down; exit; fi
  [ -e FAKE/ignore-tryboot ] || file=$(sed -n 's/^cmdline=//p' tryboot.txt)
fi
echo "coherent_pool=1M $(cat $file)" > FAKE/proc/cmdline
echo boot-$$ > FAKE/proc/sys/kernel/random/boot_id
"""
VCGENCMD = """#!/bin/sh
case $1 in measure_temp) echo "temp=42.8'C";; *) echo throttled=0x0;; esac
"""
DMESG = """#!/bin/sh
echo 'Booting Linux'
echo 'Unknown kernel command line parameters "rcu_nocbs=1-3 splash", will be passed to user space.'
"""
# commands that only root would run: noted down, not done
ROOT = """#!/bin/sh
echo "${0##*/} $*" >> FAKE/root
"""
FAILS = """#!/bin/sh
exit 1
"""
# macOS doesn't always have sha256sum; the Pi does
SHA256SUM = """#!PYTHON
import hashlib, sys
print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest(), sys.argv[1])
"""
BENCH = """#!/bin/sh
echo "$@" >> FAKE/bench-args
exec PYTHON FAKE/bench.py "$@"
"""


def run_log(n, seed, period, slow, last):
    """The part of a run's log that matters, as krust and the bench print it:
    n - 1 shots took 30 ticks, one took `slow`."""
    text = (f"rotated surface d=5 p=20000 ppm n={n} seed={seed} warmup=1000\n"
            f"mstream: one syndrome every {period} ns (54 ticks), core 0 -> 2 decoder cores\n"
            f"logical failures: {40 + seed} (2 ppm)\n")
    for label in ("latency", "decoded", "decode"):
        text += f"{label}: {n} samples, 0 >= 1024 ticks\n"
        for name, t in (("p50", 30), ("p99.99", 30), ("max", slow)):
            text += f"  {name:<6}  {t:>7} ticks   {t * 1000 // 54:>9} ns\n"
    return text + last


def window_log(name, n, seed, period, slow, last, count=False, cores=2, qubits=2):
    """The same for a sliding-window run: 10 windows a shot, for `qubits` logical
    qubits on `cores` decoder cores."""
    k = 10 * qubits  # windows a shot
    shared_out = ("a logical qubit each" if qubits == cores else
                  f"{qubits // cores} logical qubits each" if qubits % cores == 0 else
                  f"{qubits} logical qubits in all")
    text = (f"{name}: 6 detectors, 9 edges, 9 mechanisms n={n} seed={seed} warmup=1000\n"
            "windows: 10 per shot, each commits 5 and looks 5 further\n"
            f"wstream: one round every {period} ns (54 ticks), core 0 -> {cores} decoder cores, "
            f"{shared_out}\n"
            f"logical failures: {40 + seed} (2 ppm)\n")
    for label in ("latency", "ontime", "decode"):
        text += (f"{label}: {k * n} samples, 0 >= 1024 ticks\n"
                 f"  p50          30 ticks  555 ns\n  p99.99       30 ticks  555 ns\n"
                 f"  max    {slow:>7} ticks  {slow * 1000 // 54} ns\n")
    text += f"waited: {n} of {k * n} windows were complete\n"
    if count:
        text += ("counted per window, waiting included:\n"
                 f"  cycles                       {slow + seed:>8}.50\n"
                 "  L2 cache misses                   3.07\n")
    return text + last


def replay_log(rounds_s, stalls):
    """What a replay's report has besides: `stalls` as (at, us late, windows, us long)."""
    text = f"stalls: {len(stalls)} of more than 100 us in {rounds_s:.3f} s\n"
    for at, late, windows, over in stalls:
        text += (f"  at {at:.6f} s: up to {late} us late, {windows} window"
                 f"{'s' if windows > 1 else ''}, over after {over} us\n")
    return text + "excess: 9 samples, 0 >= 1024 ticks\n  max   7 ticks  129 ns\n"


def move_log(name, n, seed, period, cost, last, cores=2):
    """A `move` run, half of whose windows took `cost` ns longer."""
    k = 9 * n * cores // 2  # a shot has 10 windows, but the first isn't timed
    text = window_log(name, n, seed, period, 279, "", cores=cores, qubits=cores)
    text = text[:text.index("latency:")]
    for label, p50 in (("stayed", 81), ("moved", 87)):
        text += (f"{label}: {k} samples, 0 >= 1024 ticks\n"
                 f"  p50    {p50:>7} ticks  1 ns\n  max         279 ticks  5166 ns\n")
    return text + (
        "on average, in ns: pick up    decode  put back     total\n"
        f"  stayed             100.0    1500.0      50.0    1650.0  ({k} windows)\n"
        f"  moved            {90 + cost:>7.1f}    1510.0      50.0  {1650 + cost:>8.1f}  "
        f"({k} windows)\n"
        f"a move costs {cost:.1f} ns on average, +- 3.0 (95%)\n" + last)


def noise_log(seconds, cores, gaps):
    """A `noise` run. `gaps`: (core, start in ns, ticks, another task ran)."""
    ns = lambda ticks: ticks * 1000 // 54
    text = f"noise: {seconds} s, gaps of at least 500 ns (27 ticks)\n"
    for c in cores:
        mine = [t for core, _, t, _ in gaps if core == c]
        text += (f"core {c}: {len(mine)} gaps, longest {ns(max(mine, default=0))} ns, "
                 f"{ns(sum(mine))} ns in all; a reading every 37 ns, 90 ns not watching\n")
    text += "longest gaps: core,start_ns,length_ns,switched\n"
    text += "".join(f"{c},{at},{ns(t)},{s}\n" for c, at, t, s in gaps) + "end gaps\n"
    for c in cores:
        mine = sorted(t for core, _, t, _ in gaps if core == c)
        text += (f"histogram core{c}: {len(mine)} samples, counter 54000000 Hz\n"
                 "lo_ticks,hi_ticks,count\n"
                 + "".join(f"{t},{t},{mine.count(t)}\n" for t in sorted(set(mine)))
                 + "end histogram\n")
    return text


def hist_log(label, n, slow):
    return (f"histogram {label}: {n} samples, counter 54000000 Hz\nlo_ticks,hi_ticks,count\n"
            f"30,30,{n - 1}\n{slow},{slow},1\nend histogram\n")


class Krust(threading.Thread):
    """krust at the far end of the serial line, whenever the Pi is `down`."""

    def __init__(self, fake):
        super().__init__(daemon=True)
        self.fake, self.stop, self.commands, self.hang = fake, False, [], False
        self.dem = "small.dem"  # what this krust was built with
        self.gaps = []  # what its `noise` finds
        self.idle = False  # whether its `busy` does nothing
        self.fd, far = os.openpty()
        tty.setraw(far)
        self.path = os.ttyname(far)

    def say(self, text):
        os.write(self.fd, text.replace("\n", "\r\n").encode())

    def run(self):
        down = os.path.join(self.fake, "down")
        while not self.stop:
            if not os.path.exists(down):
                time.sleep(0.01)
                continue
            self.say("firmware chatter\nkrust 0.1.0 (abc, release) on aarch64\n\nkrust> ")
            line = ""
            while os.path.exists(down):
                c = os.read(self.fd, 1).decode()
                if c != "\r":
                    line += c
                    self.say(c)
                    continue
                self.say("\n")
                self.commands.append(line)
                if line == "reboot":
                    self.say("rebooting\n")
                    os.remove(down)
                    os.system(f"{self.fake}/stubs/reboot")
                    break
                if self.hang:
                    line = ""
                    continue
                words, line = line.split(), ""
                if words[0] == "mstream":
                    self.n = int(words[4])
                    self.say(run_log(self.n, int(words[5]), words[6], 279,
                                     "ran with interrupts masked on every core\n"))
                elif words[0] == "wstream":
                    if ":" in words[6]:
                        cores, qubits = map(int, words[6].split(":"))
                    else:
                        cores, each = map(int, (words[6] + "x1").split("x")[:2])
                        qubits = cores * each
                    self.n = 10 * qubits * int(words[1])
                    if words[8:] == ["move"]:
                        self.n = 9 * cores * int(words[1]) // 2
                        self.say(move_log(self.dem, int(words[1]), int(words[2]), words[3], 120,
                                          "ran with interrupts masked on every core\n", cores)
                                 + "krust> ")
                        continue
                    self.say(window_log(self.dem, int(words[1]), int(words[2]), words[3], 279,
                                        "ran with interrupts masked on every core\n",
                                        "count" in words[8:], cores, qubits))
                    if "busy" in words[8:] and not self.idle:
                        self.say("load: core 3 changed a word\n")
                    if "replay" in words[8:]:
                        self.say(replay_log(int(words[1]) * 10 * int(words[3]) / 1e9, []))
                elif words[0] == "noise":
                    self.say(noise_log(int(words[1]), range(4), self.gaps)
                             + "ran with interrupts masked on every core\n")
                elif words[0] == "hist":
                    self.say(hist_log((words + ["decode"])[1], self.n, 279))
                self.say("krust> ")


class Batch(unittest.TestCase):
    def setUp(self):
        self.fake = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.fake, ignore_errors=True)
        pi = mock.patch.dict(os.environ, KRUST_PI="user@pi.test")
        pi.start()
        self.addCleanup(pi.stop)
        self.dir = os.path.join(self.fake, "results")
        for d in ("home", "shm", "stubs", "boot/firmware", "proc/sys/kernel/random",
                  "sys/devices/system/cpu/cpufreq/policy0", "repo/bin",
                  "repo/" + os.path.dirname(batch.BENCH),
                  *(f"sys/kernel/debug/sched/fair_server/cpu{c}" for c in range(4))):
            os.makedirs(os.path.join(self.fake, d))
        for path, text in (("stubs/ssh", SSH), ("stubs/scp", SCP), ("stubs/sudo", SUDO),
                           ("stubs/reboot", REBOOT), ("stubs/vcgencmd", VCGENCMD),
                           ("stubs/sha256sum", SHA256SUM), ("stubs/dmesg", DMESG),
                           ("stubs/sysctl", ROOT), ("stubs/systemctl", ROOT),
                           ("stubs/systemd-run", ROOT),
                           ("stubs/swapoff", FAILS),
                           ("repo/" + batch.BENCH, BENCH), ("repo/" + batch.KRUST, "krust"),
                           ("boot/firmware/config.txt", "[pi4]\narm_boost=1\n"),
                           ("boot/firmware/cmdline.txt", CMDLINE + "\n"),
                           ("boot/firmware/tryboot.txt", "his own\n"),
                           ("proc/cmdline", CMDLINE + "\n"),
                           ("proc/sys/kernel/random/boot_id", "first\n"),
                           ("sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq", "1500000"),
                           ("bench.py", f"""
import sys
sys.path[:0] = [{os.path.dirname(os.path.abspath(__file__))!r}]
from test_batch import *
if sys.argv[1] == "--noise":
    print("bench: config: cpu=1 mlock fifo")
    cores = [1, 2, 3][:int(open("{self.fake}/watching").read())]
    print(noise_log(int(sys.argv[2]), cores, [
        (1, 5_000_000_000, 540, 0), (2, 5_000_002_000, 540, 0), (2, 7_000_000_000, 54, 1),
        (1, 9_000_000_000, 189_000, 1)]), end="")
    sys.exit()
if sys.argv[1] == "--dem":
    _, dem, n, seed, _, _, _, _, period = sys.argv[1:10]
    n, seed = int(n), int(seed)
    print("bench: config: cpu=1 mlock fifo")
    cores = int(sys.argv[sys.argv.index("--decoders") + 1])
    each = int(sys.argv[sys.argv.index("--qubits") + 1]) if "--qubits" in sys.argv else 1
    qubits = (int(sys.argv[sys.argv.index("--all-qubits") + 1]) if "--all-qubits" in sys.argv
              else cores * each)
    if "--move" in sys.argv:
        print(move_log(os.path.basename(dem), n, seed, period, 140 + 10 * seed, "", cores)
              + "".join(hist_log(h, 9 * cores * n // 2, 600) for h in ("stayed", "moved")), end="")
        sys.exit()
    print(window_log(os.path.basename(dem), n, seed, period, 600, "", "--count" in sys.argv,
                     cores, qubits), end="")
    if "--busy" in sys.argv:
        print("load: CPU 0 changed a word")
    if "--replay" in sys.argv:
        print(replay_log(n * 10 * int(period) / 1e9, [(1.5, 2345, 812, 9876), (70.25, 130, 1, 170)]),
              end="")
    # built with --sched?
    more = ["reaction"] if os.path.exists("{self.fake}/sched") else []
    more += ["excess"] if "--replay" in sys.argv else []
    print("".join(hist_log(h, 10 * qubits * n, 600)
                  for h in ("latency", "ontime", "decode", *more)), end="")
    sys.exit(0 if os.path.exists(dem) else 1)
_, _, _, n, seed, _, period = sys.argv[1:8]
n, seed = int(n), int(seed)
print("bench: config: " + ("cpu=1 mlock fifo" if "--fifo" in sys.argv else "untuned"))
if os.path.exists("{self.fake}/bench-fails"):
    print("bench: SCHED_FIFO 50: FAILED (not permitted)")
wrong = os.path.exists("{self.fake}/bench-wrong")
text = run_log(n, seed + wrong, period, 600, "")
print(text + "".join(hist_log(h, n, 600) for h in ("latency", "decoded", "decode")), end="")
""")):
            path = os.path.join(self.fake, path)
            with open(path, "w") as f:
                f.write(text.replace("FAKE", self.fake).replace("PYTHON", sys.executable))
            os.chmod(path, 0o755)
        for c in range(4):
            self.write(f"sys/kernel/debug/sched/fair_server/cpu{c}/runtime", "50000000\n")

        self.krust = Krust(self.fake)
        self.krust.start()
        self.addCleanup(setattr, self.krust, "stop", True)
        real_sleep, old = time.sleep, (batch.ROOT, os.environ["PATH"])
        batch.ROOT = os.path.join(self.fake, "repo")
        os.environ["PATH"] = os.path.join(self.fake, "stubs") + ":" + old[1]
        batch.time.sleep = lambda s: real_sleep(min(s, 0.1))

        def restore():
            batch.ROOT, os.environ["PATH"] = old
            batch.time.sleep = real_sleep
        self.addCleanup(restore)

    def write(self, path, text):
        with open(os.path.join(self.fake, path), "w") as f:
            f.write(text)

    def read(self, path):
        with open(os.path.join(self.fake, path)) as f:
            return f.read()

    def batch(self, *args, what="run"):
        """Run batch.py: (what it printed, the error it ended with or None)."""
        argv, out, error = sys.argv, io.StringIO(), None
        sys.argv = ["batch.py", what, self.dir, *args]
        if what == "run":
            sys.argv += ["--serial", self.krust.path, "--no-build", "--settle", "0"]
            if "--n" not in args and "--replay" not in args:
                sys.argv += ["--n", "200000"]
            if "--boots" not in args:
                sys.argv += ["--boots", "2"]
            if "--periods" not in args:
                sys.argv += ["--periods", "2000,1000"]
        try:
            with contextlib.redirect_stdout(out):
                batch.main()
        except SystemExit as e:
            error = str(e)
        finally:
            sys.argv = argv
        return out.getvalue(), error

    def logs(self):
        return sorted(os.path.basename(p) for p in glob.glob(self.dir + "/*-boot*.txt"))

    def test_whole_batch(self):
        out, error = self.batch()
        self.assertIsNone(error, out)
        self.assertIn("had no effect here: rcu_nocbs=1-3", out)
        self.assertEqual(self.logs(), sorted(
            f"{s}-surf-d5-p20000-{t}ns-boot{b}.txt"
            for s in ("krust", "stock", "tuned") for t in (1000, 2000) for b in (1, 2)))
        for name in self.logs():
            run, = plot.parse(os.path.join(self.dir, name))
            self.assertEqual(run["seed"], int(re.search(r"boot(\d)", name)[1]))
            self.assertEqual(run["period_ns"], int(re.search(r"(\d+)ns", name)[1]))
            self.assertEqual(run["platform"], "krust" if "krust" in name else "linux")

        # each Linux boot had its own command line, and only tuned lost the
        # fair server
        boots = [json.loads(line) for line in self.read("results/boots.jsonl").splitlines()]
        self.assertEqual(len(boots), 6)
        for b in boots:
            if b["system"] == "stock":
                self.assertNotIn("isolcpus", b["cmdline"])
                self.assertNotIn("nowatchdog", b["cmdline"])
                self.assertIn("root=PARTUUID=1-02", b["cmdline"])
            elif b["system"] == "tuned":
                self.assertIn("isolcpus=domain,managed_irq,1-3", b["cmdline"])
                self.assertEqual(b["cmdline"].count("isolcpus"), 1)
                self.assertEqual(b["fair_server"], ["0"] * 4)
                self.assertEqual(b["ignored"], ["rcu_nocbs=1-3"])
        for line in self.read("bench-args").splitlines():
            self.assertRegex(line, r"^surf 5 20000 200000 [12] --stream [12]000 --decoders 2 "
                                   r"--warmup 1000 --dump( --cpu 1 --fifo --mlock)?$")

        # the Pi is as it was, on its own Linux, except that tryboot.txt is
        # ready for krust
        self.assertEqual(self.read("boot/firmware/config.txt"), "[pi4]\narm_boost=1\n")
        self.assertEqual(self.read("boot/firmware/cmdline.txt"), CMDLINE + "\n")
        self.assertEqual(self.read("boot/firmware/tryboot.txt"), batch.KRUST_CONFIG)
        self.assertEqual(self.read("home/tryboot.before-batch.txt"), "his own\n")
        self.assertIn(CMDLINE, self.read("proc/cmdline"))

        # nothing is run twice, and only what is missing is run again
        out, error = self.batch()
        self.assertIsNone(error)
        self.assertIn("nothing left to run", out)
        os.remove(os.path.join(self.dir, "krust-surf-d5-p20000-1000ns-boot2.txt"))
        self.krust.commands.clear()
        out, error = self.batch()
        self.assertIsNone(error)
        self.assertEqual([c.split()[0] for c in self.krust.commands],
                         ["mstream", "hist", "hist", "hist", "reboot"])
        self.assertEqual(len(self.logs()), 12)

        # a batch with other settings, or other binaries, can't join it
        self.assertIn("different --n (200000)", self.batch("--n", "5000")[1])
        self.write("results/bin/krust.img", "another krust")
        self.assertIn("not the one this batch started with", self.batch()[1])

        out, error = self.batch(what="summary")
        self.assertIsNone(error)
        self.assertIn("| 1 µs | krust | 2 | 0.56 (0.56–0.56) | 0.56 (0.56–0.56) | – | "
                      "5.17 (5.17–5.17) |", out)
        self.assertIn("| 2 µs | tuned | 2 | 0.56 (0.56–0.56) | 0.56 (0.56–0.56) | – | "
                      "11.11 (11.11–11.11) |", out)

    def test_windows(self):
        dem = os.path.join(self.fake, "small.dem")
        self.write("small.dem", "detectors 6\n" + "".join(f"D {r}\n" for r in range(6))
                   + "E 0 1 0.1 0\n" + "M 0.1 0\n" * 9)
        args = ("--dem", dem, "--window", "5,5", "--n", "5000", "--boots", "1")
        out, error = self.batch(*args, "--systems", "krust,tuned,quiet,bare")
        self.assertIsNone(error, out)
        self.assertEqual(self.logs(), sorted(
            f"{s}-small-w5-5-{t}ns-boot1.txt"
            for s in ("krust", "tuned", "quiet", "bare") for t in (1000, 2000)))
        self.assertIn("wstream 5000 1 1000 5 5 2 1000", self.krust.commands)
        self.assertNotIn("hist decoded", self.krust.commands)  # windows have none
        self.assertIn("hist ontime", self.krust.commands)  # only windows have this
        self.assertIn(f"--dem {self.fake}/home/small.dem 5000 1 --window 5 5 --stream 1000 "
                      "--decoders 2 --warmup 1000 --dump --cpu 1 --fifo --mlock\n",
                      self.read("bench-args"))
        run, = plot.parse(os.path.join(self.dir, "krust-small-w5-5-1000ns-boot1.txt"))
        self.assertEqual((run["platform"], run["code"], run["window"], run["period_ns"],
                          run["decoders"], run["waited"]),
                         ("krust", "small.dem", (5, 5), 1000, 2, 0.05))

        # what each Linux setup did as root; `swapoff` isn't there, and it says so
        did = self.read("root")
        self.assertEqual(did.count("sysctl -w vm.stat_interval=3600"), 2)  # quiet and bare
        self.assertEqual(did.count("systemctl isolate multi-user.target"), 1)
        self.assertIn("systemctl stop bluetooth", did)
        self.assertIn("swapoff -a", out)
        boots = {b["system"]: b for b in map(json.loads,
                                             self.read("results/boots.jsonl").splitlines())}
        self.assertNotIn("mitigations=off", boots["quiet"]["cmdline"])
        self.assertIn("mitigations=off", boots["bare"]["cmdline"])
        self.assertIn("swapoff -a", boots["quiet"]["ignored"])
        self.assertEqual(boots["tuned"]["ignored"], ["rcu_nocbs=1-3"])

        out, error = self.batch(what="summary")
        self.assertIsNone(error)
        self.assertIn("small.dem, windows of 5 + 5 rounds, 2 logical qubits, 5,000 shots", out)
        self.assertIn("| 1 µs | krust | 1 | 0.56 | 0.56 | – | 5.17 | 5.00% |", out)

        # continuing uses the batch's own copy of the DEM; another DEM can't join
        os.remove(os.path.join(self.dir, "krust-small-w5-5-1000ns-boot1.txt"))
        self.write("small.dem", "changed since")
        self.assertIsNone(self.batch(*args, "--systems", "krust")[1])
        self.assertEqual(len(self.logs()), 8)
        self.assertIn("different --dem (small.dem)", self.batch(
            "--dem", self.fake + "/other.dem", "--window", "5,5", "--n", "5000")[1])

        # a krust that was built with something else is noticed
        os.remove(os.path.join(self.dir, "krust-small-w5-5-1000ns-boot1.txt"))
        self.krust.dem = "old.dem"
        self.assertIn("krust ran old.dem", self.batch(*args, "--systems", "krust")[1])

    def test_more_cores_and_qubits(self):
        """Three decoder cores leave none for what plays the hardware: on Linux it
        moves to CPU 0. Two qubits on each core go by another name in krust."""
        self.write("small.dem", "detectors 1\nD 0\nE 0 B 0.1 1\nM 0.1 0\n")
        args = ("--dem", os.path.join(self.fake, "small.dem"), "--window", "5,5", "--n", "5000",
                "--boots", "1", "--periods", "1000", "--systems", "krust,tuned", "--decoders", "3")
        out, error = self.batch(*args, "--qubits", "2")
        self.assertIsNone(error, out)
        self.assertIn("wstream 5000 1 1000 5 5 3x2 1000", self.krust.commands)
        self.assertIn("--stream 1000 --decoders 3 --qubits 2 --warmup 1000 --dump "
                      "--cpu 0 --fifo --mlock\n", self.read("bench-args"))
        for log in self.logs():
            run, = plot.parse(os.path.join(self.dir, log))
            self.assertEqual((run["decoders"], run["qubits"]), (3, 2))
            self.assertEqual(plot.qubits_of(run), "6 logical qubits on 3 cores")
        out, _ = self.batch(what="summary")
        self.assertIn("6 logical qubits on 3 cores, 5,000 shots", out)
        # that is another experiment than one qubit on each core
        self.assertIn("different --qubits (2)", self.batch(*args)[1])

    def test_qubits_that_do_not_divide(self):
        """Seven qubits on three cores."""
        args = (*self.small_dem(), "--systems", "krust,tuned", "--decoders", "3")
        out, error = self.batch(*args, "--all-qubits", "7")
        self.assertIsNone(error, out)
        self.assertIn("wstream 5000 1 1000 5 5 3:7 1000", self.krust.commands)
        self.assertIn("--decoders 3 --all-qubits 7 --warmup 1000", self.read("bench-args"))
        self.assertEqual(json.loads(self.read("results/batch.json"))["all_qubits"], 7)
        for log in self.logs():
            run, = plot.parse(os.path.join(self.dir, log))
            self.assertEqual((run["decoders"], run["logical"], run["qubits"]), (3, 7, None))
            self.assertEqual(plot.qubits_of(run), "7 logical qubits on 3 cores")
        self.assertIn("7 logical qubits on 3 cores, 5,000 shots", self.batch(what="summary")[0])
        self.assertIn("different --all-qubits", self.batch(*args, "--all-qubits", "8")[1])
        # more shots to draw, more time
        def seconds(**given):
            a = dict(noise=None, replay=None, dem=args[1], n=1000, decoders=3, qubits=1,
                     all_qubits=None, clock=batch.CLOCK_MHZ)
            return batch.seconds_for(argparse.Namespace(**{**a, **given}), 1000)
        self.assertEqual(seconds(all_qubits=3), seconds())
        self.assertEqual(seconds(all_qubits=6), seconds(qubits=2))
        self.assertGreater(seconds(all_qubits=7), seconds(qubits=2))

    def test_replay(self):
        self.write("small.dem", "".join(f"D {r}\n" for r in range(10)) + "M 0.1 0\n" * 9)
        args = ("--dem", os.path.join(self.fake, "small.dem"), "--window", "5,5", "--boots", "1",
                "--systems", "krust,tuned", "--periods", "2000,1000", "--decoders", "3",
                "--all-qubits", "7", "--replay", "2")
        out, error = self.batch(*args)
        self.assertIsNone(error, out)
        # 10 rounds of 1 or 2 us: two minutes are 12 or 6 million shots
        self.assertEqual(sorted(c for c in self.krust.commands if c.startswith("wstream")),
                         ["wstream 12000000 1 1000 5 5 3:7 100 replay",
                          "wstream 6000000 1 2000 5 5 3:7 100 replay"])
        for args_given in self.read("bench-args").splitlines():
            self.assertIn("--warmup 100 --dump --replay", args_given)
            self.assertRegex(args_given, "(12000000 1 .* --stream 1000|6000000 1 .* --stream 2000)")
        self.assertIn("no stalls in 2.0 minutes", out)
        self.assertIn("2 stalls in 2.0 minutes, the longest 2.35 ms", out)
        about = json.loads(self.read("results/batch.json"))
        self.assertEqual((about["replay"], about["n"]), (2, None))
        out, error = self.batch(what="summary")
        self.assertIsNone(error, out)
        self.assertIn("2 minutes per run, the same shots over and over", out)
        self.assertIn("| 1 µs | krust | 0.03 | 0 | 0 | – | 0 |", out)
        self.assertIn("| 2 µs | tuned | 0.03 | 2 | 60 | 2.35 ms | 813 |", out)
        # it can't become another kind of batch
        self.assertIn("different --replay", self.batch(*args[:-1], "3")[1])
        self.assertIn("different --n", self.batch(*args[:-2], "--n", "5000")[1])
        for wrong in (["--replay", "2", "--n", "5"], ["--replay", "0"], ["--replay", "1441"],
                      ["--replay", "1440", "--periods", "200"]):
            with contextlib.redirect_stderr(io.StringIO()) as said:
                self.assertEqual(self.batch(*args[:-2], *wrong)[1], "2", wrong)
            self.assertIn("error: --replay", said.getvalue())
        with contextlib.redirect_stderr(io.StringIO()) as said:
            self.assertEqual(self.batch(*args[:8], "--move", "--replay", "2")[1], "2")
        self.assertIn("error: --replay", said.getvalue())

    def test_how_long_a_replay_takes(self):
        self.write("many.dem", "".join(f"D {i // 24} 0 0 0\n" for i in range(24 * 49))
                   + "M 0.1 0 1\n" * 30_000)
        a = argparse.Namespace(noise=None, dem=os.path.join(self.fake, "many.dem"), replay=60,
                               n=None, decoders=3, qubits=1, all_qubits=6, clock=1500)
        # An hour of rounds that count, a warm-up of 100 in 1724 shots, and drawing 1724
        # shots of 6 qubits once, 1.8 ms each.
        self.assertAlmostEqual(batch.seconds_for(a, 2000), 3 + 3600 * 1.02 * 1724 / 1624, delta=1)
        self.assertEqual(batch.shots(a, 2000), round(3600e9 / (49 * 2000)))

    def test_the_bench_of_a_stopped_batch_still_runs(self):
        """Linux doesn't let anybody write to a program while it runs."""
        self.write("home/bench", "")
        os.chmod(os.path.join(self.fake, "home/bench"), 0o755)
        scp = self.read("stubs/scp").replace("cp \"$from\"", """
case $to in *:bench) echo 'dest open "bench": Failure' >&2; exit 1;; esac
cp "$from\"""")
        self.write("stubs/scp", scp)
        out, error = self.batch("--systems", "tuned", "--boots", "1", "--periods", "1000")
        self.assertIsNone(error, out)
        self.assertEqual(self.read("home/bench"), self.read("repo/" + batch.BENCH))

    def test_stagger(self):
        args = (*self.small_dem(), "--systems", "krust")
        out, error = self.batch(*args, "--stagger", "--qubits", "2")
        self.assertIsNone(error, out)
        self.assertIs(json.loads(self.read("results/batch.json"))["stagger"], True)
        self.assertIn("different --stagger", self.batch(*args, "--qubits", "2")[1])
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.batch(*args, "--stagger", "--move")[1], "2")

    def test_layout(self):
        args = (*self.small_dem(), "--systems", "krust")
        out, error = self.batch(*args, "--layout", "shift")
        self.assertIsNone(error, out)
        self.assertEqual(json.loads(self.read("results/batch.json"))["layout"], "shift")
        self.assertIn("different --layout", self.batch(*args, "--layout", "scatter")[1])
        self.assertIn("different --layout", self.batch(*args)[1])
        self.assertIn("different --layout-seed",
                      self.batch(*args, "--layout", "shift", "--layout-seed", "7")[1])
        for wrong in (["--layout", "shift", "--colors"], ["--layout-seed", "7"],
                      ["--layout", "shift", "--layout-seed", "0"]):
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(self.batch(*args, *wrong)[1], "2", wrong)

    def test_qubits_that_do_not_fit(self):
        for wrong in (["--all-qubits", "2"], ["--all-qubits", "13"],
                      ["--all-qubits", "6", "--qubits", "2"]):
            with contextlib.redirect_stderr(io.StringIO()) as complaint:
                self.assertEqual(self.batch(*self.small_dem(), "--decoders", "3", *wrong)[1], "2")
            self.assertIn("--all-qubits takes 1 to 4 for each decoder core", complaint.getvalue())

    def test_different_failure_counts(self):
        self.assertIsNone(self.batch("--systems", "krust", "--boots", "1")[1])
        self.write("bench-wrong", "")
        _, error = self.batch("--systems", "stock", "--boots", "1")
        self.assertIn("one of them decoded wrongly", error)
        self.assertFalse([f for f in self.logs() if f.startswith("stock")])

    def test_settings_that_did_not_take(self):
        self.write("bench-fails", "")
        _, error = self.batch("--systems", "tuned", "--boots", "1")
        self.assertIn("SCHED_FIFO 50: FAILED", error)
        os.remove(os.path.join(self.fake, "bench-fails"))
        self.write("ignore-tryboot", "")
        for system in ("tuned", "stock"):
            _, error = self.batch("--systems", system, "--boots", "1")
            self.assertIn("wrong command line", error)
        self.assertEqual(self.logs(), [])

    def test_other_kernels(self):
        args = ("--boots", "1", "--periods", "1000", "--systems")
        _, error = self.batch(*args, "rt,nohz")
        self.assertIn("rt needs /boot/firmware/kernel8_rt.img", error)
        self.assertIn("sudo apt install linux-image-rpi-v8-rt", error)
        self.assertIn("nohz needs", error)
        for name in ("rt", "nohz", "nohz_rt"):
            self.write(f"boot/firmware/kernel8_{name}.img", "")
        # This Pi boots its usual kernel all the same, and that is noticed.
        for system in ("rt", "nohz-off", "nohz", "nohz-rt"):
            self.assertIn("not this setup", self.batch(*args, system)[1])
            self.assertIn("kernel=kernel8_", self.read("boot/firmware/tryboot.txt"))
        self.assertEqual(self.logs(), [])

        def uname(release, version):
            self.write("stubs/uname", "#!/bin/sh\ncase $1 in -r) echo '" + release + "';; "
                       "*) echo '" + version + "';; esac\n")
            os.chmod(os.path.join(self.fake, "stubs/uname"), 0o755)

        def runs(system):
            return self.batch(*args, system)[1] is None
        no_tick = "sys/devices/system/cpu/nohz_full"
        uname("6.18.65-v8-nohz", "#1 SMP PREEMPT")
        self.write(no_tick, "(null)\n")
        self.assertTrue(runs("nohz-off"))
        self.assertFalse(runs("nohz") or runs("nohz-rt") or runs("rt"))
        self.write(no_tick, "1-3\n")
        self.assertTrue(runs("nohz") and runs("nohz-contig"))
        contiguous = [log for log in self.logs() if "nohz-contig" in log]
        self.assertEqual(len(contiguous), 1)
        with open(os.path.join(self.dir, contiguous[0])) as f:
            self.assertRegex(f.read(), "# command: .* --mlock --contiguous")
        self.assertFalse(runs("nohz-rt"))
        uname("6.18.65-v8-nohz-rt", "#1 SMP PREEMPT_RT")
        self.assertTrue(runs("nohz-rt"))
        self.assertEqual(len(self.logs()), 4)

    def test_krust_config(self):
        args = ("--boots", "1", "--periods", "1000", "--systems", "krust")
        extra = ("--krust-config", "core_freq_min=200")
        self.assertIsNone(self.batch(*args, *extra)[1])
        log, = self.logs()
        self.assertIn("# config.txt: core_freq_min=200", self.read("results/" + log))
        self.assertIn("different --krust-config", self.batch(*args)[1])
        self.assertIsNone(self.batch(*args, *extra)[1])

    def test_count(self):
        dem = os.path.join(self.fake, "small.dem")
        self.write("small.dem", "detectors 6\n" + "".join(f"D {r}\n" for r in range(6))
                   + "E 0 1 0.1 0\n" + "M 0.1 0\n" * 9)
        args = ("--dem", dem, "--window", "5,5", "--n", "5000", "--boots", "2",
                "--periods", "1000", "--systems", "krust,tuned")
        out, error = self.batch(*args, "--count")
        self.assertIsNone(error, out)
        self.assertIn("wstream 5000 2 1000 5 5 2 1000 count", self.krust.commands)
        self.assertRegex(self.read("bench-args"), r"--dump --count --cpu 1 --fifo --mlock\n")
        self.assertIn("different --count", self.batch(*args)[1])
        out, error = self.batch(what="summary")
        self.assertIsNone(error)
        self.assertIn("| Event | krust | tuned |\n| --- | --- | --- |\n"
                      "| cycles | 281.00 | 602.00 |\n| L2 cache misses | 3.07 | 3.07 |\n", out)

    def small_dem(self):
        self.write("small.dem", "detectors 6\n" + "".join(f"D {r}\n" for r in range(6))
                   + "E 0 1 0.1 0\n" + "M 0.1 0\n" * 9)
        return ("--dem", os.path.join(self.fake, "small.dem"), "--window", "5,5", "--n", "5000",
                "--boots", "1", "--periods", "1000")

    def test_busy(self):
        args = (*self.small_dem(), "--systems", "krust,tuned")
        out, error = self.batch(*args, "--busy")
        self.assertIsNone(error, out)
        self.assertIn("wstream 5000 1 1000 5 5 2 1000 busy", self.krust.commands)
        self.assertRegex(self.read("bench-args"), r"--dump --busy --cpu 1 --fifo --mlock\n")
        self.assertIn("different --busy", self.batch(*args)[1])
        for wrong in ("--move", "--decoders=3"):
            self.assertEqual(self.batch(*args, "--busy", wrong)[1], "2")
        # a run that nothing disturbed isn't one of these
        shutil.rmtree(self.dir)
        self.krust.idle = True
        self.assertIn("nothing kept a core busy", self.batch(*args, "--busy")[1])

    def test_work(self):
        args = (*self.small_dem(), "--systems", "nohz-work")
        self.write("boot/firmware/kernel8_nohz.img", "")
        self.write("sys/devices/system/cpu/nohz_full", "1-3\n")
        out, error = self.batch(*args)
        self.assertIsNone(error, out)
        self.assertIn("systemd-run -q --unit=batch-work -p CPUAffinity=0 sh -c " + batch.WORK,
                      self.read("root"))
        log, = self.logs()
        with open(os.path.join(self.dir, log)) as f:
            self.assertIn("# on core 0 meanwhile: while :; do tar", f.read())
        shutil.rmtree(self.dir)
        self.write("stubs/systemctl", FAILS)
        self.assertIn("the other work stopped", self.batch(*args)[1])

    def test_bare(self):
        args = (*self.small_dem(), "--systems", "nohz-bare")
        self.write("boot/firmware/kernel8_nohz.img", "")
        self.write("sys/devices/system/cpu/nohz_full", "1-3\n")
        self.write("stubs/systemctl", """#!/bin/sh
echo "systemctl $*" >>FAKE/root
case "$*" in
  "-q is-active graphical.target") exit 3;;
  "is-active graphical.target") echo inactive; exit 3;;
  list-units*) echo "ssh.service loaded active running OpenBSD Secure Shell server";;
  list-timers*) echo "- - Thu 2026-12-24 00:00:03 logrotate.timer logrotate.service";;
esac
""".replace("FAKE", self.fake))
        out, error = self.batch(*args)
        self.assertIsNone(error, out)
        did = self.read("root")
        self.assertIn("systemctl isolate multi-user.target", did)
        self.assertIn("systemctl stop *.timer", did)
        self.assertIn("vm.stat_interval=3600", did)
        self.assertNotIn("timer_migration", did)
        self.assertNotIn("is-active graphical.target", out)  # the desktop is gone
        for word in batch.NO_TICK.split() + ["mitigations=off", "nokaslr"]:
            self.assertIn(word, self.read("boot/firmware/cmdline-batch.txt").split())
        boot = json.loads(self.read("results/boots.jsonl"))
        for when in ("others", "others_after"):
            self.assertEqual(boot[when]["desktop"], ["inactive"])
            self.assertEqual(boot[when]["services"], ["ssh.service"])
            self.assertIn("logrotate.timer", boot[when]["timers"][0])
        # and if it stays, the batch says so
        shutil.rmtree(self.dir)
        self.write("stubs/systemctl", "#!/bin/sh\n")
        out, error = self.batch(*args)
        self.assertIn("had no effect here", out)
        self.assertIn("is-active graphical.target", out)

    def test_clock(self):
        args = (*self.small_dem(), "--systems", "krust,tuned", "--clock", "1000")
        policy = "sys/devices/system/cpu/cpufreq/policy0/"
        self.assertIn("the cores run at 1500 MHz, not 1000", self.batch(*args)[1])
        shutil.rmtree(self.dir)
        self.write(policy + "scaling_cur_freq", "1000000")
        asked, write = [], batch.Pi.write
        batch.Pi.write = lambda pi, path, text: (asked.append(text), write(pi, path, text))
        self.addCleanup(setattr, batch.Pi, "write", write)
        out, error = self.batch(*args)
        self.assertIsNone(error, out)
        self.assertEqual(self.read(policy + "scaling_max_freq"), "1000000\n")
        krust, = {text for text in asked[:-1] if "kernel=krust.img" in text}
        self.assertIn("\narm_freq=1000\narm_freq_min=1000\ncore_freq_min=500\n", krust)
        self.assertEqual(asked[-1], batch.KRUST_CONFIG)  # what stays on the Pi is the usual
        self.assertIn("\narm_freq=1500\narm_freq_min=1500\n", batch.KRUST_CONFIG)
        for log in self.logs():
            with open(os.path.join(self.dir, log)) as f:
                self.assertIn("# clock: 1000 MHz\n", f.read())
        self.assertIn("different --clock", self.batch(*args[:-2])[1])

    def test_large(self):
        args = (*self.small_dem(), "--systems", "krust")
        self.assertIsNone(self.batch(*args, "--large")[1])
        self.assertTrue(json.loads(self.read("results/batch.json"))["large"])
        self.assertIn("different --large", self.batch(*args)[1])

    def test_what_the_builds_are_told(self):
        told = []

        def run(command, cwd, env):
            told.append({k: v for k, v in env.items() if k.startswith("KRUST_") and k != "KRUST_PI"})
            return mock.Mock(returncode=0)

        with mock.patch.object(batch.subprocess, "run", run), \
                mock.patch.dict(os.environ, KRUST_LARGE="1", KRUST_SCHED="urgent"):
            batch.build(None, sched=None, noisy=None, colors=False, large=False)
            batch.build(None, sched="shared", stagger=True, noisy=3, colors=True, large=True)
            batch.build(None, layout="scatter", layout_seed=7)
        # both programs and the image, the same; and nothing that the shell had set
        self.assertEqual(told[:3], [{"KRUST_DEM": ""}] * 3)
        self.assertEqual(told[6:], [{"KRUST_DEM": "", "KRUST_LAYOUT": "scatter",
                                     "KRUST_LAYOUT_SEED": "7"}] * 3)
        self.assertEqual(told[3:6], [{"KRUST_DEM": "", "KRUST_SCHED": "shared",
                                     "KRUST_STAGGER": "1", "KRUST_NOISY": "3",
                                     "KRUST_COLORS": "1", "KRUST_LARGE": "1"}] * 3)

    def test_sched(self):
        args = (*self.small_dem(), "--systems", "krust,tuned", "--qubits", "2")
        self.write("sched", "")
        out, error = self.batch(*args, "--sched", "shared", "--noisy", "3")
        self.assertIsNone(error, out)
        settings = json.loads(self.read("results/batch.json"))
        self.assertEqual((settings["sched"], settings["noisy"]), ("shared", 3))
        self.assertNotIn("colors", settings)
        self.assertIn("hist reaction", self.krust.commands)
        import plot
        for log in self.logs():
            self.assertIn("reaction", plot.parse(os.path.join(self.dir, log))[0]["hists"])
        self.assertIn("different --sched", self.batch(*args, "--noisy", "3")[1])
        self.assertIn("different --noisy", self.batch(*args, "--sched", "shared")[1])
        self.assertIn("different --colors",
                      self.batch(*args, "--sched", "shared", "--noisy", "3", "--colors")[1])

    def test_moves(self):
        dem = os.path.join(self.fake, "small.dem")
        self.write("small.dem", "detectors 6\n" + "".join(f"D {r}\n" for r in range(6))
                   + "E 0 1 0.1 0\n" + "M 0.1 0\n" * 9)
        args = ("--dem", dem, "--window", "5,5", "--n", "5000", "--boots", "2",
                "--periods", "10000", "--systems", "krust,tuned")
        out, error = self.batch(*args, "--move")
        self.assertIsNone(error, out)
        self.assertIn("wstream 5000 2 10000 5 5 2 1000 move", self.krust.commands)
        self.assertIn("hist stayed", self.krust.commands)
        self.assertRegex(self.read("bench-args"), r"--dump --move --cpu 1 --fifo --mlock\n")
        self.assertIn("10 µs: a move costs 120.0 ns on average, +- 3.0 (95%), 41 failures", out)
        self.assertIn("python3 bench/moves.py", out)
        self.assertIn("different --move", self.batch(*args)[1])

        import moves
        text = moves.table(moves.load(self.dir))
        # the error of two boots' mean: 3 / sqrt(2)
        self.assertIn("| small | 10 µs | krust | 2 | 120 ± 2 ns | 111 ns | +110 | +10 | +0 | 1650 ns |", text)
        self.assertIn("| tuned Linux | 2 | 155 ± 2 ns | 111 ns | +145 | +10 | +0 | 1650 ns |", text)
        with self.assertRaises(SystemExit):
            moves.load(self.fake)

    def test_noise(self):
        self.write("watching", "3")
        args = ("--noise", "1200", "--systems", "krust,stock,nohz-off")
        for path in ("boot/firmware/kernel8_nohz.img", "sys/devices/system/cpu/nohz_full"):
            self.write(path, "\n")
        self.write("stubs/uname", "#!/bin/sh\necho 6.18-nohz\n")
        os.chmod(os.path.join(self.fake, "stubs/uname"), 0o755)
        out, error = self.batch(*args)
        self.assertIsNone(error, out)
        self.assertEqual(self.logs(), sorted(f"{s}-noise-1200s-boot{b}.txt" for b in (1, 2)
                                             for s in ("krust", "stock", "nohz-off")))
        self.assertIn("6 runs in 6 boots: about 130 minutes", out)
        self.assertIn("0 gaps, longest none", out)
        self.assertIn("4 gaps, longest 3.50 ms on core 1", out)
        self.assertEqual(self.krust.commands, ["noise 1200", "reboot"] * 2)
        self.assertEqual(sorted(set(self.read("bench-args").splitlines())),
                         ["--noise 1200 --decoders 3",
                          "--noise 1200 --decoders 3 --cpu 1 --fifo --mlock"])
        self.assertIn("nothing left to run", self.batch(*args)[0])
        self.assertIn("different --noise (1200)", self.batch("--noise", "60")[1])
        self.assertIn("different --n", self.batch("--systems", "krust")[1])

        # 2 boots, 3 cores, 20 minutes: 2 core-hours. `summary` gives the same table.
        out, error = self.batch(what="summary")
        self.assertIsNone(error)
        self.assertIn("| krust | 2 | 2.00 | < 1.5 | < 1.5 | < 1.5 | < 1.5 | none | 0 ppm |", out)
        self.assertIn("| our build, tick on | 2 | 2.00 | 4 | 3 | 1 | 1 | 3.50 ms | 0.978 ppm |", out)
        # the same moment on two cores is one event
        self.assertIn("3.50 ms  boot 2, after 9.000 s, core 1, another task ran\n", out)
        self.assertIn("10.00 µs  boot 2, after 5.000 s, cores 1, 2, no other task ran", out)
        self.assertRegex(out, r"krust, longest gaps: none")

    def test_one_batch_after_another(self):
        """The last reboot takes a while. `run` waits for it, or the next batch
        would find no Pi."""
        restart, down = batch.Pi.restart, os.path.join(self.fake, "down")
        self.addCleanup(setattr, batch.Pi, "restart", restart)

        def slow(pi, tryboot):
            if tryboot:
                return restart(pi, tryboot)
            restart(pi, tryboot)
            self.write("down", "")
            threading.Timer(0.5, os.remove, [down]).start()
        batch.Pi.restart = slow
        for periods in ("1000", "2000"):
            out, error = self.batch("--systems", "stock", "--boots", "1", "--periods", periods)
            self.assertIsNone(error, out)
            self.assertNotIn("WARNING: user@pi.test", out)
        self.assertEqual(len(self.logs()), 2)

    def test_which_pi(self):
        """From --host, else from KRUST_PI. Neither has a default."""
        out, error = self.batch("--systems", "stock", "--boots", "1")
        self.assertIsNone(error, out)
        self.assertIn("ready: user@pi.test answers", out)
        with mock.patch.dict(os.environ):
            del os.environ["KRUST_PI"]
            out, error = self.batch("--systems", "stock", "--boots", "1", "--host", "me@other.test")
            self.assertIsNone(error, out)
            self.assertIn("ready: me@other.test answers", out)
            complaint = io.StringIO()
            with contextlib.redirect_stderr(complaint):
                self.assertEqual(self.batch("--systems", "stock")[1], "2")
            self.assertIn("which Pi?", complaint.getvalue())

    def test_noise_on_too_few_cores(self):
        self.write("watching", "2")
        out, error = self.batch("--noise", "60", "--systems", "stock", "--boots", "1")
        self.assertIn("only cores [1, 2] watched", error)
        self.assertEqual(self.logs(), [])

    def test_noise_logs(self):
        import noise
        path = os.path.join(self.fake, "log.txt")
        head = "# system: krust\n# boot: 1\n"
        good = head + noise_log(60, range(4), [(0, 5, 540, 0)])
        self.write("log.txt", good)
        run = noise.parse(path)
        self.assertEqual((run["seconds"], run["cores"][0]["count"]), (60, 1))
        self.assertEqual(run["cores"][0]["gaps"], [(5e-9, 10.0, False)])
        self.assertEqual(noise.at_least(noise.decoder_cores([run]), 1), 0)  # core 0 isn't one
        for damaged in (good.replace("540,540,1\n", ""), good.replace("end gaps\n", ""),
                        good.replace("histogram core3", "histogram core"),
                        good.replace("\n0,5,", "\n7,5,"), good.replace("# boot: 1\n", ""),
                        good[:len(good) // 2], head,
                        # it never got there, which looks like a perfect core
                        good.replace("every 37 ns", "every 60000000000 ns", 1)):
            self.write("log.txt", damaged)
            with self.assertRaises(SystemExit):
                noise.parse(path)

    def test_core_clock(self):
        """Both systems ask for the same one, and Linux is checked for it."""
        self.assertIn("\ncore_freq_min=500\n", batch.KRUST_CONFIG)
        args = ("--boots", "1", "--periods", "1000", "--systems", "tuned")
        asked = []
        restart = batch.Pi.restart

        def spy(pi, tryboot):
            if tryboot:
                asked.append(self.read("boot/firmware/tryboot.txt"))
            restart(pi, tryboot)
        batch.Pi.restart = spy
        self.addCleanup(setattr, batch.Pi, "restart", restart)
        for hz, warned in ((500_000_000, False), (423_852_544, True)):
            self.write("stubs/vcgencmd", VCGENCMD.replace(
                "*) echo", f"measure_clock) echo 'frequency(1)={hz}';; *) echo", 1))
            os.chmod(os.path.join(self.fake, "stubs/vcgencmd"), 0o755)
            shutil.rmtree(self.dir, ignore_errors=True)
            out, error = self.batch(*args)
            self.assertIsNone(error, out)
            self.assertEqual("the core clock is at 424 MHz, not 500" in out, warned)
        for text in asked:  # after the Pi's own settings, and for every model
            self.assertIn("[pi4]\narm_boost=1\n\n[all]\ncore_freq_min=500\n", text)
        self.assertEqual(len(asked), 2)

        # a batch from before this was set can't be added to
        with open(os.path.join(self.dir, "batch.json")) as f:
            old = json.load(f)
        self.assertEqual(old.pop("core_mhz"), 500)
        self.write("results/batch.json", json.dumps(old))
        self.assertIn("ran without core_freq_min=500", self.batch(*args)[1])

    def test_figures(self):
        try:
            import matplotlib  # noqa: F401
        except ImportError:
            self.skipTest("no matplotlib")
        import compare
        self.assertEqual(set(compare.STYLE), set(batch.SYSTEMS))
        self.assertEqual(list(plot.SYSTEMS), batch.SYSTEMS)
        _, error = self.batch("--boots", "2", "--periods", "2000,1000", "--systems",
                              "krust,stock")
        self.assertIsNone(error)
        with contextlib.redirect_stdout(io.StringIO()):
            sys.argv = ["compare.py", self.dir]
            compare.main()
        self.assertEqual(sorted(os.path.basename(f) for f in glob.glob(self.dir + "/*.png")),
                         ["latency-1000ns.png", "latency-2000ns.png", "overview.png"])
        with self.assertRaisesRegex(SystemExit, "no finished runs of those systems"):
            compare.load(self.dir, "latency", ["tuned"])

        import noise
        shutil.rmtree(self.dir)
        self.write("watching", "3")
        _, error = self.batch("--noise", "60", "--boots", "1", "--systems", "krust,stock")
        self.assertIsNone(error)
        with contextlib.redirect_stdout(io.StringIO()):
            sys.argv = ["noise.py", self.dir]
            noise.main()
        self.assertEqual([os.path.basename(f) for f in glob.glob(self.dir + "/*.png")],
                         ["noise.png"])

    def test_krust_hangs(self):
        self.krust.hang = True
        read_until = batch.Console.read_until
        batch.Console.read_until = lambda self, end, timeout, what: read_until(
            self, end, min(timeout, 1), what)
        self.addCleanup(setattr, batch.Console, "read_until", read_until)
        _, error = self.batch("--systems", "krust", "--boots", "1")
        self.assertIn("Unplug the Pi", error)
        self.assertEqual(self.logs(), [])


class Percentiles(unittest.TestCase):
    def test_same_as_the_printed_ones(self):
        """On every saved log, the percentiles from the histogram are the
        ones that decoder::hist printed (to 1.6% above 1024 ticks)."""
        checked = 0
        for path in glob.glob(os.path.join(RESULTS, "*.txt")):
            for run in plot.parse(path):
                for metric in run["hists"]:
                    for name, q in (("p50", 0.5), ("p99", 0.99), ("p99.9", 0.999),
                                    ("p99.99", 0.9999)):
                        ours = batch.percentile(run, metric, q)
                        printed = run["summaries"][metric][name] / run["freq"] * 1e6
                        if ours is not None:
                            self.assertAlmostEqual(ours, printed, places=6, msg=path)
                            checked += 1
        self.assertGreater(checked, 50)

    def test_too_few_samples(self):
        run = dict(hists=dict(latency=[(1, 1, 99_999), (5, 5, 1)]), freq=1_000_000,
                   summaries=dict(latency=dict(max=5)))
        self.assertEqual(batch.percentile(run, "latency", 0.9999), 1.0)  # 10 slower
        self.assertIsNone(batch.percentile(run, "latency", 0.99999))  # 1 slower


if __name__ == "__main__":
    unittest.main()
