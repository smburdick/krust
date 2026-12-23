#!/usr/bin/env python3
"""What stopped the decoder cores, how often, and for how long?

    python3 bench/noise.py results/pi4/noise

Reads the logs of `bench/batch.py run DIR --noise SECONDS`, in which every core
did nothing but watch for moments when it wasn't running (decoder/src/noise.rs).
Prints a table and the longest gaps, and draws, into the same directory,

    noise.png    for every length: how many gaps an hour lasted at least that long

Rates are per hour of one core, over cores 1 to 3, the decoder cores. krust also
watches on core 0, where Linux does its other work and so isn't watched; it is
listed on its own if it saw anything.

A system without a single gap may still have some, but not often: with none in T
hours, the rate is below 3/T with 95% confidence. The table shows that as `< 3/T`.
This takes gaps to come at random. If a system has them on some boots only, more
boots tell more than longer ones.

The table needs only Python; the figure needs matplotlib (pip3 install matplotlib).
"""
import argparse
import glob
import os
import re
import sys

import plot  # bench/plot.py: the systems' names

DECODER_CORES = (1, 2, 3)
LENGTHS = (1, 10, 100, 1000)  # us: the columns of the table
# A reading takes some 40 ns. A core that on average took longer than this, in ns,
# wasn't watching for most of the run, and its "no gaps" would mean nothing.
SLOWEST_READING = 10_000


def parse(path):
    """One run: what each core saw. Stops with a message if the log is damaged."""
    with open(path) as f:
        text = f.read()

    def need(pattern, what):
        if not (found := re.search(pattern, text, re.M)):
            sys.exit(f"{path}: no {what}: not a whole `noise` run")
        return found
    system = need(r"^# system: (\S+)", "`# system:` line")[1]
    boot = int(need(r"^# boot: (\d+)", "`# boot:` line")[1])
    head = need(r"^noise: (\d+) s, gaps of at least (\d+) ns", "`noise:` line")
    need(r"^end gaps$", "`end gaps`")
    cores = {}
    for m in re.finditer(r"^core (\d+): (\d+) gaps, longest (\d+) ns, (\d+) ns in all; a reading "
                         r"every (\d+) ns, (\d+) ns not watching$", text, re.M):
        core, count, longest, total, every, writing = map(int, m.groups())
        hist = need(rf"^histogram core{core}: (\d+) samples, counter (\d+) Hz\nlo_ticks,.*\n"
                    r"((?:\d+,\d+,\d+\n)*)end histogram$", f"histogram of core {core}")
        if every > SLOWEST_READING:
            sys.exit(f"{path}: core {core} hardly watched: a reading every {every} ns")
        # each gap as long as its bucket's shortest, so that no rate is overstated
        buckets = [(int(lo) / int(hist[2]) * 1e6, int(n)) for lo, _, n in
                   (line.split(",") for line in hist[3].splitlines())]
        if sum(n for _, n in buckets) != count or int(hist[1]) != count:
            sys.exit(f"{path}: core {core} counted {count} gaps, but its histogram has another "
                     "number: the log is damaged")
        cores[core] = dict(count=count, longest=longest / 1e3, total=total / 1e3, every=every,
                           writing=writing / 1e3, buckets=buckets, gaps=[])
    for core, at, length, switched in re.findall(r"^(\d+),(\d+),(\d+),([01])$", text, re.M):
        if int(core) not in cores:
            sys.exit(f"{path}: a gap on core {core}, which wasn't watching: the log is damaged")
        cores[int(core)]["gaps"].append((int(at) / 1e9, int(length) / 1e3, switched == "1"))
    if not cores:
        sys.exit(f"{path}: no core watched")
    return dict(path=path, system=system, boot=boot, seconds=int(head[1]),
                threshold=int(head[2]) / 1e3, cores=cores)


def load(directory):
    """{system: [runs, by boot]}, in plot.SYSTEMS's order."""
    runs = [parse(p) for p in glob.glob(os.path.join(directory, "*-noise-*-boot*.txt"))]
    if not runs:
        sys.exit(f"{directory}: no finished `noise` runs")
    runs.sort(key=lambda r: r["boot"])
    return {s: [r for r in runs if r["system"] == s] for s in plot.SYSTEMS
            if any(r["system"] == s for r in runs)}


def decoder_cores(runs):
    """What the decoder cores saw, over all boots. Unpinned Linux has threads
    instead, which are numbered from 0: all of them count."""
    return [c for r in runs for core, c in r["cores"].items()
            if core in DECODER_CORES or 3 not in r["cores"]]


def hours(runs):
    """Core-hours of watching."""
    return sum(r["seconds"] for r in runs for core in r["cores"]
               if core in DECODER_CORES or 3 not in r["cores"]) / 3600


def at_least(cores, length):
    return sum(n for c in cores for us, n in c["buckets"] if us >= length)


def number(x):
    return f"{x:,.0f}" if x >= 100 else f"{x:.3g}"


def rate(count, hours):
    """Per hour. None seen isn't never."""
    return number(count / hours) if count else f"< {number(3 / hours)}"


def duration(us):
    return f"{us / 1000:.2f} ms" if us >= 1000 else f"{us:.2f} µs"


def table(systems):
    lines = ["| System | Boots | Core-hours | " + " | ".join(
                 f"≥ {duration(t).replace('.00', '')}" for t in LENGTHS)
             + " | Longest | Time lost |", "| --- " * (5 + len(LENGTHS)) + "|"]
    for s, runs in systems.items():
        cores, h = decoder_cores(runs), hours(runs)
        counted = max(r["threshold"] for r in runs)  # shorter gaps weren't looked for
        longest = max(c["longest"] for c in cores)
        lost = sum(c["total"] for c in cores) / (h * 3600e6)
        lines.append(f"| {plot.SYSTEMS[s]} | {len(runs)} | {h:.2f} | "
                     + " | ".join(rate(at_least(cores, t), h) if t >= counted else "–" for t in LENGTHS)
                     + f" | {duration(longest) if longest else 'none'} | {lost * 1e6:.3g} ppm |")
    return "\n".join(lines)


def events(runs):
    """The listed gaps, longest first. Gaps on several cores that overlap in time
    are one event: (length, boot, when in s, [cores], whether another task ran)."""
    out = []
    for r in runs:
        left = sorted((at, at + us / 1e6, us, core, switched)
                      for core, c in r["cores"].items() for at, us, switched in c["gaps"])
        group = []
        for gap in [*left, (float("inf"),) * 5]:
            if group and gap[0] >= max(g[1] for g in group):
                out.append((max(g[2] for g in group), r["boot"], group[0][0],
                            sorted({g[3] for g in group}), any(g[4] for g in group)))
                group = []
            group.append(gap)
    return sorted(out, reverse=True)


def longest(systems, n=5):
    lines = []
    for s, runs in systems.items():
        lines.append(f"\n{plot.SYSTEMS[s]}, longest gaps:")
        for us, boot, at, cores, switched in events(runs)[:n]:
            where = f"core{'s' if len(cores) > 1 else ''} {', '.join(map(str, cores))}"
            why = "" if s == "krust" else (", another task ran" if switched else
                                           ", no other task ran: the kernel, or below it")
            lines.append(f"  {duration(us):>10}  boot {boot}, after {at:.3f} s, {where}{why}")
        if not any(c["count"] for r in runs for c in r["cores"].values()):
            lines[-1] += " none"
    return "\n".join(lines)


def report(directory):
    systems = load(directory)
    shortest = max(r["threshold"] for runs in systems.values() for r in runs)
    print(f"\nGaps an hour on one decoder core, of at least each length. Counted from "
          f"{shortest:.2f} µs up.\n")
    print(table(systems))
    if any(0 in r["cores"] and r["cores"][0]["count"] for r in systems.get("krust", [])):
        zero = [r["cores"][0] for r in systems["krust"]]
        print(f"\nkrust's core 0, not in the table: {sum(c['count'] for c in zero)} gaps, longest "
              f"{duration(max(c['longest'] for c in zero))}")
    print(longest(systems) + "\n")
    return systems


def draw(systems, out):
    import compare  # the systems' colours, and the look of the other figures
    plt = compare.pyplot()
    fig, ax = plt.subplots(figsize=(5.6, 3.9))
    fig.subplots_adjust(left=0.13, right=0.97, top=0.9, bottom=0.31)
    low = min(r["threshold"] for runs in systems.values() for r in runs)
    high = 10 * low
    floor = min(1 / hours(runs) for runs in systems.values())
    peak, none, keys = 1.0, [], []
    for s, runs in systems.items():
        colour, line, marker = compare.STYLE[s]
        cores, h = decoder_cores(runs), hours(runs)
        lengths = sorted({us for c in cores for us, _ in c["buckets"]})
        if not lengths:
            none.append(f"{plot.SYSTEMS[s]} had none in {h:.3g} core-hours")
            continue
        rates = [at_least(cores, us) / h for us in lengths]
        ax.step([low, *lengths], [rates[0], *rates], where="pre", color=colour, ls=line, lw=1.4,
                zorder=4 if s == "krust" else 3)
        look = dict(marker=marker, color=colour, ms=5.5, mec="white", mew=0.6)
        ax.plot(lengths[-1], rates[-1], zorder=5, **look)
        # two systems can share a marker and differ in the line, so the legend has both
        keys.append(plt.Line2D([], [], ls=line, lw=1.4, label=plot.SYSTEMS[s], **look))
        high, peak = max(high, lengths[-1]), max(peak, rates[0])
    ax.set_yscale("log")
    ax.set_ylim(floor / 2, peak * 2.5)
    ax.grid(axis="y", color=compare.GRID, lw=0.6)
    compare.time_axis(ax, low * 0.9, high * 1.5, "Length of the gap (µs)")
    ax.set_ylabel("Gaps an hour, this long or longer")
    ax.set_title("How often a decoder core stops, and for how long", loc="left")
    if keys:
        fig.legend(handles=keys, loc="lower center", frameon=False, ncols=4, handlelength=3,
                   bbox_to_anchor=(0.5, 0.105), columnspacing=1.4, handletextpad=0.5)
    boots = sorted({len(runs) for runs in systems.values()})
    seconds = sorted({r["seconds"] for runs in systems.values() for r in runs})
    compare.footnote(fig, f"Raspberry Pi 4, cores 1 to 3, each reading the clock over and over. "
                     f"{' or '.join(map(str, boots))} boot{'s' if boots != [1] else ''} per "
                     f"system, {' or '.join(map(str, seconds))} s each. Rates are per hour of one "
                     f"core. Marker: the longest gap."
                     + (f" {'; '.join(none)}." if none else ""), width=100)
    fig.savefig(out)
    plt.close(fig)
    return fig


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dir", help="a results directory of bench/batch.py run --noise")
    a = ap.parse_args()
    systems = report(a.dir)
    try:
        import matplotlib  # noqa: F401
    except ImportError:
        sys.exit("no figure: that needs matplotlib and numpy (pip3 install matplotlib numpy)")
    path = os.path.join(a.dir, "noise.png")
    draw(systems, path)
    print("wrote", path)


if __name__ == "__main__":
    main()
