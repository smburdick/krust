#!/usr/bin/env python3
"""What does it cost to move a logical qubit to another decoder core?

    python3 bench/moves.py results/pi4/move-d5 results/pi4/move-d7

Prints a table from the logs of `bench/batch.py run DIR --dem ... --move`, in which
the qubits change cores before every other window or so, at random
(decoder/src/moving.rs). One line for each experiment, period and system, averaged
over its boots. `Median` is the difference between the two kinds' medians, which a
few long interruptions can't pull up as they do the average.
"""
import argparse
import glob
import math
import os
import re
import sys

import plot  # bench/plot.py: reads the logs

PARTS = ("pick up", "decode", "put back", "total")


def load(directory):
    """The runs, each with `stayed` and `moved` ({part: ns} and `windows`), and the
    `cost` of a move and its 95% `error`, in ns."""
    runs = []
    for path in sorted(glob.glob(os.path.join(directory, "*-boot*.txt"))):
        with open(path) as f:
            text = f.read()
        cost = re.search(r"^a move costs (-?[\d.]+) ns on average, \+- ([\d.]+) \(95%\)$", text,
                         re.M)
        if not cost:
            sys.exit(f"{path}: the qubits never moved (batch.py run --move)")
        run, = plot.parse(path)
        for kind in ("stayed", "moved"):
            line = rf"^  {kind} " + r" +([\d.]+)" * 4 + r"  \((\d+) windows\)$"
            *times, windows = re.search(line, text, re.M).groups()
            run[kind] = dict(zip(PARTS, map(float, times)), windows=int(windows))
        ticks = run["summaries"]["moved"]["p50"] - run["summaries"]["stayed"]["p50"]
        run.update(cost=float(cost[1]), error=float(cost[2]), median=ticks / run["freq"] * 1e9)
        runs.append(run)
    if not runs:
        sys.exit(f"{directory}: no finished runs")
    return runs


def table(runs):
    order = list(plot.SYSTEMS)
    groups = {}
    for r in sorted(runs, key=lambda r: (r["code"], -r["period_ns"], order.index(r["system"]))):
        groups.setdefault((r["code"], r["period_ns"], r["system"]), []).append(r)
    lines = ["| Experiment | Round every | System | Boots | A move costs | Median "
             "| of it: pick up | decode | put back | A window that stayed |",
             "| --- " * 10 + "|"]
    for (code, period, system), found in groups.items():
        def mean(f):
            return sum(map(f, found)) / len(found)
        # each boot measured it on its own; the error of their mean
        error = math.sqrt(sum(r["error"] ** 2 for r in found)) / len(found)
        parts = " | ".join(f"{mean(lambda r: r['moved'][p] - r['stayed'][p]):+.0f}"
                           for p in PARTS[:3])
        lines.append(
            f"| {code.removesuffix('.dem')} | {period / 1e3:g} µs | {plot.SYSTEMS[system]} "
            f"| {len(found)} | {mean(lambda r: r['cost']):.0f} ± {error:.0f} ns "
            f"| {mean(lambda r: r['median']):.0f} ns | {parts} "
            f"| {mean(lambda r: r['stayed']['total']):.0f} ns |")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dirs", nargs="+", metavar="DIR",
                    help="results directories of bench/batch.py run --move")
    a = ap.parse_args()
    print("\n" + table([r for d in a.dirs for r in load(d)]) + "\n")


if __name__ == "__main__":
    main()
