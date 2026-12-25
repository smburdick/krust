#!/usr/bin/env python3
"""Compare ways to share decoder cores between logical qubits: pinned, shared, urgent.

    for s in pinned shared urgent; do
        python3 bench/batch.py run results/pi4/pool/$s --sched $s --systems krust,nohz-bare \\
            --decoders 3 --qubits 2 --dem d7r48.dem --window 7,7 --periods 2575,1815
    done
    python3 bench/sharing.py results/pi4/pool/*

Each directory is a batch of bench/batch.py that was built with --sched. Give as many as
you like, also with different numbers of qubits, or with --noisy or --stagger: runs are
sorted by what their logs say they are. Prints a table, and writes into --out (default:
the directory that holds the first batch)

    sharing-6-qubits.png
                        one for each number of qubits. A column for each period. Above,
                        the tail of all windows. Below, that of the last window of every
                        urgent shot: how long a gate that needs the result has to wait.
    qubits.png          with more than one number of qubits: how the tail grows as three
                        cores get more to do.

A curve adds up all boots of a system, and the band around it goes from the lowest to the
highest of them. Two curves whose bands overlap are not shown to differ.

--metric latency also counts how late the rounds were sent, which on Linux is the fault
of the program that plays the hardware, not of a decoder. The default, ontime, doesn't.

Needs matplotlib and numpy (pip3 install matplotlib numpy) for the figures.
"""
import argparse
import glob
import math
import os
import statistics
import sys
import textwrap

import compare  # bench/compare.py: the look of the figures
import plot  # bench/plot.py: reads the logs
from batch import SYSTEMS, percentile, stall_table

# Colour, marker and line width of each. Where nothing is urgent, shared and urgent are
# the same: the thinner line lets the one beneath it show.
SCHEDS = {"pinned": ("#e8590c", "s", 1.3), "shared": ("#257de0", "o", 2.3),
          "urgent": ("#009e73", "^", 1.0)}
MEANS = {"pinned": "pinned: every qubit stays on one core",
         "shared": "shared: any free core, the oldest window first",
         "urgent": "urgent: the same, but urgent shots first"}
LINES = ["-", (0, (4, 1.6)), (0, (1.2, 1.2)), (0, (5, 1.5, 1, 1.5))]  # a system each
QUANTILES = [("p50", 0.5), ("p99", 0.99), ("p99.9", 0.999), ("p99.99", 0.9999)]


def load(directories, metric):
    """{situation: {(system, sched): [runs, by boot]}}. A situation is (logical qubits,
    staggered, period in ns, times the noise of qubit 0)."""
    groups, experiments = {}, set()
    for directory in directories:
        paths = sorted(glob.glob(os.path.join(directory, "*-boot*.txt")))
        if not paths:
            sys.exit(f"{directory}: no finished runs")
        for path in paths:
            for r in plot.select(plot.parse(path), metric):
                if not r["sched"] or r["system"] not in SYSTEMS:
                    sys.exit(f"{path}: not a run of `bench/batch.py run --sched ...`")
                experiments.add((r["code"], r["window"], r["decoders"], r["stalls"] is not None))
                situation = r["logical"], r["stagger"], r["period_ns"], r["noisy"]
                who = r["system"], r["sched"]
                groups.setdefault(situation, {}).setdefault(who, []).append(r)
    if len(experiments) > 1:
        sys.exit("these are different experiments, which can't be compared: "
                 f"{sorted(experiments, key=str)}")
    for situation, sides in groups.items():
        # A boot has its own seed, so the same boots decoded the same shots.
        answers = {}
        for who, runs in sides.items():
            for r in runs:
                first = answers.setdefault((r["seed"], r["n"]), (r["fails"], who))
                if first[0] != r["fails"]:
                    sys.exit(f"{' '.join(who)} counted {r['fails']} logical failures, but "
                             f"{' '.join(first[1])} {first[0]} on the same shots: one of them "
                             "decoded wrongly")
    order = {(s, k): (i, j) for i, s in enumerate(SYSTEMS) for j, k in enumerate(SCHEDS)}
    return {key: {who: sorted(groups[key][who], key=lambda r: r["seed"])
                  for who in sorted(groups[key], key=order.get)}
            for key in sorted(groups, key=lambda k: (k[0], k[1], k[3], -k[2]))}


def busy(run, qubits=None):
    """The part of the time that the decoder cores spend decoding, or that one core would
    with so many `qubits`."""
    buckets = run["hists"]["decode"]
    mean = sum((lo + hi) / 2 * c for lo, hi, c in buckets) / sum(c for *_, c in buckets)
    # each qubit has a window every `commit` rounds
    between = run["window"][0] * run["period_ns"] / 1e9 * run["freq"]
    return (qubits or run["logical"] / run["decoders"]) * mean / between


def overloaded(runs):
    """Some core gets more to do than it can: its queue only grew, and the latencies say
    how long the run was. (Seven pinned qubits on three cores are three for one of them.)"""
    def most(r):
        return math.ceil(r["logical"] / r["decoders"]) if r["sched"] == "pinned" else None
    return any(busy(r, most(r)) >= 1 or r["waited"] > 0.95 for r in runs)


def about(situation, sides):
    """A column's title."""
    _, _, period, noisy = situation
    load = statistics.mean(busy(r) for runs in sides.values() for r in runs)
    return (f"Cores {load:.0%} busy\na round every {period / 1000:g} µs"
            + (f",\nqubit 0 with {noisy} times the noise" if noisy > 1 else ""))


def cell(values):
    """The median over boots, and the lowest and highest."""
    if None in values:
        return "–"  # too few samples to say
    mid = f"{statistics.median(values):.1f}"
    return mid if len(values) == 1 else f"{mid} ({min(values):.1f}–{max(values):.1f})"


def table(situations, metric):
    last = None
    for situation, sides in situations.items():
        qubits, stagger, *_ = situation
        first = next(iter(sides.values()))[0]
        if (qubits, stagger) != last:
            last = qubits, stagger
            print(f"\n## {first['code']}, {plot.qubits_of(first)}"
                  + (", out of step" if stagger else ""))
        print("\n" + about(situation, sides).replace("busy\n", "busy, ").replace("\n", " ")
              + f". Times ({metric}) in µs: median over boots (lowest–highest)\n")
        print("| System | Cores | Boots | " + " | ".join(q for q, _ in QUANTILES)
              + " | Max | Urgent shots p50 | Urgent p99.9 |")
        print("| --- " * (6 + len(QUANTILES)) + "|")
        for (system, sched), runs in sides.items():
            cells = [cell([percentile(r, metric, q) for r in runs]) for _, q in QUANTILES]
            cells.append(cell([r["summaries"][metric]["max"] / r["freq"] * 1e6 for r in runs]))
            cells += [cell([percentile(r, "reaction", q) for r in runs]) for q in (0.5, 0.999)]
            late = " (can't keep up)" if overloaded(runs) else ""
            print(f"| {system} | {sched}{late} | {len(runs)} | " + " | ".join(cells) + " |")
    replayed = {(f"{plot.qubits_of(runs[0])}", k[2], f"{system}, {sched}"): runs
                for k, sides in situations.items() for (system, sched), runs in sides.items()
                if runs[0]["stalls"] is not None}
    stall_table(replayed, {})
    print()


def samples(run, metric):
    return sum(count for *_, count in run["hists"][metric])


def tails(runs, metric, t):
    """At each time in `t` (us), the fraction of samples that took longer: of all runs
    together, and the lowest and highest of any one."""
    import numpy as np
    each, counts = [], []
    for r in plot.select(runs, metric):
        at, count = plot.micros(r)
        below = np.concatenate([[0], np.cumsum(count)])[np.searchsorted(at, t, side="right")]
        each.append(1 - below / count.sum())
        counts.append(count.sum())
    return np.average(each, axis=0, weights=counts), np.min(each, axis=0), np.max(each, axis=0)


def lines_of(systems):
    return dict(zip(systems, LINES))


def below(fig, scheds, systems, height, note):
    """What goes below a figure. Who is who: colours for the ways to share the cores, lines
    for the systems. And under that, a note."""
    import matplotlib.pyplot as plt
    keys = [plt.Line2D([], [], color=SCHEDS[k][0], marker=SCHEDS[k][1], ms=4.5,
                       lw=SCHEDS[k][2], label=MEANS[k]) for k in scheds]
    lines = lines_of(systems)
    if len(systems) > 1:
        keys += [plt.Line2D([], [], color=compare.GREY, ls=lines[s], lw=1.4,
                            label=plot.SYSTEMS[s]) for s in systems]
    fig.legend(handles=keys, loc="lower center", fontsize=7.5, frameon=False, ncols=2,
               bbox_to_anchor=(0.5, (0.06 + 0.13 * len(textwrap.wrap(note, 118))) / height),
               columnspacing=2.2, handlelength=2.8)
    compare.footnote(fig, note)


def draw_tails(situations, metric, out):
    """A column for each of these situations, which have the same number of qubits."""
    import matplotlib.pyplot as plt
    import numpy as np

    rows = [(metric, "All windows"), ("reaction", "Urgent shots")]
    systems = [s for s in SYSTEMS if any(s == who[0] for v in situations.values() for who in v)]
    scheds = [k for k in SCHEDS if any(k == who[1] for v in situations.values() for who in v)]
    keys = (len(scheds) + (len(systems) if len(systems) > 1 else 0) + 1) // 2
    titles = [about(k, v) for k, v in situations.items()]
    above = 0.3 + 0.15 * max(title.count("\n") + 1 for title in titles)
    height = 4.5 + above + 0.16 * keys
    fig, axes = plt.subplots(len(rows), len(situations), figsize=(7.16, height), squeeze=False,
                             sharex=True, sharey="row")
    fig.subplots_adjust(left=0.085, right=0.985, top=1 - above / height, hspace=0.12, wspace=0.08,
                        bottom=(0.95 + 0.16 * keys) / height)
    fig.text(0.535, (0.51 + 0.16 * keys) / height, "Time t since the window's last round was "
             "due (µs)", ha="center", va="bottom", fontsize=8)
    lines = lines_of(systems)
    shown = {k: {who: runs for who, runs in v.items() if not overloaded(runs)}
             for k, v in situations.items()}
    ends = [plot.micros(r)[0][[0, -1]] for v in shown.values() for runs in v.values()
            for m, _ in rows for r in plot.select(runs, m)]
    if not ends:
        plt.close(fig)
        return None
    low, high = min(e[0] for e in ends) / 1.2, max(e[1] for e in ends) * 1.3
    t = np.geomspace(low, high, 700)
    for column, (situation, sides) in enumerate(shown.items()):
        for row, (m, _) in enumerate(rows):
            ax = axes[row][column]
            for (system, sched), runs in sides.items():
                colour, marker, width = SCHEDS[sched]
                every, least, most = tails(runs, m, t)
                end = max(plot.micros(r)[0][-1] for r in plot.select(runs, m))
                n = sum(samples(r, m) for r in runs)
                here = t < end
                floor = 1 / n
                ax.fill_between(t[here], np.maximum(least[here], floor),
                                np.maximum(most[here], floor), color=colour, alpha=0.1, lw=0)
                ax.plot(np.append(t[here], end), np.append(np.maximum(every[here], floor), floor),
                        color=colour, ls=lines[system], lw=width)
                ax.plot(end, floor, marker, color=colour, ms=4.5, mec="white", mew=0.5,
                        clip_on=False, zorder=5)
            ax.set_yscale("log")
            compare.time_axis(ax, low, high, None)
            ax.grid(axis="y", color=compare.GRID, lw=0.6)
            if row == 0:
                ax.set_title(titles[column], fontsize=8, loc="left")
            late = [f"{sched} on {plot.SYSTEMS[system]}" for (system, sched), runs in
                    situations[situation].items() if overloaded(runs)]
            if late and row == 0:
                ax.text(0.03, 0.04, "Can't keep up, not shown:\n" + "\n".join(late),
                        transform=ax.transAxes, fontsize=7, color=compare.GREY, va="bottom",
                        bbox=dict(fc="white", ec="none", pad=1))
    for row, (m, name) in enumerate(rows):
        ax = axes[row][0]
        smallest = min(1 / sum(samples(r, m) for r in runs)
                       for v in shown.values() for runs in v.values())
        ax.set_ylim(smallest / 2, 1.5)
        powers = range(0, int(-np.log10(smallest)) + 1, 1 if smallest > 1e-6 else 2)
        ax.set_yticks([10.0 ** -k for k in powers],
                      [{0: "1", 1: "0.1", 2: "0.01"}.get(k, f"$10^{{-{k}}}$") for k in powers])
        ax.minorticks_off()
        ax.set_ylabel(f"{name}: fraction over t")
    first = next(iter(next(iter(situations.values())).values()))[0]
    boots = sorted({len(runs) for v in situations.values() for runs in v.values()})
    fig.text(0.01, 1 - 0.07 / height, f"{plot.qubits_of(first)}".capitalize()
             + (", out of step" if first["stagger"] else ""), fontsize=10, va="top")
    below(fig, scheds, systems, height, CURVES + footnote(first, boots, metric))
    fig.savefig(out)
    plt.close(fig)
    return fig


CURVES = "Curves: all boots; bands: from the lowest to the highest boot. "
POINTS = "Points: the median boot; bars: the lowest to the highest. "


def footnote(run, boots, metric):
    boots = f"{boots[0]}" if len(boots) == 1 else f"{boots[0]} to {boots[-1]}"
    many = "" if boots == "1" else "s"
    return ("Urgent shots: the last window of one shot in eight. "
            + ("As if every round had been sent when it was due. " if metric == "ontime" else "")
            + f"Raspberry Pi 4, {run['code']}, windows of {run['window'][0]} + "
            f"{run['window'][1]} rounds, {boots} boot{many} of each.")


def draw_qubits(situations, metric, out):
    """The tail against the number of qubits: a column for each period, all windows above
    and urgent shots below."""
    import matplotlib.pyplot as plt

    systems = [s for s in SYSTEMS if any(s == who[0] for v in situations.values() for who in v)]
    scheds = [k for k in SCHEDS if any(k == who[1] for v in situations.values() for who in v)]
    numbers = {}  # of qubits, for each column: (period, staggered, noisy)
    for n, stagger, period, noisy in situations:
        numbers.setdefault((period, stagger, noisy), set()).add(n)
    columns = [c for c in sorted(numbers, reverse=True) if len(numbers[c]) > 1]
    if not columns:
        return None
    rows = [(metric, "p99.9", 0.999, "All windows"), ("reaction", "p99", 0.99, "Urgent shots")]
    keys = (len(scheds) + (len(systems) if len(systems) > 1 else 0) + 1) // 2
    height = 4.7 + 0.16 * keys
    fig, axes = plt.subplots(len(rows), len(columns), figsize=(7.16, height), squeeze=False,
                             sharex="col", sharey="row")
    fig.subplots_adjust(left=0.095, right=0.985, wspace=0.08, hspace=0.12,
                        top=1 - 0.45 / height, bottom=(0.95 + 0.16 * keys) / height)
    lines, late = lines_of(systems), False
    who = [(s, k) for s in systems for k in scheds]
    for column, (period, stagger, noisy) in enumerate(columns):
        for row, (m, _, q, _) in enumerate(rows):
            ax = axes[row][column]
            for i, (system, sched) in enumerate(who):
                colour, marker, width = SCHEDS[sched]
                nudge = (i - (len(who) - 1) / 2) * 0.07  # so that they don't hide each other
                points = []
                for n in sorted(numbers[period, stagger, noisy]):
                    runs = situations[n, stagger, period, noisy].get((system, sched), [])
                    values = [percentile(r, m, q) for r in runs]
                    if runs and overloaded(runs):
                        late = True
                        ax.plot(n + nudge, 0.97, "x", color=colour, ms=4.5, mew=1.2,
                                transform=ax.get_xaxis_transform())
                    elif values and None not in values:
                        points.append((n + nudge, statistics.median(values), min(values),
                                       max(values)))
                if points:
                    x, mid, least, most = zip(*points)
                    ax.plot(x, mid, color=colour, ls=lines[system], lw=width, marker=marker,
                            ms=4.5, mec="white", mew=0.5)
                    ax.vlines(x, least, most, color=colour, lw=1)
            ax.set_yscale("log")
            ax.set_xticks(sorted(numbers[period, stagger, noisy]))
            ax.grid(axis="y", color=compare.GRID, lw=0.6)
            ax.set_axisbelow(True)
        axes[0][column].set_title(
            f"A round every {period / 1000:g} µs" + (", out of step" if stagger else "")
            + (f", {noisy}× noise on one" if noisy > 1 else ""), fontsize=8, loc="left")
        axes[-1][column].set_xlabel("Logical qubits")
    for row, (_, name, _, what) in enumerate(rows):
        ax = axes[row][0]
        low, high = ax.get_ylim()
        # room for the crosses, and never less than a factor of three to read off
        low, high = min(low, high / 3), high * (high / low) ** 0.12
        ax.set_ylim(low, high)
        at = compare.ticks_us(low, high)
        ax.set_yticks(at, [f"{y:g}" for y in at])
        ax.minorticks_off()
        ax.set_ylabel(f"{what}: {name} (µs)")
    first = next(iter(next(iter(situations.values())).values()))[0]
    boots = sorted({len(runs) for v in situations.values() for runs in v.values()})
    fig.text(0.01, 1 - 0.07 / height, f"More qubits on {first['decoders']} cores", fontsize=10,
             va="top")
    below(fig, scheds, systems, height, ("Crosses: can't keep up. " if late else "") + POINTS
          + footnote(first, boots, metric))
    fig.savefig(out)
    plt.close(fig)
    return fig


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dirs", nargs="+", metavar="DIR", help="batches of bench/batch.py --sched")
    ap.add_argument("--metric", choices=["ontime", "latency", "decode"], default="ontime")
    ap.add_argument("--out", metavar="DIR", help="where to write the figures")
    ap.add_argument("--format", choices=["png", "pdf", "svg"], default="png")
    ap.add_argument("--table", action="store_true", help="only print the table")
    a = ap.parse_args()
    situations = load(a.dirs, a.metric)
    table(situations, a.metric)
    if a.table:
        return
    compare.pyplot()
    out = a.out or os.path.dirname(os.path.abspath(a.dirs[0]))
    os.makedirs(out, exist_ok=True)
    for qubits, stagger in sorted({k[:2] for k in situations}):
        path = os.path.join(out, f"sharing-{qubits}-qubits{'-staggered' if stagger else ''}.{a.format}")
        if draw_tails({k: v for k, v in situations.items() if k[:2] == (qubits, stagger)},
                      a.metric, path):
            print("wrote", path)
        else:
            print(f"{qubits} qubits: nobody can keep up, so there is nothing to draw")
    path = os.path.join(out, f"qubits.{a.format}")
    if draw_qubits(situations, a.metric, path):
        print("wrote", path)


if __name__ == "__main__":
    main()
