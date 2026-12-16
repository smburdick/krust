#!/usr/bin/env python3
"""Plot decode-time histograms and tails from krust and Linux bench logs.

Each log holds one or more runs: the header line `<code> d=.. p=.. ppm n=..
seed=.. warmup=..`, the summary, and the histogram block that `hist` (krust)
or `--dump` (bench, FreeRTOS, NuttX) prints. Logs containing "ran on core" are
krust's; logs containing "bench: config:" are Linux's (labelled tuned if it
ran SCHED_FIFO); logs containing "freertos: config:" are FreeRTOS's
(bench/freertos/run.sh) and logs containing "qecbench: config:" are NuttX's
(bench/nuttx/run.sh), both labelled by mode.

    python3 bench/plot.py results/krust.txt results/tuned-sparse*.txt \\
        -o results/d13_sparse_decode_latency.png

Left panel: histogram of every decode per platform, 1 us bins, log counts.
Right panel: the tail of every run (fraction of decodes slower than t).
Needs matplotlib and numpy (pip3 install matplotlib numpy).
"""
import argparse
import re
import sys

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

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


def default_note(platforms):
    """The setup text: the QEMU line, then a line per platform shown."""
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

HEADER = re.compile(r"(\w[\w ]*?) d=(\d+) p=(\d+) ppm n=(\d+) seed=(\d+)(?: warmup=(\d+))?")


def parse(path):
    """Runs in a log: header fields, failures, summary (ticks), buckets."""
    runs, cur, inhist, freq = [], None, False, None
    text = open(path, errors="replace").read()
    platform = ("krust" if "ran on core" in text
                else "freertos" if "freertos: config:" in text
                else "nuttx" if "qecbench: config:" in text
                else "linux" if "bench: config:" in text else "other")
    config = (re.search(r"(?:bench|freertos): config: (.*)", text) or [None, ""])[1].strip()
    label = (freertos_label(config) if platform == "freertos"
             else nuttx_label(config, text) if platform == "nuttx" else None)
    for line in text.splitlines():
        line = line.rstrip("\r")
        m = HEADER.match(line)
        if m:
            cur = dict(code=m[1], d=int(m[2]), p=int(m[3]), n=int(m[4]), seed=int(m[5]),
                       warmup=int(m[6]) if m[6] else 0, buckets=[], summary={},
                       platform=platform, config=config, label=label, file=path)
            runs.append(cur)
            continue
        if cur is None:
            continue
        m = re.match(r"logical failures: (\d+)", line)
        if m:
            cur["fails"] = int(m[1])
        m = re.match(r"\s+(min|p50|p99|p99\.9|p99\.99|max)\s+~?\s*(\d+) ticks", line)
        if m:
            cur["summary"][m[1]] = int(m[2])
        m = re.match(r"histogram \S+: \d+ samples, counter (\d+) Hz", line)
        if m:
            inhist, freq = True, int(m[1])
            cur["freq"] = freq
            continue
        if line.startswith("end histogram"):
            inhist = False
            continue
        if inhist and re.fullmatch(r"\d+,\d+,\d+", line):
            cur["buckets"].append(tuple(map(int, line.split(","))))
    for r in runs:
        if not r["buckets"]:
            sys.exit(f"{path}: a run has no histogram dump (use `hist` in krust or --dump in bench)")
    return runs


def micros(run):
    """(time in us, count) per bucket. The slowest decode is recorded exactly,
    so it replaces its bucket's midpoint when that bucket holds only it."""
    tpu = run["freq"] / 1e6
    v = np.array([(lo + hi) / 2 / tpu for lo, hi, _ in run["buckets"]])
    c = np.array([c for _, _, c in run["buckets"]])
    if c[-1] == 1 and "max" in run["summary"]:
        v[-1] = run["summary"]["max"] / tpu
    return v, c


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("logs", nargs="+")
    ap.add_argument("-o", "--out", required=True, help="output image (.png, .pdf, .svg)")
    ap.add_argument("--xmax", type=int, default=110, help="histogram x range, us")
    ap.add_argument("--note", help="setup text under the figure (default: describes the "
                    "platforms plotted)")
    a = ap.parse_args()

    runs = [r for p in a.logs for r in parse(p)]
    groups = {}
    for r in runs:
        if r["platform"] == "krust":
            label = "krust (core 1, interrupts masked)"
        elif r["platform"] in ("freertos", "nuttx"):
            label = r["label"]
        elif r["platform"] == "linux":
            label = ("tuned Linux (isolated CPU 1)" if "fifo" in r["config"]
                     else f"Linux ({r['config']})")
        else:
            label = r["file"]
        groups.setdefault(label, []).append(r)
    keys = {(r["code"], r["d"], r["p"], r["n"], r["seed"], r["warmup"]) for r in runs}
    if len(keys) != 1:
        print("warning: the runs are not all the same experiment:", keys, file=sys.stderr)
    fails = sorted({r.get("fails") for r in runs})
    if len(fails) != 1:
        print("warning: the runs disagree on logical failures:", fails, file=sys.stderr)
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
    a1.set_xlabel("decode time (µs)")
    a1.set_ylabel("decodes per 1 µs bin, per run (log scale)")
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
        a1.annotate(f"+{len(xs)} decodes off the axis ({' / '.join(names)}):\n~{shown} µs  →",
                    xy=(a.xmax, 1), xytext=(a.xmax - 2, 2.2), ha="right", va="bottom",
                    fontsize=9.5, color=ink2)

    # right: survival function, every run
    vmax = 0
    for i, (label, rs) in enumerate(groups.items()):
        name = label.split(" (")[0]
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
                    ls=styles[j % len(styles)], label=f"{name}, run {j + 1}")
            a2.plot([v[-1]], [1 / n], "o", ms=5, color=colors[i])
            vmax = max(vmax, v[-1])
    nmax = max(sum(c for *_, c in r["buckets"]) for r in runs)
    a2.set_xscale("log")
    a2.set_yscale("log")
    xt = [x for x in [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000] if x <= vmax * 1.6]
    a2.set_xlim(min(xt), max(vmax * 1.5, xt[-1]))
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
            a2.text(min(xt) * 1.07, y * 1.15, t, fontsize=9, color=ink2, va="bottom")
    a2.set_xlabel("decode time t (µs)")
    a2.set_ylabel("fraction of decodes slower than t")
    a2.set_title("Tail: every run", loc="left", fontsize=12, fontweight="bold", pad=10)
    a2.grid(axis="x", color=grid, lw=0.8)
    a2.set_axisbelow(True)
    for s in ("top", "right"):
        a2.spines[s].set_visible(False)
    a2.legend(frameon=False, loc="upper right", fontsize=9.5, handlelength=2.6)

    code = "Rotated surface code" if r0["code"].startswith("rotated") else r0["code"].capitalize()
    per = sorted({len(rs) for rs in groups.values()})
    per = f"{per[0]} run{'s' if per[0] > 1 else ''}" if len(per) == 1 else "runs"
    fig.text(0.065, 0.962, " vs ".join(l.split(" (")[0] for l in groups) + ": decode time, same input",
             fontsize=14.5, fontweight="bold")
    fig.text(0.065, 0.93,
             f"{code} d = {r0['d']}, code-capacity noise p = {r0['p'] / 1e4:g}%, seed {r0['seed']}  ·  "
             f"{per} × {r0['n']:,} decodes per platform\n"
             f"{fails[0]} logical failures in every run  ·  {r0['warmup']:,} untimed warm-up decodes before each run",
             fontsize=10.5, color=ink2, va="top", linespacing=1.45)
    note = a.note if a.note is not None else default_note({r["platform"] for r in runs})
    fig.text(0.065, 0.025, note, fontsize=9.2, color=ink2, linespacing=1.5)
    fig.savefig(a.out, dpi=150, facecolor="white")
    print("wrote", a.out)


if __name__ == "__main__":
    main()
