#!/usr/bin/env python3
"""Plot latency histograms and tails from krust and Linux bench logs.

Each log holds one or more runs: the header line `<code> d=.. p=.. ppm n=..
seed=.. warmup=..`, the summary, and the histogram block that `hist` (krust)
or `--dump` (bench, FreeRTOS, NuttX) prints. The platform is worked out from
the log (see `platform_of`); give LABEL=FILE instead of FILE to name a log's
legend entry yourself, for example when two logs differ only in a setting the
log doesn't record.

    python3 bench/plot.py results/krust.txt results/tuned-sparse*.txt \\
        -o results/d13_sparse_decode_latency.png

Streaming runs (krust's `stream`, `mstream` and `wstream`, `bench --stream`)
have more than one histogram each. --metric says which to plot:

    decode   the decode alone (the default, and all that other runs have)
    decoded  from when a shot was due until its own decode finished
    ontime   the latency had every round been sent when it was due (windows only)
    latency  from when it was due until its correction was available in order
    excess   in a replay (`wstream ... replay`, `bench --replay`): how much longer than at
             its best a window took

In sliding-window runs, each sample is a window, not a shot, and latency counts
from when the window's last round was due. They have no `decoded`. What sends
the rounds is a program, which an operating system can hold up; no real hardware
would be. `ontime` takes that out and leaves the decoder's side.

    python3 bench/plot.py --metric latency krust.txt "fair server off=iso2.txt" \\
        -o latency.png

In krust, `hist latency`, `hist decoded` and `hist` print them, right after
the run.

Left panel: histogram of every shot per platform, 1 us bins, log counts.
Right panel: the tail of every run (fraction of shots slower than t).
Needs matplotlib and numpy (pip3 install matplotlib numpy). bench/test_plot.py
tests the log parsing, which needs neither.
"""
import argparse
import os
import re
import sys

QEMU_HZ = 62_500_000  # QEMU's counter; the Pi 4's runs at 54 MHz
QEMU_NOTE = ("QEMU virt, 2× Cortex-A57, on an M1 Mac: times reflect emulation, not Cortex-A57 "
             "speed, and the emulated counter moves in 1 µs steps.")
PLATFORM_NOTES = {
    "krust": "krust: decoder on core 1, interrupts masked; runs back to back in one boot.",
    "linux": "Tuned Linux: Debian 13 (6.12), CPU 1 isolated (isolcpus, nohz_full, rcu_nocbs), "
             "SCHED_FIFO, mlockall; one boot per run.",
    "freertos": "FreeRTOS 11.3: decoder in a top-priority task on CPU 0 (FreeRTOS runs on one "
                "core), same decoder machine code as krust; one boot per run.",
    "nuttx": "NuttX 13.1 (2 CPUs): same decoder machine code as krust, pinned runs on CPU 1; "
             "one boot per run.",
}


def default_note(platforms, freqs):
    """The setup text: the QEMU line, then a line per platform shown. Those
    describe the QEMU experiments, so on other machines just the counter."""
    if freqs != {QEMU_HZ}:
        return "\n".join(f"Counter: {f / 1e6:g} MHz ({1e9 / f:.1f} ns per tick)."
                         for f in sorted(freqs))
    order = ("krust", "linux", "freertos", "nuttx")
    return "\n".join([QEMU_NOTE] + [PLATFORM_NOTES[p] for p in order if p in platforms])


def freertos_label(config):
    """A FreeRTOS run's legend label, from its `freertos: config:` line."""
    if config == "irqoff":
        return "FreeRTOS irqoff (interrupts masked)"
    return "FreeRTOS tick (1 kHz tick interrupt)"


def nuttx_label(config, text):
    """A NuttX run's legend label, from its `qecbench: config:` line."""
    if "irqoff" in config:
        return "NuttX irqoff (CPU 1, interrupts masked)"
    if "fifo" in config:
        if "qecbench: tickless" in text:
            return "NuttX tickless (CPU 1, SCHED_FIFO)"
        return "NuttX pinned (CPU 1, SCHED_FIFO, 1 kHz tick)"
    return f"NuttX default ({config})"

# bench/batch.py names each log's system in its first line; here for people
SYSTEMS = {
    "krust": "krust",
    "stock": "stock Linux",
    "isolated": "isolated Linux",
    "tuned": "tuned Linux",
    "quiet": "quiet Linux",
    "bare": "bare Linux",
    "rt": "RT Linux",
    "nohz-off": "our build, tick on",
    "nohz": "no-tick Linux",
    "nohz-bare": "no-tick Linux, nothing else running",
    "nohz-contig": "no-tick Linux, contiguous memory",
    "nohz-work": "no-tick Linux with other work",
    "nohz-rt": "no-tick RT Linux",
}

METRICS = {  # histogram label -> how the figure names it
    "decode": "decode time",
    "decoded": "time until decoded",
    "latency": "latency",
    "ontime": "latency with every round on time",
    "reaction": "latency of the last window of urgent shots",
    "excess": "delay beyond the same window's best",
    "stayed": "time for a window of a qubit that stayed on its core",
    "moved": "time for a window of a qubit that changed cores",
}

HEADER = re.compile(r"(\w[\w ]*?) d=(\d+) p=(\d+) ppm n=(\d+) seed=(\d+)(?: warmup=(\d+))?")
DEM_HEADER = re.compile(r"(\S+): \d+ detectors, \d+ edges, \d+ mechanisms "
                        r"n=(\d+) seed=(\d+) warmup=(\d+)")


CONFIG = re.compile(r"^(bench|freertos|qecbench): config: (.*)", re.M)


def platform_of(before, after):
    """(platform, config) of a run, from the log text before its header (since
    the last run) and after it (up to the next run). One log can hold several:
    a serial console sees both krust and Linux as the Pi reboots."""
    # krust says so after a run: its decode, mstream and stream commands
    if re.search(r"^ran (on core \d|with interrupts masked on every core|"
                 r"with syndromes from core 0)", after, re.M):
        return "krust", ""
    # the others say so before it, once per run or once per boot
    if found := CONFIG.findall(before):
        who, config = found[-1]
        return ({"bench": "linux", "freertos": "freertos", "qecbench": "nuttx"}[who],
                config.strip())
    return "other", ""


def label_of(run, text):
    """A run's legend label, for its platform and how it was set up."""
    platform, config, stream = run["platform"], run["config"], run["period_ns"] is not None
    if run["system"]:
        return SYSTEMS.get(run["system"], run["system"])
    if platform == "freertos":
        return freertos_label(config)
    if platform == "nuttx":
        return nuttx_label(config, text)
    if platform == "krust":
        if stream:
            return "krust (interrupts masked)"
        return ("krust (core 0, timer interrupts on)" if run["core"] == 0
                else "krust (core 1, interrupts masked)")
    if platform == "linux":
        if "fifo" not in config:
            return f"Linux ({config})"
        if "isolcpus=" not in text:
            return "Linux, SCHED_FIFO (CPUs not isolated)"
        return "tuned Linux (isolated CPUs)" if stream else "tuned Linux (isolated CPU 1)"
    return run["file"]


def parse(path):
    """Runs in a log. Each is a dict: the header's fields, failures, and for
    every histogram label (METRICS) its summary, in ticks, and its buckets."""
    with open(path, errors="replace") as f:
        text = f.read().replace("\r", "")
    system = re.match(r"# system: (\S+)", text)
    runs, cur = [], None
    starts = []  # where in the text each run's header is
    at = 0
    summary = None  # label of the summary being read
    hist = None  # (label, samples) of the histogram being read
    for line in text.split("\n"):
        start, at = at, at + len(line) + 1
        m, dem = HEADER.match(line), DEM_HEADER.match(line)
        if m or dem:
            if hist:
                break  # cut short: reported below
            cur = dict(file=path, system=system[1] if system else None, core=None,
                       period_ns=None, decoders=None, qubits=1, logical=None, window=None,
                       waited=None, hists={}, summaries={}, counts={},
                       stalls=None, stalls_left_out=0, streamed_s=None,
                       sched=None, stagger=False, noisy=1)
            counting = False
            starts.append(start)
            if m:
                cur.update(code=m[1], d=int(m[2]), p=int(m[3]), n=int(m[4]),
                           seed=int(m[5]), warmup=int(m[6]) if m[6] else 0)
            else:
                cur.update(code=os.path.basename(dem[1]), d=None, p=None, n=int(dem[2]),
                           seed=int(dem[3]), warmup=int(dem[4]))
            runs.append(cur)
            continue
        if cur is None:
            continue
        if counting and (m := re.fullmatch(r"  (\w.*?)\s+(\d+\.\d\d)", line)):
            cur["counts"][m[1]] = float(m[2])
            continue
        counting = line.startswith("counted per window")
        if m := re.match(r"logical failures: (\d+)", line):
            cur["fails"] = int(m[1])
        elif m := re.match(r"ran on core (\d)", line):
            cur["core"] = int(m[1])
        elif m := re.match(r"windows: \d+ per shot, each commits (\d+) and looks (\d+) further",
                           line):
            cur["window"] = (int(m[1]), int(m[2]))
        elif m := re.match(r"waited: (\d+) of (\d+) windows", line):
            cur["waited"] = int(m[1]) / int(m[2])
        elif m := re.match(r"(?:m?stream: one syndrome|wstream: one round) every (\d+) ns", line):
            cur["period_ns"] = int(m[1])
            k = re.search(r"-> (\d+) decoder", line)
            cur["decoders"] = int(k[1]) if k else 1
            k = re.search(r", (\d+) logical qubits each", line)
            cur["qubits"] = int(k[1]) if k else 1  # for each decoder
            cur["logical"] = cur["decoders"] * cur["qubits"]
            if k := re.search(r", (\d+) logical qubits in all", line):
                cur["qubits"], cur["logical"] = None, int(k[1])  # not the same for each
        elif m := re.match(r"scheduling: (\w+)", line):
            cur["sched"] = m[1]
        elif line.startswith("stagger: "):
            cur["stagger"] = True
        elif m := re.match(r"noise: qubit 0 has (\d+) times the errors", line):
            cur["noisy"] = int(m[1])
        elif m := re.match(r"stalls: (?:over )?(\d+) of more than \d+ us in (\d+\.\d+) s", line):
            cur.update(stalls=[], streamed_s=float(m[2]), listed=int(m[1]))
        elif cur["stalls"] is not None and (m := re.fullmatch(
                r"  at (\d+\.\d+) s: up to (\d+) us late, (\d+) windows?, over after (\d+) us",
                line)):
            cur["stalls"].append(dict(at_s=float(m[1]), late_us=int(m[2]), windows=int(m[3]),
                                      over_us=int(m[4])))
        elif m := re.fullmatch(r"  and more, with (\d+) windows", line):
            cur["stalls_left_out"] = int(m[1])
        elif m := re.match(r"(\w+): \d+ samples", line):
            summary = m[1]
        elif m := re.match(r"\s+(min|p50|p99|p99\.9|p99\.99|max)\s+~?\s*(\d+) ticks", line):
            cur["summaries"].setdefault(summary, {})[m[1]] = int(m[2])
        elif m := re.match(r"histogram (\S+): (\d+) samples, counter (\d+) Hz", line):
            hist = (m[1], int(m[2]))
            cur["freq"] = int(m[3])
            cur["hists"][m[1]] = []  # printed twice? the same run: keep one
        elif hist and line.startswith("end histogram"):
            label, samples = hist
            got = sum(c for *_, c in cur["hists"][label])
            if got != samples:
                sys.exit(f"{path}: the {label} histogram says {samples} samples but its "
                         f"buckets add up to {got}: lines are missing from the log")
            hist = None
        elif hist and re.fullmatch(r"\d+,\d+,\d+", line):
            cur["hists"][hist[0]].append(tuple(map(int, line.split(","))))
    if hist:
        sys.exit(f"{path}: the {hist[0]} histogram is cut short (no `end histogram`)")
    for i, r in enumerate(runs):
        before = text[starts[i - 1] if i else 0:starts[i]]
        after = text[starts[i]:starts[i + 1] if i + 1 < len(runs) else len(text)]
        if r["stalls"] is not None and len(r["stalls"]) != r.pop("listed"):
            sys.exit(f"{path}: lines are missing from the list of stalls")
        r["platform"], r["config"] = platform_of(before, after)
        if r["platform"] == "other" and i:  # several runs in one boot
            r["platform"], r["config"] = runs[i - 1]["platform"], runs[i - 1]["config"]
        r["label"] = label_of(r, before)
    return runs


def qubits_of(run):
    """How many logical qubits a sliding-window run had, in words."""
    k, n = run["decoders"] or 1, run["logical"]
    if n == k:
        return f"{k} logical qubit{'s' if k > 1 else ''}"
    return f"{n} logical qubits on {k} core{'s' if k > 1 else ''}"


def stalls_of(run):
    """How often something held up the decoders of a replay, in words."""
    n, more = len(run["stalls"]), "over " if run["stalls_left_out"] else ""
    if not n:
        return f"no stalls in {run['streamed_s'] / 60:.1f} minutes"
    return (f"{more}{n} stall{'s' if n > 1 else ''} in {run['streamed_s'] / 60:.1f} minutes, "
            f"the longest {max(s['late_us'] for s in run['stalls']) / 1000:.2f} ms")


def select(runs, metric):
    """Set each run's `buckets` and `summary` to those of `metric`."""
    for r in runs:
        if metric not in r["hists"]:
            have = ", ".join(r["hists"]) or "none"
            sys.exit(f"{r['file']}: a run has no {metric} histogram (it has: {have}). In "
                     f"krust, print it with `hist{'' if metric == 'decode' else ' ' + metric}` "
                     "after the run; for bench, add --dump")
        r["buckets"] = r["hists"][metric]
        r["summary"] = r["summaries"].get(metric, {})
    return runs


def micros(run):
    """(time in us, count) per bucket. The slowest decode is recorded exactly,
    so it replaces its bucket's midpoint when that bucket holds only it."""
    import numpy as np

    tpu = run["freq"] / 1e6
    v = np.array([(lo + hi) / 2 / tpu for lo, hi, _ in run["buckets"]])
    c = np.array([c for _, _, c in run["buckets"]])
    if c[-1] == 1 and "max" in run["summary"]:
        v[-1] = run["summary"]["max"] / tpu
    return v, c


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("logs", nargs="+", metavar="[LABEL=]FILE")
    ap.add_argument("--metric", choices=METRICS, default="decode",
                    help="which of a streaming run's histograms to plot (default: decode)")
    ap.add_argument("-o", "--out", required=True, help="output image (.png, .pdf, .svg)")
    ap.add_argument("--xmax", type=int, default=110, help="histogram x range, us")
    ap.add_argument("--note", help="setup text under the figure (default: describes the "
                    "platforms plotted)")
    a = ap.parse_args()

    runs = []
    for arg in a.logs:
        label, _, path = arg.rpartition("=")
        got = parse(path)
        if not got:
            sys.exit(f"{path}: no runs found")
        for r in got:
            r["label"] = label or r["label"]
        runs += got
    select(runs, a.metric)
    if a.metric == "decode" and any("latency" in r["hists"] for r in runs):
        print("note: these are streaming runs, and this plots only their decode times; "
              "for the whole delay use --metric latency", file=sys.stderr)
    name = METRICS[a.metric]
    unit = ("windows" if all(r["window"] for r in runs) else
            "decodes" if a.metric == "decode" else "shots")

    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    import numpy as np

    groups = {}
    for r in runs:
        groups.setdefault(r["label"], []).append(r)
    keys = {(r["code"], r["d"], r["p"], r["n"], r["warmup"], r["period_ns"],
             r["decoders"], r["logical"], r["window"]) for r in runs}
    if len(keys) != 1:
        print("warning: the runs are not all the same experiment:", keys, file=sys.stderr)
    # runs with the same seed decoded the same shots (bench/batch.py gives each
    # boot its own), so they must agree
    seeds = sorted({r["seed"] for r in runs})
    if any({r["seed"] for r in rs} != set(seeds) for rs in groups.values()):
        print("warning: the platforms were not all run with the same seeds", file=sys.stderr)
    fails = sorted({(r["seed"], r.get("fails")) for r in runs})
    if len(fails) != len(seeds):
        print("warning: the runs disagree on logical failures (seed, count):", fails,
              file=sys.stderr)
    r0 = runs[0]

    plt.rcParams.update({"font.family": "sans-serif", "font.size": 10.5,
                         "axes.edgecolor": "#b3b3b3", "axes.labelcolor": "#191919",
                         "xtick.color": "#666666", "ytick.color": "#666666",
                         "text.color": "#191919", "axes.linewidth": 0.8})
    colors = ["#257de0", "#f47230", "#1baf7a", "#a35bd6", "#ee7fac", "#008a17"]
    if len(groups) > len(colors):
        sys.exit(f"too many platforms to plot ({len(groups)}; at most {len(colors)})")
    ink2, grid = "#666666", "#e6e6e6"
    styles = ["-", (0, (5, 2)), (0, (1.5, 1.5)), (0, (6, 2, 1, 2))]

    fig, (a1, a2) = plt.subplots(1, 2, figsize=(12.5, 6.0), gridspec_kw={"width_ratios": [1.15, 1]})
    fig.subplots_adjust(left=0.065, right=0.975, top=0.775, bottom=0.255, wspace=0.2)

    # left: histogram per platform, 1 us bins, averaged over its runs, so
    # platforms with different numbers of runs are on the same scale
    edges = np.arange(a.xmax + 2) - 0.5
    max_runs = max(len(rs) for rs in groups.values())
    over = []
    for i, (label, rs) in enumerate(groups.items()):
        h = np.zeros(a.xmax + 1)
        for r in rs:
            v, c = micros(r)
            for x, k in zip(v, c):
                if round(x) <= a.xmax:
                    h[int(round(x))] += k
                else:
                    over += [(label, x)] * int(k)
        h /= len(rs)
        a1.stairs(h, edges, color=colors[i], lw=2, baseline=None, zorder=3 - i,
                  label=f"{label}" if len(rs) == 1 else f"{label}, {len(rs)} runs")
    a1.set_yscale("log")
    a1.set_ylim(0.6 / max_runs, None)
    a1.set_xlim(0, a.xmax)
    a1.set_xlabel(f"{name} (µs)")
    a1.set_ylabel(f"{unit} per 1 µs bin, per run (log scale)")
    a1.set_title("Histogram: average run, per platform", loc="left", fontsize=12,
                 fontweight="bold", pad=10)
    a1.grid(axis="y", color=grid, lw=0.8)
    a1.set_axisbelow(True)
    for s in ("top", "right"):
        a1.spines[s].set_visible(False)
    a1.legend(frameon=False, loc="upper right", fontsize=10.5)
    if over:
        xs = sorted(x for _, x in over)
        names = sorted({l.split(" (")[0] for l, _ in over})
        shown = ", ".join(f"{x:.0f}" for x in xs[:4]) + (", …" if len(xs) > 4 else "")
        a1.annotate(f"+{len(xs)} {unit} off the axis ({' / '.join(names)}):\n~{shown} µs  →",
                    xy=(a.xmax, 1), xytext=(a.xmax - 2, 2.2), ha="right", va="bottom",
                    fontsize=9.5, color=ink2,
                    bbox=dict(fc="white", ec="none", alpha=0.85, pad=2) if a.metric != "decode" else None)

    # right: survival function, every run
    vmin, vmax = np.inf, 0
    for i, (label, rs) in enumerate(groups.items()):
        short = label.split(" (")[0]
        for j, r in enumerate(rs):
            v, c = micros(r)
            n = c.sum()
            surv = (n - np.cumsum(c)) / n
            xs = np.concatenate([[0], v])
            ys = np.concatenate([[1], surv])
            keep = ys > 0
            xs = np.concatenate([xs[keep], [v[-1]]])
            ys = np.concatenate([ys[keep], [1 / n]])
            a2.step(xs, ys, where="post", color=colors[i], lw=2 if j == 0 else 1.6,
                    ls=styles[j % len(styles)], label=f"{short}, run {j + 1}")
            a2.plot([v[-1]], [1 / n], "o", ms=5, color=colors[i])
            vmin, vmax = min(vmin, v[0]), max(vmax, v[-1])
    nmax = max(sum(c for *_, c in r["buckets"]) for r in runs)
    a2.set_xscale("log")
    a2.set_yscale("log")
    xt = [x for x in [0.1, 0.2, 0.5] if vmin < 1 and x > vmin / 2.5]
    xt += [x for x in [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000] if x <= vmax * 1.6]
    a2.set_xlim(min(xt), max(vmax * 1.5, xt[-1]))
    if len(xt) > 12:  # too many to label: powers of ten will do
        xt = [x for x in xt if x in (0.1, 1, 10, 100, 1000)]
    a2.set_ylim(0.5 / nmax, 1.5)
    a2.set_xticks(xt)
    a2.set_xticklabels([str(x) for x in xt])
    ticks = [10.0 ** -k for k in range(0, int(np.ceil(np.log10(nmax))) + 1)]
    a2.set_yticks(ticks)
    a2.set_yticklabels(["1", "0.1", "0.01"] + [f"10$^{{-{k}}}$" for k in range(3, len(ticks))])
    a2.minorticks_off()
    for y, t in [(1e-3, "p99.9"), (1e-4, "p99.99")]:
        if y >= 1 / nmax:
            a2.axhline(y, color="#cccccc", lw=0.8, zorder=0)
            a2.text(a2.get_xlim()[0] * 1.07, y * 1.15, t, fontsize=9, color=ink2, va="bottom")
    a2.set_xlabel(f"{name} t (µs)")
    a2.set_ylabel(f"fraction of {unit} slower than t")
    a2.set_title("Tail: every run", loc="left", fontsize=12, fontweight="bold", pad=10)
    a2.grid(axis="x", color=grid, lw=0.8)
    a2.set_axisbelow(True)
    for s in ("top", "right"):
        a2.spines[s].set_visible(False)
    a2.legend(frameon=False, loc="upper right", fontsize=9.5, handlelength=2.6)

    code = ("Rotated surface code" if r0["code"].startswith("rotated") else
            r0["code"] if r0["d"] is None else  # a DEM's file name
            r0["code"].capitalize())
    per = sorted({len(rs) for rs in groups.values()})
    per = f"{per[0]} run{'s' if per[0] > 1 else ''}" if len(per) == 1 else "runs"
    fig.text(0.065, 0.962, " vs ".join(l.split(" (")[0] for l in groups) + f": {name}, same input",
             fontsize=14.5, fontweight="bold")
    what = (code if r0["d"] is None
            else f"{code} d = {r0['d']}, code-capacity noise p = {r0['p'] / 1e4:g}%")
    if r0["window"]:
        what += ", windows of {} + {} rounds".format(*r0["window"])
        if r0["period_ns"] is not None:
            what += f", a round every {r0['period_ns'] / 1000:g} µs, {qubits_of(r0)}"
    elif r0["period_ns"] is not None:
        k = r0["decoders"]
        what += f", one every {r0['period_ns'] / 1000:g} µs, {k} decoder core{'s' if k > 1 else ''}"
    same = (f"{fails[0][1]} logical failures in every run" if len(seeds) == 1
            else "The same logical failures on every platform, seed by seed")
    fig.text(0.065, 0.93,
             f"{what}, seed{'s' if len(seeds) > 1 else ''} {', '.join(map(str, seeds))}  ·  "
             f"{per} × {r0['n']:,} {'shots' if r0['window'] else unit} per platform\n"
             f"{same}  ·  {r0['warmup']:,} untimed warm-up "
             f"{'shots' if r0['window'] else 'decodes'} before each run",
             fontsize=10.5, color=ink2, va="top", linespacing=1.45)
    note = a.note if a.note is not None else default_note(
        {r["platform"] for r in runs}, {r["freq"] for r in runs})
    fig.text(0.065, 0.025, note, fontsize=9.2, color=ink2, linespacing=1.5)
    fig.savefig(a.out, dpi=150, facecolor="white")
    print("wrote", a.out)


if __name__ == "__main__":
    main()
