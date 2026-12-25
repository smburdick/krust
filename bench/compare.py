#!/usr/bin/env python3
"""Compare the systems in a batch: figures from bench/batch.py's logs.

    python3 bench/compare.py results/pi4/linux-quick
    python3 bench/compare.py results/pi4/linux-quick --systems krust,tuned,quiet

Writes these into the batch's directory (or --out DIR):

    overview.png        the median, p99, p99.99 and slowest sample of every
                        system, at every period: which settings helped? Without
                        the periods that some system couldn't keep up with.
    latency-1000ns.png  one for each period. Left, a histogram per system, one
                        above the other on the same time axis. Right, the tail:
                        the fraction of samples slower than t.

Both time axes are logarithmic, so that a slowest sample of a millisecond fits
next to a median of a microsecond. Several boots of a system are added up in the
histogram, and are a line each in the tail and a dot each in the overview: how
far apart they lie is how much a difference between two systems must exceed to
mean anything.

--metric ontime, decode or decoded plots those instead (see bench/plot.py). A percentile
is left out where fewer than 10 samples are slower: that would be chance.

Needs matplotlib and numpy (pip3 install matplotlib numpy).
"""
import argparse
import glob
import os
import sys

import plot  # bench/plot.py: reads the logs
from batch import percentile

INK, GREY, GRID = "#191919", "#666666", "#e6e6e6"
# A system looks the same in every figure: colour, line and marker. The kernels
# of our own share the colour of the setup they repeat, with a dashed line.
STYLE = {
    "krust": ("#257de0", "-", "o"),
    "stock": ("#7a7a7a", "-", "X"),
    "isolated": ("#7a7a7a", "--", "P"),
    "tuned": ("#e8590c", "-", "s"),
    "quiet": ("#009e73", "-", "^"),
    "bare": ("#7b3fb5", "-", "D"),
    "rt": ("#d0468c", "-", "v"),
    "nohz-off": ("#e8590c", "--", "s"),
    "nohz": ("#8a6d00", "-", "<"),
    "nohz-bare": ("#7b3fb5", "--", "D"),
    "nohz-contig": ("#8a6d00", "--", "<"),
    "nohz-work": ("#8a6d00", ":", "<"),
    "nohz-rt": ("#d0468c", "--", ">"),
}
QUANTILES = [("p50", 0.5), ("p99", 0.99), ("p99.99", 0.9999)]


def load(directory, metric, systems):
    """{period: {system: [runs, by boot]}}, systems in plot.SYSTEMS's order."""
    periods, experiments = {}, set()
    for path in sorted(glob.glob(os.path.join(directory, "*-boot*.txt"))):
        for r in plot.select(plot.parse(path), metric):
            if r["system"] not in STYLE:
                sys.exit(f"{path}: not a log of bench/batch.py (no `# system:` line)")
            if not systems or r["system"] in systems:
                experiments.add((r["code"], r["d"], r["p"], r["n"], r["decoders"],
                                 r["logical"], r["window"]))
                periods.setdefault(r["period_ns"], {}).setdefault(r["system"], []).append(r)
    if not periods:
        sys.exit(f"{directory}: no finished runs" + (" of those systems" if systems else ""))
    if len(experiments) > 1:
        sys.exit(f"{directory} holds more than one experiment, which can't share a figure: "
                 f"{sorted(experiments, key=str)}")
    return {t: {s: periods[t][s] for s in plot.SYSTEMS if s in periods[t]}
            for t in sorted(periods, reverse=True)}


def describe(run, systems, metric):
    """What was run, for under the figure."""
    boots = sorted({len(rs) for rs in systems})
    boots = f"{boots[0]}" if len(boots) == 1 else f"{boots[0]} to {boots[-1]}"
    many = "" if boots == "1" else "s"
    k = run["decoders"] or 1
    if run["window"]:
        what = (f"{run['code']}, windows of {run['window'][0]} + {run['window'][1]} rounds, "
                f"{plot.qubits_of(run)}")
        means = {"latency": "from when a window's last round is due until its correction is "
                            "committed", "decode": "of decoding a window",
                 "ontime": "from when a window's last round is due until its correction would "
                           "be committed, had every round been sent when it was due",
                 "reaction": "from when an urgent shot's last round is due until its last "
                             "correction would be committed, had every round been sent when it "
                             "was due",
                 "excess": "that a window took beyond the shortest it had taken before, as the "
                           "same shots were streamed over and over"}
    else:
        what = (f"{run['code']}, d = {run['d']}, p = {run['p'] / 1e4:g}%, "
                f"{k} decoder core{'s' if k > 1 else ''}")
        means = {"latency": "from when a syndrome is due until its correction is available, in "
                            "order", "decode": "of decoding a syndrome",
                 "decoded": "from when a syndrome is due until it's decoded"}
    return (f"Raspberry Pi 4. {what}, {run['n']:,} shots per run, {boots} boot{many} per system. "
            f"Time {means[metric]}.")


def ticks_us(low, high):
    """Round numbers for a logarithmic time axis: 1, 2, 5, 10, ... or, when
    that is too many, only the powers of ten."""
    fine = [m * 10.0 ** e for e in range(-2, 7) for m in (1, 2, 5)]
    fine = [t for t in fine if low <= t <= high]
    return fine if len(fine) <= 9 else [t for t in fine if f"{t:e}"[0] == "1"]


def time_axis(ax, low, high, label):
    ax.set_xscale("log")
    ax.set_xlim(low, high)
    ax.minorticks_off()
    at = ticks_us(low, high)
    ax.set_xticks(at, [f"{t:g}" if t < 1000 else f"{t / 1000:g}k" for t in at])
    ax.grid(axis="x", color=GRID, lw=0.6)
    ax.set_axisbelow(True)
    if label:
        ax.set_xlabel(label)


def bounds(systems):
    """Of the time axis: all the samples of all the runs, and a margin."""
    ends = [t for rs in systems.values() for r in rs for t in plot.micros(r)[0][[0, -1]]]
    return min(ends) / 1.25, max(ends) * 1.35


def overloaded(systems):
    """The names of the systems whose decoders couldn't keep up: nearly every
    window waited for the one before it, so the queue only grew, and the
    latency says how long the run was."""
    return [s for s, rs in systems.items() if any((r["waited"] or 0) > 0.95 for r in rs)]


def footnote(fig, text, width=118):
    import textwrap
    fig.text(0.01, 0.01, "\n".join(textwrap.wrap(text, width)), fontsize=7, color=GREY,
             va="bottom", linespacing=1.4)


def draw_period(period, systems, metric, out):
    """Histograms on the left, tails on the right."""
    import matplotlib.pyplot as plt
    import numpy as np

    first = next(iter(systems.values()))[0]
    unit = "windows" if first["window"] else "decodes" if metric == "decode" else "shots"
    name = plot.METRICS[metric].capitalize()
    low, high = bounds(systems)
    rows = 1 if len(systems) <= 5 else 2  # of the legend
    height = max(3.4, 0.66 * len(systems) + 1.3 + 0.18 * rows)
    fig = plt.figure(figsize=(7.16, height))
    grid = fig.add_gridspec(len(systems), 2, width_ratios=[1.12, 1], wspace=0.24, hspace=0.12,
                            left=0.085, right=0.985, top=1 - 0.52 / height,
                            bottom=(0.93 + 0.18 * rows) / height)

    # Bins 5% wide, from the axis's start to its end. Each of the log's buckets
    # goes into the bin its middle falls in.
    edges = low * 1.05 ** np.arange(np.ceil(np.log(high / low) / np.log(1.05)) + 1)
    counts = {s: sum(np.histogram(plot.micros(r)[0], edges, weights=plot.micros(r)[1])[0]
                     for r in rs) for s, rs in systems.items()}
    top = max(c.max() for c in counts.values())
    krust_max = max((plot.micros(r)[0][-1] for r in systems.get("krust", [])), default=None)
    for i, (s, rs) in enumerate(systems.items()):
        ax = fig.add_subplot(grid[i, 0])
        colour = STYLE[s][0]
        # a logarithmic axis has no zero: the bars stand on half a sample
        ax.stairs(np.maximum(counts[s], 0.5), edges, baseline=0.5, fill=True, color=colour)
        if "krust" in systems and s != "krust":
            ax.axvline(krust_max, color=INK, lw=0.8, ls=(0, (4, 3)), zorder=1)
        ax.set_yscale("log")
        ax.set_ylim(0.5, top * 3)
        last = i == len(systems) - 1
        time_axis(ax, low, high, f"{name} (µs)" if last else None)
        if not last:
            ax.tick_params(labelbottom=False)
        decades = range(0, int(np.log10(top)) + 1, 2)
        ax.set_yticks([10.0 ** k for k in decades], ["1", "100", "10k", "1M", "100M"][:len(decades)])
        ax.minorticks_off()
        ax.text(0.985, 0.93, plot.SYSTEMS[s], transform=ax.transAxes, ha="right", va="top",
                fontsize=8, color=INK, bbox=dict(fc="white", ec="none", pad=1.2))
        if i == 0:
            ax.set_title(f"Histograms: {unit} per bin", fontsize=9, loc="left")

    ax = fig.add_subplot(grid[:, 1])
    least = 1.0
    for s, rs in systems.items():
        colour, line, marker = STYLE[s]
        for j, r in enumerate(rs):
            t, c = plot.micros(r)
            n = c.sum()
            slower = np.concatenate([[1], (n - np.cumsum(c)) / n])[:-1]
            # the step at the slowest sample would go to 0, which isn't on the axis
            ax.step(np.concatenate([[low], t]), np.concatenate([slower, slower[-1:]]),
                    where="post", color=colour, ls=line, lw=1.4 if len(rs) == 1 else 0.9,
                    zorder=4 if s == "krust" else 3)
            ax.plot(t[-1], slower[-1], marker, color=colour, ms=5, mec="white", mew=0.6,
                    zorder=5, clip_on=False, label=plot.SYSTEMS[s] if j == 0 else None)
            least = min(least, slower[-1])
    ax.set_yscale("log")
    ax.set_ylim(least / 2.5, 1.6)
    powers = range(0, int(-np.log10(least)) + 1)
    ax.set_yticks([10.0 ** -k for k in powers],
                  ["1", "0.1", "0.01"][:len(powers)] + [f"$10^{{-{k}}}$" for k in powers if k > 2])
    ax.grid(axis="y", color=GRID, lw=0.6)
    time_axis(ax, low, high, f"{name}, t (µs)")
    ax.set_title(f"Tail: fraction of {unit} slower than t", fontsize=9, loc="left")
    every = "round" if first["window"] else "syndrome"
    late = overloaded(systems)
    late = "" if not late else (
        ": too fast to keep up with" if len(late) == len(systems) else
        f": too fast for {' and '.join(plot.SYSTEMS[s] for s in late)}")
    fig.text(0.01, 1 - 0.07 / height, f"{name}, with a {every} every {period / 1000:g} µs{late}",
             fontsize=10, va="top")
    fig.legend(*ax.get_legend_handles_labels(), loc="lower center", fontsize=8, frameon=False,
               ncols=5 if rows == 1 else (len(systems) + 1) // 2, columnspacing=1.4, handletextpad=0.2,
               bbox_to_anchor=(0.5, 0.3 / height))
    footnote(fig, describe(first, systems.values(), metric)
             + (" Dashed line: krust's slowest sample." if krust_max and len(systems) > 1 else ""))
    fig.savefig(out)
    plt.close(fig)
    return fig


def draw_overview(periods, metric, out):
    """A row per system, a panel per period, and in it the percentiles."""
    import matplotlib.pyplot as plt

    # An overloaded period would need an axis a thousand times as long
    late = [t for t in periods if overloaded(periods[t])]
    if len(late) < len(periods):
        periods = {t: systems for t, systems in periods.items() if t not in late}
    else:
        late = []
    order = [s for s in plot.SYSTEMS if any(s in systems for systems in periods.values())]
    first = next(iter(next(iter(periods.values())).values()))[0]
    height = max(2.5, 0.34 * len(order) + 1.65)
    fig, axes = plt.subplots(1, len(periods), figsize=(7.16, height), sharey=True, squeeze=False)
    fig.subplots_adjust(left=0.19, right=0.985, top=1 - 0.6 / height, bottom=1.08 / height,
                        wspace=0.07)
    every = "a round" if first["window"] else "a syndrome"
    looks = {"p50": ("|", 9), "p99": ("o", 4), "p99.99": ("D", 4.5), "slowest": ("x", 5)}
    all_runs = [bounds(systems) for systems in periods.values()]
    low, high = min(l for l, _ in all_runs), max(h for _, h in all_runs)
    for ax, (period, systems) in zip(axes[0], periods.items()):
        for s, rs in systems.items():
            y, colour = order.index(s), STYLE[s][0]
            for j, r in enumerate(rs):
                at = {q: percentile(r, metric, f) for q, f in QUANTILES}
                at["slowest"] = r["summary"]["max"] / r["freq"] * 1e6
                at = {q: t for q, t in at.items() if t is not None}
                # boots of one system side by side, within its row
                row = y + (0 if len(rs) == 1 else 0.5 * (j / (len(rs) - 1) - 0.5))
                ax.plot([min(at.values()), max(at.values())], [row, row], color=colour, lw=0.9,
                        alpha=0.45, zorder=2)
                for q, t in at.items():
                    marker, size = looks[q]
                    ax.plot(t, row, marker, color=colour, ms=size if len(rs) == 1 else size * 0.75,
                            mew=1.5 if marker in "|x" else 0.5,
                            mec=colour if marker in "|x" else "white", zorder=3)
        time_axis(ax, low, high, f"{plot.METRICS[metric].capitalize()} (µs)")
        ax.set_title(f"{every} every {period / 1000:g} µs", fontsize=9, loc="left")
        ax.tick_params(axis="y", length=0)
    axes[0][0].set_yticks(range(len(order)), [plot.SYSTEMS[s] for s in order])
    axes[0][0].set_ylim(len(order) - 0.45, -0.55)
    fig.text(0.01, 1 - 0.07 / height, f"{plot.METRICS[metric].capitalize()} of each system",
             fontsize=10, va="top")
    keys = [plt.Line2D([], [], ls="", marker=m, color=GREY, ms=size, mew=1.5 if m in "|x" else 0.5,
                       label=q if q != "p50" else "median (p50)") for q, (m, size) in looks.items()]
    fig.legend(handles=keys, loc="lower center", fontsize=8, frameon=False, ncols=4,
               bbox_to_anchor=(0.5, 0.3 / height), handletextpad=0.2)
    note = "".join(f" Left out: {every} every {t / 1000:g} µs, too fast to keep up with."
                   for t in late)
    footnote(fig, describe(first, [rs for systems in periods.values() for rs in systems.values()],
                           metric) + note)
    fig.savefig(out)
    plt.close(fig)
    return fig


def pyplot():
    """matplotlib, set up for these figures."""
    try:
        import matplotlib
    except ImportError:
        sys.exit("this needs matplotlib and numpy: pip3 install matplotlib numpy")
    matplotlib.use("Agg")
    matplotlib.rcParams.update({
        "font.size": 8, "axes.titlesize": 9, "axes.labelsize": 8, "axes.linewidth": 0.7,
        "axes.edgecolor": "#999999", "axes.labelcolor": INK, "axes.titlecolor": INK,
        "text.color": INK, "xtick.color": GREY, "ytick.color": GREY, "xtick.labelcolor": INK,
        "ytick.labelcolor": INK, "axes.spines.top": False, "axes.spines.right": False,
        "savefig.dpi": 300, "savefig.facecolor": "white", "pdf.fonttype": 42})
    import matplotlib.pyplot
    return matplotlib.pyplot


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dir", help="a results directory of bench/batch.py")
    ap.add_argument("--systems", type=lambda text: text.split(","),
                    help="only these, such as krust,tuned (default: all there are)")
    ap.add_argument("--metric", choices=plot.METRICS, default="latency")
    ap.add_argument("--out", metavar="DIR", help="where to write the figures (default: dir)")
    ap.add_argument("--format", choices=["png", "pdf", "svg"], default="png")
    a = ap.parse_args()
    if bad := set(a.systems or []) - set(STYLE):
        ap.error(f"{sorted(bad)[0]} is not one of {', '.join(STYLE)}")
    periods = load(a.dir, a.metric, a.systems)

    pyplot()
    out = a.out or a.dir
    os.makedirs(out, exist_ok=True)
    prefix = "" if a.metric == "latency" else a.metric + "-"
    path = os.path.join(out, f"{prefix}overview.{a.format}")
    draw_overview(periods, a.metric, path)
    print("wrote", path)
    for period, systems in periods.items():
        path = os.path.join(out, f"{a.metric}-{period}ns.{a.format}")
        draw_period(period, systems, a.metric, path)
        print("wrote", path)


if __name__ == "__main__":
    main()
