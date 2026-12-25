#!/usr/bin/env python3
"""Run streaming experiments on the Raspberry Pi 4, unattended.

    export KRUST_PI=user@raspberrypi.local               # your Pi; or --host each time
    python3 bench/batch.py check                         # is everything set up?
    python3 bench/batch.py run results/pi4/first         # 1M shots, a boot of each system
    python3 bench/batch.py run results/pi4/first --boots 5     # four more of each
    python3 bench/batch.py run results/pi4/long --n 100000000 --periods 1000
    python3 bench/batch.py summary results/pi4/first     # a table, any time
    python3 bench/compare.py results/pi4/first           # figures, any time

    # sliding windows: rounds of a detector error model, 5 to commit + 5 of buffer
    python3 bench/batch.py run results/pi4/windows --dem d5r50.dem --window 5,5

    # what does it cost to move a logical qubit to another core?
    python3 bench/batch.py run results/pi4/move --dem d5r50.dem --window 5,5 --move

    # the same few thousand shots for an hour: does anything hold up a decoder?
    python3 bench/batch.py run results/pi4/soak --dem d5r50.dem --window 5,5 --replay 60

    # no decoding: does anything ever stop a core? 20 minutes a boot
    python3 bench/batch.py run results/pi4/noise --noise 1200 --boots 3

With --dem, every decoder core looks after a logical qubit of its own (krust's
`wstream`), and --periods is the time between rounds, not shots.

`run` builds krust and the bench, copies both to the Pi, then, `--boots` times
over, boots each system once (in a random order, so that drift such as heating
doesn't always hit the same one) and runs every period in it. Each run's whole
log, histograms included, is a file in the results directory. What the machine
was doing around each boot goes in boots.jsonl there, and the binaries in bin/.

If it stops halfway, run the same command again: finished runs are kept, and
the rest use the same binaries, whatever has been built since. The same goes for
adding to a batch: more boots, periods, systems, distances or error rates.

Every boot has its own seed, the same for each system, so within a boot all of
them decode the same shots and must report the same logical failures.

The Pi's own config.txt and cmdline.txt are never touched. Each system is
started through tryboot.txt, which the firmware uses for one boot only, so a
power cycle always brings the usual Linux back. tryboot.txt is left set up for
krust; the one that was there before is kept as ~/tryboot.before-batch.txt.

Needs, once (`check` says which are missing):
  - an SSH key on the Pi, and sudo without a password there
  - the serial adapter plugged in, and no `screen` holding it
"""
import argparse
import glob
import hashlib
import json
import math
import os
import random
import re
import select
import shutil
import statistics
import subprocess
import sys
import termios
import time
from datetime import datetime

import noise  # bench/noise.py: reads the logs of --noise
import plot  # bench/plot.py: reads the other logs

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BENCH = "target/aarch64-unknown-linux-musl/release/bench"
KRUST = "bin/kernel8.img"
BOOT = "/boot/firmware"
DRAW = 10e-9  # rough time for the Pi to draw one error mechanism of a DEM, in s
# Every system runs at these clocks, or they can't be compared. The second is the
# rest of the chip's, which the path to memory depends on. It drops when nobody
# asks the firmware for more, and krust doesn't ask: left alone, it cost krust 4
# to 6% of its decode time (measured on Dec 22, 2026). 500 MHz is the Pi 4's
# normal maximum, not overclocking.
CLOCK_MHZ = 1500  # --clock changes it
CORE_MHZ = 500
WARMUP = 1000
REPLAY_WARMUP = 100  # of the few thousand shots that a replay goes through again and again

KRUST_CONFIG = f"""enable_uart=1
dtoverlay=disable-bt
uart_2ndstage=1
arm_freq={CLOCK_MHZ}
arm_freq_min={CLOCK_MHZ}
core_freq_min={CORE_MHZ}
kernel=krust.img
arm_64bit=1
kernel_address=0x80000
"""

# Core 0 is left to Linux; the producer runs on core 1, decoders on 2 and 3. With
# three decoders, they take cores 1 to 3, and the producer has to share core 0
# with Linux (see `linux_options`).
# Raspberry Pi's own kernel (6.18.65) ignores the last two and rcu_nocbs: it is
# built without the lockup detector and without RCU offloading. The script
# reports what a kernel ignores, and records it in boots.jsonl.
ISOLATE = ("isolcpus=domain,managed_irq,1-3 rcu_nocbs=1-3 irqaffinity=0 "
           "nowatchdog nosoftlockup")
# The same, and no tick on cores 1 to 3 (needs CONFIG_NO_HZ_FULL).
NO_TICK = ISOLATE.replace("isolcpus=", "isolcpus=nohz,") + " nohz_full=1-3"
TUNED = "--cpu 1 --fifo --mlock"
# Settings that each remove a rare visit from the kernel to a decoder core.
QUIET = [
    "sysctl -w vm.stat_interval=3600",  # memory statistics hourly, not every second
    "sysctl -w kernel.timer_migration=0",  # timers stay where they were set
    "sysctl -w vm.compact_unevictable_allowed=0",  # leave locked memory where it is
    "swapoff -a",
]
# timer_migration=0 leaves a timer on the core that set it. Without a tick, the kernel
# moves timers away from the decoder cores by itself, and this would stop it.
NO_TICK_QUIET = [command for command in QUIET if "timer_migration" not in command]
# Things that run now and then, and share the L2 cache and memory with us. Each
# may not be installed, so failing to stop one is fine.
SERVICES = ("apt-daily.timer apt-daily-upgrade.timer man-db.timer fstrim.timer "
            "e2scrub_all.timer logrotate.timer dpkg-db-backup.timer cron bluetooth "
            "avahi-daemon ModemManager udisks2 packagekit cups systemd-timesyncd")
BARE = [
    "systemctl isolate multi-user.target",  # no desktop
    f"for s in {SERVICES}; do systemctl stop $s 2>/dev/null; done; true",
    'systemctl stop "*.timer"; true',  # and whatever else would start by the clock
    "! systemctl -q is-active graphical.target",  # did the desktop go?
]


# Ordinary work, for as long as the Pi is up: read files, compress, checksum, start
# programs. On core 0, where Linux keeps everything that isn't told otherwise.
WORK = "while :; do tar c /usr/bin /usr/lib 2>/dev/null | gzip -1 | sha256sum; done"


def linux(cmdline="", bench="", fair_server=True, root=(), kernel=None, proof="true", get="",
          work=None):
    """A way to set up Linux.

    cmdline      added to the kernel's command line
    bench        the bench's own options
    fair_server  False turns off the scheduler's reserve of 5% of every core for
                 ordinary tasks
    root         commands to run as root after booting
    kernel       another kernel image in /boot/firmware, instead of the usual one
    proof        a command that succeeds only if this setup really came up
    get          how to get the kernel, if it isn't there
    work         a command that keeps core 0 busy during the runs
    """
    return dict(cmdline=cmdline, bench=bench, fair_server=fair_server, root=root, kernel=kernel,
                proof=proof, get=get, work=work)


OURS = "see bench/linux/README.md: a kernel of our own"
# From stock to bare, each setup is the one before plus something, so that the
# difference between two neighbours is what that something does. The others are
# `tuned` on another kernel. nohz-off is there to tell the two apart: the same
# kernel as nohz, with its tick left on.
LINUX = {
    "stock": linux(),
    "isolated": linux(ISOLATE, TUNED),
    "tuned": linux(ISOLATE, TUNED, fair_server=False),
    "quiet": linux(ISOLATE + " rcupdate.rcu_normal_after_boot=1", TUNED, fair_server=False,
                   root=QUIET),
    "bare": linux(ISOLATE + " rcupdate.rcu_normal_after_boot=1 mitigations=off nokaslr", TUNED,
                  fair_server=False, root=QUIET + BARE),
    "rt": linux(ISOLATE, TUNED, fair_server=False, kernel="kernel8_rt.img",
                proof="uname -v | grep -q PREEMPT_RT",
                get="on the Pi: sudo apt install linux-image-rpi-v8-rt"),
    "nohz-off": linux(ISOLATE, TUNED, fair_server=False, kernel="kernel8_nohz.img",
                      proof="uname -r | grep -q nohz && ! grep -q 1 "
                            "/sys/devices/system/cpu/nohz_full", get=OURS),
    "nohz": linux(NO_TICK, TUNED, fair_server=False, kernel="kernel8_nohz.img",
                  proof="grep -q 1-3 /sys/devices/system/cpu/nohz_full", get=OURS),
    # nohz with as little else running as we know how: Linux at its best
    "nohz-bare": linux(NO_TICK + " rcupdate.rcu_normal_after_boot=1 mitigations=off nokaslr",
                       TUNED, fair_server=False, root=NO_TICK_QUIET + BARE,
                       kernel="kernel8_nohz.img",
                       proof="grep -q 1-3 /sys/devices/system/cpu/nohz_full", get=OURS),
    # nohz with the decoder's memory in one piece, as krust has it
    "nohz-contig": linux(NO_TICK, TUNED + " --contiguous", fair_server=False,
                         kernel="kernel8_nohz.img",
                         proof="grep -q 1-3 /sys/devices/system/cpu/nohz_full", get=OURS),
    # nohz with something else to do
    "nohz-work": linux(NO_TICK, TUNED, fair_server=False, kernel="kernel8_nohz.img",
                       proof="grep -q 1-3 /sys/devices/system/cpu/nohz_full", get=OURS,
                       work=WORK),
    "nohz-rt": linux(NO_TICK, TUNED, fair_server=False, kernel="kernel8_nohz_rt.img",
                     proof="grep -q 1-3 /sys/devices/system/cpu/nohz_full && "
                           "uname -v | grep -q PREEMPT_RT", get=OURS),
}
SYSTEMS = ["krust", *LINUX]
# Removed from the Pi's cmdline.txt first, so that stock means stock
ISOLATION_ARGS = ("isolcpus", "nohz_full", "rcu_nocbs", "irqaffinity", "nowatchdog",
                  "nosoftlockup", "rcupdate.rcu_normal_after_boot", "mitigations", "nokaslr")


class Failed(Exception):
    """Something the batch can't continue past, said in words."""


def say(text):
    print(f"{datetime.now():%H:%M:%S}  {text}", flush=True)


# -- the Pi, when it runs Linux ------------------------------------------

class Pi:
    def __init__(self, host):
        self.host = host
        self.options = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"]

    def try_sh(self, script, timeout=60):
        """Run a shell script on the Pi: (exit status, stdout, stderr)."""
        try:
            r = subprocess.run(["ssh", *self.options, self.host, "sh -s"], input=script,
                               capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            return 255, "", "timed out"
        return r.returncode, r.stdout, r.stderr

    def sh(self, script, timeout=60):
        """Run a shell script on the Pi and return what it prints."""
        status, out, err = self.try_sh("set -e\n" + script, timeout)
        if status:
            raise Failed(f"a command failed on {self.host}: {err.strip() or out.strip()}")
        return out

    def copy(self, local, remote):
        """Copy a file into the home directory there. Under another name first: a program
        that still runs, from a batch that was stopped, can be replaced but not written to."""
        r = subprocess.run(["scp", "-q", *self.options, local, f"{self.host}:{remote}.new"],
                           capture_output=True, text=True)
        if r.returncode:
            raise Failed(f"copying {local} failed: {r.stderr.strip()}")
        self.sh(f"mv -f {remote}.new {remote}")

    def write(self, path, text):
        """Write a file as root. The text must not contain a line `EOF`."""
        self.sh(f"sudo -n tee {path} >/dev/null <<'EOF'\n{text.rstrip()}\nEOF\nsync\n")

    def boot_id(self):
        """Different after every boot; None if the Pi doesn't answer."""
        status, out, _ = self.try_sh("cat /proc/sys/kernel/random/boot_id", timeout=15)
        return out.strip() if status == 0 else None

    def restart(self, tryboot):
        self.try_sh("sync; sudo -n reboot" + (" '0 tryboot'" if tryboot else ""), timeout=20)

    def wait_for_linux(self, old_boot_id, timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if (self.boot_id() or old_boot_id) != old_boot_id:
                return
            time.sleep(3)
        raise Failed(f"{self.host} did not come back within {timeout} s")

    def health(self):
        """Temperature (C) and the firmware's throttling flags."""
        out = self.sh("vcgencmd measure_temp; vcgencmd get_throttled")
        temp = re.search(r"temp=([\d.]+)", out)
        flags = re.search(r"throttled=(0x[0-9a-f]+)", out)
        return dict(temp_c=float(temp[1]) if temp else None,
                    throttled=flags[1] if flags else None)

    def others(self):
        """What else this Linux runs, to explain a bad run with. Asking is work for
        the Pi too, so never during a run."""
        def lines(command):
            return [line.strip() for line in self.try_sh(command)[1].splitlines()]
        return dict(
            image=lines("cat /etc/rpi-issue"),  # stage2 is the one without a desktop
            desktop=lines("systemctl is-active graphical.target"),
            services=[line.split()[0] for line in lines(
                "systemctl list-units --type=service --state=running --no-legend --plain") if line],
            timers=lines("systemctl list-timers --all --no-legend --no-pager"),
            busiest=lines("ps -eo cputimes,comm --sort=-cputimes | head -n 15"))

    def boot_linux(self, setup, settle, clock):
        """Boot into one of the LINUX setups, and run the cores at `clock` MHz.
        Returns a description of it."""
        words = self.sh(f"cat {BOOT}/cmdline.txt").split()
        words = [w for w in words if w.split("=")[0] not in ISOLATION_ARGS]
        self.write(f"{BOOT}/cmdline-batch.txt", " ".join(words + setup["cmdline"].split()))
        config = self.sh(f"cat {BOOT}/config.txt")
        self.write(f"{BOOT}/tryboot.txt",
                   f"{config}\n[all]\ncore_freq_min={CORE_MHZ}\ncmdline=cmdline-batch.txt\n"
                   + (f"kernel={setup['kernel']}\n" if setup["kernel"] else ""))
        old = self.boot_id()
        self.restart(tryboot=True)
        self.wait_for_linux(old)

        running = self.sh("cat /proc/cmdline").split()
        missing = [w for w in setup["cmdline"].split() if w not in running]
        extra = [w for w in running if w.split("=")[0] in ISOLATION_ARGS
                 and w not in setup["cmdline"].split()]
        if missing or extra:
            raise Failed(f"Linux booted with the wrong command line (missing {missing}, "
                         f"unexpected {extra}): did tryboot.txt take effect?")
        if self.try_sh(setup["proof"])[0]:
            raise Failed(f"Linux booted, but not this setup: `{setup['proof']}` fails. It runs "
                         + self.sh("uname -a").strip())
        # a kernel built without a feature shows its setting in /proc/cmdline
        # all the same, and says so only in the boot log
        unknown = self.sh("sudo -n dmesg | grep -m1 'Unknown kernel command line' || true")
        ignored = [w for w in setup["cmdline"].split() if w in unknown]
        for command in setup["root"]:
            if self.try_sh(f"sudo -n sh -c '{command}'")[0]:
                ignored.append(command)
        if ignored:
            say(f"  NOTE: these had no effect here: {', '.join(ignored)}")
        self.sh(f"""
            cd /sys/devices/system/cpu/cpufreq/policy0
            echo performance | sudo -n tee scaling_governor >/dev/null
            echo {clock * 1000} | sudo -n tee scaling_max_freq >/dev/null""")
        if not setup["fair_server"]:
            self.sh("""sudo -n sh -c 'for f in /sys/kernel/debug/sched/fair_server/cpu*/runtime
                       do echo 0 > "$f"; done'""")
        if setup["work"]:
            self.sh("sudo -n systemd-run -q --unit=batch-work -p CPUAffinity=0 "
                    f"sh -c '{setup['work']}'")
        others = self.others()
        say(f"  Linux is up; letting it settle for {settle} s")
        time.sleep(settle)
        other_clocks = self.sh("vcgencmd measure_clock core || true; "
                               "vcgencmd get_config sdram_freq || true").split()
        khz = self.sh("cat /sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq").strip()
        if abs(int(khz) / 1000 - clock) > clock / 50:
            raise Failed(f"the cores run at {int(khz) / 1000:.0f} MHz, not {clock}")
        core = re.search(r"frequency\(\d+\)=(\d+)", " ".join(other_clocks))
        if core and abs(int(core[1]) / 1e6 - CORE_MHZ) > CORE_MHZ / 20:
            say(f"  WARNING: the core clock is at {int(core[1]) / 1e6:.0f} MHz, not {CORE_MHZ}: "
                "krust and Linux may not be comparable")
        return dict(
            uname=self.sh("uname -a").strip(),
            cmdline=" ".join(running),
            ignored=ignored,
            others=others,
            fair_server=self.sh("sudo -n sh -c 'cat /sys/kernel/debug/sched/fair_server/"
                                "cpu*/runtime' 2>/dev/null || true").split(),
            clock_khz=khz,
            other_clocks=other_clocks,
            kernel_config=self.sh("grep -hE '^CONFIG_(HZ|NO_HZ|PREEMPT|RCU_NOCB|CPU_ISOL)"
                                  "[A-Z_]*=' /boot/config-$(uname -r) || true").split())

    def bench(self, command, seconds):
        """Run the bench and return its output. It runs on its own, writing to
        memory, and nobody asks until it should be done: a terminal, the
        network or the SD card would interrupt the thing being measured."""
        self.sh(f"""
            cd /dev/shm
            rm -f batch.out batch.done
            nohup sh -c '{command} > batch.out 2>&1; echo $? > batch.done' \\
                >/dev/null 2>&1 </dev/null &""")
        time.sleep(seconds + 1)
        deadline = time.monotonic() + 2 * seconds + 120
        while time.monotonic() < deadline:
            status, out, _ = self.try_sh("cat /dev/shm/batch.done")
            if status == 0 and out.strip():
                text = self.sh("cat /dev/shm/batch.out")
                if out.strip() != "0" or "FAILED" in text:
                    raise Failed(f"the bench failed:\n{text}")
                return text
            time.sleep(5)
        raise Failed("the bench did not finish in time")


# -- krust, over the serial line -----------------------------------------

class Console:
    PROMPT = "\nkrust> "

    def __init__(self, path):
        try:
            self.fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        except OSError as e:
            raise Failed(f"can't open {path}: {e.strerror} (is `screen` still using it? "
                         "`killall screen` closes it)") from e
        attr = termios.tcgetattr(self.fd)
        attr[0] = attr[1] = attr[3] = 0  # raw: change nothing on the way in or out
        attr[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attr[4] = attr[5] = termios.B115200
        termios.tcsetattr(self.fd, termios.TCSANOW, attr)
        termios.tcflush(self.fd, termios.TCIOFLUSH)

    def close(self):
        os.close(self.fd)

    def read_until(self, end, timeout, what):
        """Read until the text ends with `end`. Returns it all, without \\r."""
        text = ""
        deadline = time.monotonic() + timeout
        while not text.endswith(end):
            left = deadline - time.monotonic()
            if left <= 0:
                raise Failed(f"krust: {what}: nothing after {timeout:.0f} s. The last it said "
                             f"was:\n{text[-800:]}")
            if select.select([self.fd], [], [], min(left, 1))[0]:
                text += os.read(self.fd, 65536).decode(errors="replace").replace("\r", "")
        return text

    def run(self, command, timeout):
        """Type a command and return what it prints. Waits for each character
        to come back before sending the next, so none can be lost."""
        for c in command:
            os.write(self.fd, c.encode())
            self.read_until(c, 5, f"typing {command!r}")
        os.write(self.fd, b"\r")
        return self.read_until(self.PROMPT, timeout, repr(command))[1:-len(self.PROMPT) + 1]


# -- the batch ------------------------------------------------------------

def experiment(dem):
    """What a DEM file holds: its rounds, detectors and error mechanisms."""
    with open(dem) as f:
        lines = f.read().splitlines()
    detectors = [int(x.split()[1]) for x in lines if x.startswith("D ")]
    return 1 + max(detectors), len(detectors), sum(x.startswith("M ") for x in lines)


def shots(a, period):
    """How many of each qubit are recorded: with --replay, as many as fit in the time."""
    if not a.replay:
        return a.n
    return max(1, round(a.replay * 60e9 / (experiment(a.dem)[0] * period)))


def warmup(a):
    return REPLAY_WARMUP if a.replay else WARMUP


def krust_command(a, period, seed):
    if a.noise:
        return f"noise {a.noise}"
    if a.dem:
        cores = (f"{a.decoders}:{a.all_qubits}" if a.all_qubits else
                 f"{a.decoders}x{a.qubits}" if a.qubits > 1 else a.decoders)
        return (f"wstream {shots(a, period)} {seed} {period} {a.window[0]} {a.window[1]} {cores} "
                f"{warmup(a)}" + (" count" if a.count else "") + (" move" if a.move else "")
                + (" busy" if a.busy else "") + (" replay" if a.replay else ""))
    return f"mstream {a.code} {a.d} {a.p} {a.n} {seed} {period} {a.decoders} {WARMUP}"


def bench_command(a, period, seed):
    if a.noise:
        return f"$HOME/bench --noise {a.noise} --decoders 3"
    if a.dem:
        what = (f"--dem $HOME/{os.path.basename(a.dem)} {shots(a, period)} {seed} "
                f"--window {a.window[0]} {a.window[1]}")
    else:
        what = f"{a.code} {a.d} {a.p} {a.n} {seed}"
    return (f"$HOME/bench {what} --stream {period} --decoders {a.decoders} "
            + (f"--qubits {a.qubits} " if a.qubits > 1 else "")
            + (f"--all-qubits {a.all_qubits} " if a.all_qubits else "")
            + f"--warmup {warmup(a)} --dump" + (" --count" if a.count else "")
            + (" --move" if a.move else "") + (" --busy" if a.busy else "")
            + (" --replay" if a.replay else ""))


def linux_options(a, setup):
    """The bench's own options in one of the LINUX setups."""
    if a.noise or a.decoders < 3:  # --noise has no producer: three cores from core 1 on
        return setup["bench"]
    return setup["bench"].replace("--cpu 1", "--cpu 0")


def seconds_for(a, period):
    """Roughly how long a run takes on the Pi."""
    if a.noise:
        return a.noise
    if not a.dem:
        return (a.n + WARMUP) * period / 1e9
    rounds, detectors, mechanisms = experiment(a.dem)
    qubits = a.all_qubits or a.decoders * a.qubits
    draw = mechanisms * qubits * DRAW * CLOCK_MHZ / a.clock  # one shot of each
    if a.replay:
        room = 32768 // math.ceil(detectors / 64)  # at most: see Run::batches in rounds.rs
        warm = min(REPLAY_WARMUP, room // 4)
        return room * draw + a.replay * 60 * room / (room - warm) * 1.02
    return (a.n + WARMUP) * (rounds * period / 1e9 + draw)


def run_name(a, system, period, boot):
    if a.noise:
        return f"{system}-noise-{a.noise}s-boot{boot}.txt"
    what = (f"{os.path.basename(a.dem).removesuffix('.dem')}-w{a.window[0]}-{a.window[1]}"
            if a.dem else f"{a.code}-d{a.d}-p{a.p}")
    return f"{system}-{what}-{period}ns-boot{boot}.txt"


def save(a, system, period, boot, command, text, extra=()):
    """Check a run's log and write it to the results directory."""
    path = os.path.join(a.dir, run_name(a, system, period, boot))
    head = [f"system: {system}", f"boot: {boot}", f"date: {datetime.now().isoformat()}",
            f"command: {command}", *extra]
    if a.clock != CLOCK_MHZ:
        head.append(f"clock: {a.clock} MHz")
    with open(path + ".part", "w") as f:
        f.write("".join(f"# {line}\n" for line in head) + text.replace("\r", ""))
    try:
        runs = [noise.parse(path + ".part")] if a.noise else plot.parse(path + ".part")
    except SystemExit as e:  # how both report a damaged log
        raise Failed(str(e)) from e
    if a.busy and "\nload: " not in text:
        raise Failed(f"{path}.part: nothing kept a core busy")
    if a.noise:
        cores = runs[0]["cores"]
        if len(cores) != (4 if system == "krust" else 3):
            raise Failed(f"{path}.part: only cores {sorted(cores)} watched")
        os.rename(path + ".part", path)
        core = max(cores, key=lambda c: cores[c]["longest"])
        say(f"  {sum(c['count'] for c in cores.values()):,} gaps, longest "
            + (f"{noise.duration(cores[core]['longest'])} on core {core}"
               if cores[core]["count"] else "none"))
        return
    expected = set(histograms(a))
    if len(runs) != 1 or set(runs[0]["hists"]) != expected:
        raise Failed(f"{path}.part doesn't hold one complete run")
    r = runs[0]
    if a.replay and r["stalls"] is None:
        raise Failed(f"{path}.part: this was no replay")
    if a.count and not r["counts"]:
        raise Failed(f"{system} didn't count anything: see {path}.part")
    if a.dem and r["code"] != os.path.basename(a.dem):
        raise Failed(f"{system} ran {r['code']}, not {a.dem}")
    for other in SYSTEMS:
        theirs = os.path.join(a.dir, run_name(a, other, period, boot))
        if os.path.exists(theirs) and (f := plot.parse(theirs)[0]["fails"]) != r["fails"]:
            raise Failed(f"{system} counted {r['fails']} logical failures but {other} counted "
                         f"{f} on the same shots: one of them decoded wrongly. See {path}.part "
                         f"and {theirs}")
    os.rename(path + ".part", path)
    if a.move:
        cost = re.search(r"^a move costs .*$", text, re.M)
        say(f"  {period / 1000:g} µs: {cost[0]}, {r['fails']} failures")
        return
    us = {k: v / r["freq"] * 1e6 for k, v in r["summaries"]["latency"].items()}
    say(f"  {period / 1000:g} µs: p50 {us['p50']:.2f}, p99.99 {us['p99.99']:.2f}, "
        f"max {us['max']:.2f} µs, {r['fails']} failures"
        + (f", {r['waited']:.1%} of windows waited" if a.dem else "")
        + (f", {plot.stalls_of(r)}" if a.replay else ""))


def histograms(a):
    """What a run records: windows, or whole shots. `noise` prints its own."""
    if a.noise:
        return ()
    if a.move:
        return ("stayed", "moved")
    if a.dem:
        return ("latency", "ontime", "decode", *(["reaction"] if a.sched else []),
                *(["excess"] if a.replay else []))
    return ("latency", "decoded", "decode")


def krust_config(a):
    return (KRUST_CONFIG.replace(f"={CLOCK_MHZ}\n", f"={a.clock}\n")
            + "".join(line + "\n" for line in a.krust_config))


def run_krust(a, pi, boot, periods):
    pi.write(f"{BOOT}/tryboot.txt", krust_config(a))
    old = pi.boot_id()
    console = Console(a.serial)
    try:
        pi.restart(tryboot=True)
        log = console.read_until(Console.PROMPT, 120, "waiting for it to boot")
        banner = re.search(r"^krust .*\(.*\).*$", log, re.M)
        for period in periods:
            command = krust_command(a, period, boot)
            seconds = seconds_for(a, period)
            text = console.run(command, (1 if a.noise else 3) * seconds + 120)
            for hist in histograms(a):
                text += console.run("hist" + ("" if hist == "decode" else " " + hist), 60)
            save(a, "krust", period, boot, command, text,
                 [f"kernel: {banner[0] if banner else 'unknown'}",
                  *(f"config.txt: {line}" for line in a.krust_config)])
        for c in "reboot":
            os.write(console.fd, c.encode())
            console.read_until(c, 5, "typing 'reboot'")
        os.write(console.fd, b"\r")
        console.read_until("rebooting\n", 5, "'reboot'")
    finally:
        console.close()
    pi.wait_for_linux(old)
    return dict(banner=banner[0] if banner else None, config=krust_config(a))


def run_linux(a, pi, system, boot, periods):
    setup = LINUX[system]
    about = pi.boot_linux(setup, a.settle, a.clock)
    for period in periods:
        root = "sudo -n " if "--fifo" in setup["bench"] else ""
        command = f"{root}{bench_command(a, period, boot)} {linux_options(a, setup)}".strip()
        text = pi.bench(command, seconds_for(a, period))
        if setup["work"] and pi.try_sh("systemctl is-active -q batch-work")[0]:
            raise Failed(f"the other work stopped: {setup['work']}")
        h = pi.health()
        save(a, system, period, boot, command, text,
             [f"temperature after: {h['temp_c']} C", f"throttled: {h['throttled']}",
              *([f"on core 0 meanwhile: {setup['work']}"] if setup["work"] else [])])
        if h["throttled"] not in (None, "0x0"):
            say(f"  WARNING: the firmware reports throttling or low voltage ({h['throttled']})")
    about["others_after"] = pi.others()
    return about


def cool_down(pi, limit):
    """Start every boot from a similar temperature."""
    for _ in range(60):
        temp = pi.health()["temp_c"]
        if temp is None or temp <= limit:
            return
        say(f"  {temp} C: waiting for it to cool to {limit} C")
        time.sleep(15)
    say(f"  WARNING: still at {temp} C after 15 minutes; going on")


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def git_version():
    r = subprocess.run(["git", "describe", "--always", "--dirty"], cwd=ROOT,
                       capture_output=True, text=True)
    return r.stdout.strip() or "unknown"


# Choices made when building both (decoder/src/options.rs): KRUST_SCHED and so on
OPTIONS = ("sched", "stagger", "noisy", "colors", "layout", "layout_seed", "large")


def build(dem, **options):
    chosen = {k: "1" if v is True else str(v) for k, v in options.items() if v}
    say("building krust and the bench" + (f", with {dem} in krust" if dem else "")
        + "".join(f", {k.upper()}={v}" for k, v in chosen.items()))
    env = dict(os.environ, KRUST_DEM=os.path.abspath(dem) if dem else "")
    for k in OPTIONS:  # not what the shell may have set for something else
        env.pop(f"KRUST_{k.upper()}", None)
        if k in chosen:
            env[f"KRUST_{k.upper()}"] = chosen[k]
    env.setdefault("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER", "rust-lld")
    for command in (["make", "-s", "BOARD=pi4", "all"],
                    ["aarch64-elf-objcopy", "-O", "binary", "bin/kernel.elf", KRUST],
                    ["cargo", "build", "-q", "-p", "bench", "--release", "--target",
                     "aarch64-unknown-linux-musl"]):
        if subprocess.run(command, cwd=ROOT, env=env).returncode:
            raise Failed(f"this failed: {' '.join(command)}")


def prepare(a):
    """Start the results directory, or check that this batch can continue the
    one in it. Returns the paths of the two binaries, and points `a.dem` at the
    batch's own copy."""
    path, bins = os.path.join(a.dir, "batch.json"), os.path.join(a.dir, "bin")
    krust, bench = os.path.join(bins, "krust.img"), os.path.join(bins, "bench")
    dem = os.path.join(bins, os.path.basename(a.dem)) if a.dem else None
    # the settings no file name shows, or that krust.img depends on
    same = dict(n=a.n, decoders=a.decoders, dem=os.path.basename(a.dem) if a.dem else None)
    if a.krust_config:
        same["krust_config"] = a.krust_config
    if a.count:
        same["count"] = True
    if a.qubits > 1:
        same["qubits"] = a.qubits
    if a.all_qubits:
        same["all_qubits"] = a.all_qubits
    if a.move:
        same["move"] = True
    if a.busy:
        same["busy"] = True
    if a.replay:
        same["replay"] = a.replay
    if a.noise:
        same = dict(noise=a.noise)
    if a.clock != CLOCK_MHZ:
        same["clock"] = a.clock
    same.update({k: getattr(a, k) for k in OPTIONS if getattr(a, k)})
    if os.path.exists(path):
        with open(path) as f:
            before = json.load(f)
        if before.get("core_mhz") != CORE_MHZ:  # not noted before Dec 22, 2026
            raise Failed(f"{a.dir} holds a batch that ran without core_freq_min={CORE_MHZ}: "
                         "use another directory")
        # left out where they aren't used
        for k in ("krust_config", "count", "qubits", "all_qubits", "noise", "move", "busy",
                  "replay", "clock", *OPTIONS):
            same.setdefault(k, None)
        if changed := [k for k in same if before.get(k) != same[k]]:
            raise Failed(f"{a.dir} holds a batch with a different --{changed[0].replace('_', '-')} "
                         f"({before.get(changed[0])}): use another directory")
        for binary, key in ((krust, "krust_sha256"), (bench, "bench_sha256"),
                            (dem, "dem_sha256")):
            if binary and (not os.path.exists(binary) or sha256(binary) != before[key]):
                raise Failed(f"{binary} is missing or not the one this batch started with: "
                             "use another directory")
        say(f"continuing the batch in {a.dir}, with its own binaries ({before['git']})")
        a.dem = dem
        return krust, bench

    if not a.no_build:
        build(a.dem, **{k: getattr(a, k) for k in OPTIONS})
    git = git_version()
    if git.endswith("-dirty") or git == "unknown":
        say("WARNING: there are uncommitted changes, so these results can't be traced to a "
            "commit. Fine for a trial, not for the paper")
    os.makedirs(bins, exist_ok=True)
    shutil.copy(os.path.join(ROOT, KRUST), krust)
    shutil.copy(os.path.join(ROOT, BENCH), bench)
    if dem:
        shutil.copy(a.dem, dem)
        a.dem = dem
    with open(path, "w") as f:
        json.dump(dict(**same, core_mhz=CORE_MHZ, git=git, krust_sha256=sha256(krust),
                       bench_sha256=sha256(bench),
                       dem_sha256=sha256(dem) if dem else None), f, indent=1)
    return krust, bench


def check(a, pi, systems):
    """Everything that would otherwise go wrong at 3 am."""
    problems = []
    status, _, err = pi.try_sh("true", timeout=20)
    if status:
        problems.append(f"no SSH to {a.host} without a password ({err.strip()}).\n"
                        f"    Once: ssh-keygen -t ed25519 (if you have no key), then "
                        f"ssh-copy-id {a.host}")
    elif pi.try_sh("sudo -n true")[0]:
        problems.append("sudo on the Pi asks for a password.\n    Once, on the Pi:\n"
                        "    echo \"$USER ALL=(ALL) NOPASSWD: ALL\" | "
                        "sudo tee /etc/sudoers.d/010-batch")
    else:
        for s in set(systems) & set(LINUX):
            if (image := LINUX[s]["kernel"]) and pi.try_sh(f"[ -e {BOOT}/{image} ]")[0]:
                problems.append(f"{s} needs {BOOT}/{image}.\n    {LINUX[s]['get']}")
    if "krust" in systems:
        if not a.serial:
            problems.append("no serial adapter found (/dev/cu.usbserial-*): plug it in, or "
                            "name it with --serial")
        else:
            try:
                Console(a.serial).close()
            except (Failed, termios.error) as e:
                problems.append(str(e))
            if shutil.which("lsof"):
                users = subprocess.run(["lsof", "-t", a.serial], capture_output=True, text=True)
                if set(users.stdout.split()) - {str(os.getpid())}:
                    problems.append(f"another program is using {a.serial}: `killall screen`")
    if problems:
        raise Failed("not ready:\n  - " + "\n  - ".join(problems))
    say(f"ready: {a.host} answers, sudo works"
        + (f", {a.serial} opens" if "krust" in systems else ""))


def run_batch(a):
    systems, pi = a.systems, Pi(a.host)
    check(a, pi, systems)
    krust, bench = prepare(a)

    plan = []
    for boot in range(1, a.boots + 1):
        rng = random.Random(boot)  # the same order when continued
        for system in rng.sample(SYSTEMS, len(SYSTEMS)):
            order = rng.sample(sorted(a.periods), len(a.periods))
            left = [t for t in order
                    if not os.path.exists(os.path.join(a.dir, run_name(a, system, t, boot)))]
            if system in systems and left:
                plan.append((boot, system, left))
    if not plan:
        say("nothing left to run")
        return
    seconds = sum(90 + (a.settle if s != "krust" else 0)
                  + sum(seconds_for(a, t) + 10 for t in left) for _, s, left in plan)
    say(f"{sum(len(left) for *_, left in plan)} runs in {len(plan)} boots: about "
        f"{seconds / 60:.0f} minutes" + (f" ({seconds / 3600:.1f} hours)" if seconds > 5400 else ""))

    if sys.platform == "darwin":  # don't let the Mac fall asleep meanwhile
        subprocess.Popen(["caffeinate", "-i", "-w", str(os.getpid())])
    pi.sh(f"[ -e tryboot.before-batch.txt ] || [ ! -e {BOOT}/tryboot.txt ] || "
          f"cp {BOOT}/tryboot.txt tryboot.before-batch.txt")
    if "krust" in systems:
        pi.copy(krust, "krust.img")
        pi.sh(f"sudo -n cp krust.img {BOOT}/krust.img; sync")
        if sha256(krust) not in pi.sh(f"sha256sum {BOOT}/krust.img"):
            raise Failed("krust.img did not arrive on the Pi intact")
    if set(systems) & set(LINUX):
        pi.copy(bench, "bench")
        pi.sh("chmod +x bench")
        if a.dem:
            pi.copy(a.dem, os.path.basename(a.dem))

    for i, (boot, system, periods) in enumerate(plan, 1):
        say(f"[{i}/{len(plan)}] boot {boot}: {system}")
        for attempt in (1, 2):
            try:
                cool_down(pi, a.cool)
                record = dict(boot=boot, system=system, start=datetime.now().isoformat(),
                              before=pi.health())
                todo = [t for t in periods
                        if not os.path.exists(os.path.join(a.dir, run_name(a, system, t, boot)))]
                about = (run_krust(a, pi, boot, todo) if system == "krust"
                         else run_linux(a, pi, system, boot, todo))
                record.update(about, after=pi.health(), end=datetime.now().isoformat())
                with open(os.path.join(a.dir, "boots.jsonl"), "a") as f:
                    f.write(json.dumps(record) + "\n")
                break
            except Failed as e:
                if not pi.boot_id():
                    raise Failed(f"{e}\n{a.host} doesn't answer. Unplug the Pi, plug it back "
                                 "in, and run the same command again to continue") from e
                if attempt == 2 or "decoded wrongly" in str(e):
                    raise
                say(f"  {e}\n  trying this boot once more")
    pi.write(f"{BOOT}/tryboot.txt", KRUST_CONFIG)
    # Back to the Pi's own Linux, and wait for it: another batch may follow at once.
    old = pi.boot_id()
    pi.restart(tryboot=False)
    try:
        pi.wait_for_linux(old)
    except Failed as e:
        say(f"WARNING: {e}. The results are safe")
    say("done. For a table and figures:\n"
        + (f"    python3 bench/noise.py {a.dir}" if a.noise else
           f"    python3 bench/moves.py {a.dir}" if a.move else
           f"    python3 bench/batch.py summary {a.dir}\n    python3 bench/compare.py {a.dir}"))


# -- the summary ----------------------------------------------------------

def percentile(run, metric, q):
    """In us, as decoder::hist computes it: the smallest time that at least a
    fraction `q` of the samples took no longer than. None if fewer than 10
    samples are slower: that would be chance, not a percentile."""
    buckets = run["hists"][metric]
    total = sum(c for *_, c in buckets)
    if round(total * (1 - q)) < 10:
        return None
    need, seen = math.ceil(round(total * q, 6)), 0
    for _, hi, count in buckets:
        seen += count
        if seen >= need:
            return min(hi, run["summaries"][metric]["max"]) / run["freq"] * 1e6


def summary(a):
    if glob.glob(os.path.join(a.dir, "*-noise-*-boot*.txt")):
        noise.report(a.dir)
        return
    groups = {}
    for path in glob.glob(os.path.join(a.dir, "*-boot*.txt")):
        with open(path) as f:
            system = re.search(r"^# system: (\S+)", f.read(), re.M)
        for r in plot.select(plot.parse(path), a.metric):
            what = (f"{r['code']}, windows of {r['window'][0]} + {r['window'][1]} rounds, "
                    f"{plot.qubits_of(r)}"
                    if r["window"] else
                    f"{r['code']}, d = {r['d']}, p = {(r['p'] or 0) / 1e4:g}%")
            long = (f"{r['streamed_s'] / 60:,.4g} minutes per run, the same shots over and over"
                    if r["stalls"] is not None else f"{r['n']:,} shots per run")
            key = (f"{what}, {long}", r["period_ns"],
                   system[1] if system else r["label"])
            groups.setdefault(key, []).append(r)
    if not groups:
        raise Failed(f"no finished runs in {a.dir}")

    def cell(values):
        """The median over boots, and the lowest and highest."""
        if None in values:
            return "–"
        mid = f"{statistics.median(values):.2f}"
        return mid if len(values) == 1 else f"{mid} ({min(values):.2f}–{max(values):.2f})"

    order = {s: i for i, s in enumerate(SYSTEMS)}
    last = None
    for key in sorted(groups, key=lambda k: (k[0], -k[1], order.get(k[2], 99))):
        what, period, system = key
        runs = groups[key]
        windows = runs[0]["window"]
        if what != last:
            last = what
            print(f"\n{what}. {a.metric} in µs: median over boots (lowest–highest)\n")
            print("| Period | System | Boots | p50 | p99.99 | p99.9999 | Max |"
                  + (" Waited |" if windows else ""))
            print("| --- " * (8 if windows else 7) + "|")
        cells = [cell([percentile(r, a.metric, q) for r in runs])
                 for q in (0.5, 0.9999, 0.999999)]
        cells.append(cell([r["summaries"][a.metric]["max"] / r["freq"] * 1e6 for r in runs]))
        if windows:
            cells.append(f"{statistics.median(r['waited'] for r in runs):.2%}")
        print(f"| {period / 1000:g} µs | {system} | {len(runs)} | " + " | ".join(cells) + " |")
    if windows:
        print("\nWaited: windows whose rounds had all arrived before their decoder was free. Near "
              "100%,\nthe decoder can't keep up, and its latency only measures how long the "
              "run was.")
    stall_table({k: g for k, g in groups.items() if g[0]["stalls"] is not None}, order)
    count_table({k: [r["counts"] for r in g if r["counts"]] for k, g in groups.items()}, order)
    print()


def stall_table(groups, order):
    """What held up the decoders in a replay, a line per system."""
    last = None
    for key in sorted(groups, key=lambda k: (k[0], -k[1], order.get(k[2], 99))):
        what, period, system = key
        if what != last:
            last = what
            print("\nStalls: when windows took over 0.1 ms longer than the same windows at "
                  "their best\n")
            print("| Period | System | Hours | Stalls | Per hour | Longest | Windows held up |")
            print("| --- " * 7 + "|")
        runs = groups[key]
        hours = sum(r["streamed_s"] for r in runs) / 3600
        stalls = [s for r in runs for s in r["stalls"]]
        # no more than 1024 of a run are listed
        more = "over " if any(r["stalls_left_out"] for r in runs) else ""
        longest = f"{max(s['late_us'] for s in stalls) / 1000:.2f} ms" if stalls else "–"
        print(f"| {period / 1000:g} µs | {system} | {hours:.2f} | {more}{len(stalls)} | "
              f"{more}{len(stalls) / hours:.3g} | {longest} | "
              f"{sum(s['windows'] for s in stalls) + sum(r['stalls_left_out'] for r in runs):,} |")


def count_table(groups, order):
    """What was counted per window, a column per system."""
    groups = {k: g for k, g in groups.items() if g}
    for what, period in sorted({k[:2] for k in groups}, key=lambda k: (k[0], -k[1])):
        systems = sorted((k[2] for k in groups if k[:2] == (what, period)),
                         key=lambda s: order.get(s, 99))
        columns = [groups[what, period, s] for s in systems]
        print(f"\n{what}, a round every {period / 1000:g} µs. Counted per window, "
              "waiting included: mean over boots\n")
        print("| Event | " + " | ".join(systems) + " |")
        print("| --- " * (1 + len(systems)) + "|")
        for name in columns[0][0]:
            print(f"| {name} | "
                  + " | ".join(f"{statistics.mean(c[name] for c in g):,.2f}" for g in columns)
                  + " |")


def numbers(text):
    return [int(x) for x in text.split(",")]


def system_list(text):
    names = text.split(",")
    if bad := [s for s in names if s not in SYSTEMS]:
        raise argparse.ArgumentTypeError(f"{bad[0]} is not one of {', '.join(SYSTEMS)}")
    return names


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="what", required=True)
    serial = next(iter(sorted(glob.glob("/dev/cu.usbserial-*"))), None)
    for name, text in (("run", "run a batch, or continue one"),
                       ("check", "check that the Pi and the serial line are ready")):
        p = sub.add_parser(name, help=text)
        if name == "run":
            p.add_argument("dir", help="results directory")
        p.add_argument("--host", default=os.environ.get("KRUST_PI"), metavar="USER@ADDRESS",
                       help="the Pi, as ssh takes it (default: KRUST_PI in the environment)")
        p.add_argument("--serial", default=serial, help="serial port (default: the adapter's)")
        p.add_argument("--systems", type=system_list, default=["krust", "stock", "tuned"],
                       help=f"which of {','.join(SYSTEMS)} (default: krust,stock,tuned)")
    p = sub.choices["run"]
    p.add_argument("--boots", type=int, default=1,
                   help="boots of each system (default: 1, for a first look; continue with more)")
    p.add_argument("--code", choices=["surf", "rep"], default="surf")
    p.add_argument("--d", type=int, default=5, help="code distance (default: 5)")
    p.add_argument("--p", type=int, default=20_000, help="error rate, ppm (default: 20000)")
    p.add_argument("--dem", metavar="FILE",
                   help="run sliding windows on this detector error model, not --code")
    p.add_argument("--window", type=numbers, metavar="COMMIT,BUFFER",
                   help="with --dem: the rounds each window commits, and looks beyond")
    p.add_argument("--n", type=int,
                   help="shots per run (default: 1000000, or 100000 with --dem)")
    p.add_argument("--periods", type=numbers, default=[10_000, 2_000, 1_000],
                   help="ns between syndromes, or with --dem between rounds "
                        "(default: 10000,2000,1000)")
    p.add_argument("--count", action="store_true",
                   help="with --dem: count cache misses, mispredicted branches and so on per "
                        "window. Use --periods 100, so that the decoders never wait and only "
                        "decoding is counted")
    p.add_argument("--move", action="store_true",
                   help="with --dem: let the logical qubits change cores at random, and measure "
                        "what that costs. See bench/moves.py")
    p.add_argument("--busy", action="store_true",
                   help="with --dem: keep the core that is left over busy meanwhile, with the "
                        "same program on krust and Linux, one that takes the L2 cache and the "
                        "memory away from the decoders as fast as it can")
    p.add_argument("--replay", type=float, metavar="MINUTES",
                   help="with --dem, instead of --n: stream the first few thousand shots over "
                        "and over for so long. Each window comes back thousands of times, so "
                        "what it takes beyond its best is the system's doing (--metric excess)")
    p.add_argument("--clock", type=int, default=CLOCK_MHZ, metavar="MHZ",
                   choices=range(600, CLOCK_MHZ + 1, 100),
                   help=f"run the cores at 600 to {CLOCK_MHZ} MHz, in steps of 100 (default: "
                        f"{CLOCK_MHZ}). The memory and its bus stay as fast as they are")
    p.add_argument("--sched", choices=["pinned", "shared", "urgent"],
                   help="with --dem: build both so that every core has its own qubits, any free "
                        "core takes the window due the longest, or the same with urgent shots "
                        "first. All three time urgent shots apart (--metric reaction). pinned is "
                        "also how it works without this")
    p.add_argument("--stagger", action="store_true",
                   help="with --dem: build both so that the qubits' windows fall due one after "
                        "the other, not all at once")
    p.add_argument("--noisy", type=int, choices=range(2, 10), metavar="TIMES",
                   help="with --dem: build both so that qubit 0 has 2 to 9 times the errors")
    p.add_argument("--colors", action="store_true",
                   help="build krust so that each decoder core's working memory gets a quarter "
                        "of the L2 cache to itself. Linux has no such thing, and runs as usual")
    p.add_argument("--layout", choices=["shift", "scatter"],
                   help="build krust so that its tables are somewhere else in memory on every "
                        "boot: shift moves each in one piece, scatter every page by itself, as "
                        "on Linux. Without it all boots have the same layout, and say nothing "
                        "about how lucky it is. Each log says which `seed` it drew")
    p.add_argument("--layout-seed", type=int, metavar="SEED",
                   help="with --layout: always the layout of this seed")
    p.add_argument("--large", action="store_true",
                   help="build both with tables eight times as large, for up to distance 25. That "
                        "can change decode times: compare only batches that all have it")
    p.add_argument("--noise", type=int, metavar="SECONDS",
                   help="don't decode: on every decoder core, watch for this long, on each boot, "
                        "for moments when it wasn't running. See bench/noise.py")
    p.add_argument("--decoders", type=int, choices=[1, 2, 3], default=2,
                   help="decoder cores (default: 2). With 3, what plays the hardware has to "
                        "share core 0 with Linux, so its rounds are sometimes late there: "
                        "compare with --metric ontime")
    p.add_argument("--qubits", type=int, choices=[1, 2, 3, 4], default=1,
                   help="with --dem: logical qubits for each decoder core (default: 1)")
    p.add_argument("--all-qubits", type=int, metavar="N",
                   help="or this many in all, 1 to 4 for each decoder core, such as 7 for 3 cores")
    p.add_argument("--krust-config", action="append", default=[], metavar="LINE",
                   help="another line for krust's config.txt, such as core_freq_min=200, to "
                        "see what it changes; may be repeated")
    p.add_argument("--settle", type=int, default=60,
                   help="seconds to leave Linux alone after it boots (default: 60)")
    p.add_argument("--cool", type=float, default=60,
                   help="wait until the Pi is this cool, in C, before each boot (default: 60)")
    p.add_argument("--no-build", action="store_true", help="use the binaries already built")
    p = sub.add_parser("summary", help="print a batch's results as a table")
    p.add_argument("dir")
    p.add_argument("--metric", choices=plot.METRICS, default="latency")
    a = ap.parse_args()
    if a.what in ("run", "check") and not a.host:
        ap.error("which Pi? Say --host USER@ADDRESS, or once for all: "
                 "export KRUST_PI=user@raspberrypi.local")
    if a.what == "run":
        if bool(a.dem) != bool(a.window) or (a.window and len(a.window) != 2):
            ap.error("--dem and --window COMMIT,BUFFER go together")
        if (a.qubits > 1 or a.all_qubits) and not a.dem:
            ap.error("--qubits needs --dem and --window")
        if a.all_qubits and (a.qubits > 1
                             or not a.decoders <= a.all_qubits <= 4 * a.decoders):
            ap.error("--all-qubits takes 1 to 4 for each decoder core, and not --qubits too")
        if a.count and not a.dem:
            ap.error("--count needs --dem and --window")
        if a.move and (not a.dem or a.count or a.qubits > 1 or a.all_qubits
                       or a.decoders < 2):
            ap.error("--move needs --dem and --window and at least 2 decoders, and doesn't go "
                     "with --count or --qubits")
        if a.layout and a.colors:
            ap.error("--layout and --colors both say where krust's memory should be")
        if a.layout_seed is not None and not (a.layout and 0 < a.layout_seed < 2 ** 64):
            ap.error("--layout-seed goes with --layout, and is a number from 1 up")
        if (a.sched or a.noisy or a.stagger) and (not a.dem or a.move):
            ap.error("--sched, --stagger and --noisy need --dem and --window, and don't go with "
                     "--move")
        if a.replay is not None:
            if not a.dem or a.move or a.n or not 0 < a.replay <= 24 * 60:
                ap.error("--replay takes up to 1440 minutes, needs --dem and --window, and "
                         "doesn't go with --n or --move")
            windows = math.ceil((experiment(a.dem)[0] - a.window[1]) / a.window[0])
            most = max(shots(a, t) for t in a.periods) * max(windows, 1) * (
                a.all_qubits or a.decoders * a.qubits)
            if most >= 2 ** 32:
                ap.error(f"--replay {a.replay:g}: {most:,} windows are more than a run can "
                         "count (4,294,967,295). More boots do the same")
        if a.busy and (not a.dem or a.move or a.decoders > 2):
            ap.error("--busy needs --dem and --window and a core that is left over, so at most "
                     "2 decoders, and doesn't go with --move")
        if a.noise is not None:
            if a.dem or a.count or a.move or not 1 <= a.noise <= 86_400:
                ap.error("--noise takes 1 to 86400 seconds, and no --dem or --count")
            a.periods = [0]  # one run a boot
        a.n = a.n or (None if a.replay else 100_000 if a.dem else 1_000_000)
    try:
        if a.what == "run":
            run_batch(a)
        elif a.what == "check":
            check(a, Pi(a.host), a.systems)
        else:
            summary(a)
    except Failed as e:
        sys.exit(f"batch: {e}")
    except KeyboardInterrupt:
        sys.exit("\nbatch: stopped. Finished runs are kept: the same command continues. If the "
                 "Pi is still in krust, type `reboot` there or power-cycle it first")


if __name__ == "__main__":
    main()
