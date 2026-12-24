#!/usr/bin/env python3
"""The latency of a streaming decoder as an integral equation, solved on a grid.

    # predict every period of a batch from its slowest one, next to what was measured
    python3 bench/tail.py results/pi4/d9

    # what if neighbouring windows had nothing in common?
    python3 bench/tail.py results/pi4/d9 --independent

    # periods that were never run
    python3 bench/tail.py results/pi4/d9 --periods 1100,1050

bench/model.py simulates the queue in front of a decoder core. This is the same
queue with the simulation taken out: it follows whole distributions, not samples.
So there is no noise in the tail, and quantiles far beyond what a run can measure
cost nothing. It needs numpy, and the same single measurement: the `decode`
histogram of a run so slow that nothing queued.

The model
---------
A window covers the rounds it commits and a buffer of as many again, so every
group of `commit` rounds is decoded twice, by two windows in a row. Give group k
the work X_k, independent of all others. Window k then takes S_k = X_k + X_{k+1},
falls due T = commit * period after the one before, and waits W_k if that one
isn't done:

    W_{k+1} = max(W_k + S_k - T, 0)

This is Lindley's recursion, but not his problem: S_k and S_{k+1} have X_{k+1} in
common, so W_{k+1} and the time of the window that has to wait it out depend on
each other. (Take them as independent, and the tail comes out too short.) Adding
the part they share puts that right. V_k = W_k + X_k depends only on groups up to
k, and

    V_{k+1} = max(V_k + 2 X_{k+1} - T, X_{k+1})

with X_{k+1} independent of V_k. If G is the distribution of X, then in the long
run V has the distribution F that solves

    F(v) = integral from 0 to v of F(v + T - 2x) dG(x)

and the latency is L = W_k + S_k = V_k + X_{k+1}:

    P(L <= l) = integral from 0 to l of F(l - x) dG(x)

Far out, P(L > l) falls like exp(-r l), where r solves E[exp(2 r X)] = exp(r T)
(`decay`). If the windows shared nothing it would be E[exp(r X)]^2 = exp(r T), whose
solution is exactly twice as large: decoding every round twice makes the far tail
twice as long, at any load. There is a long run at all only if E[S] < T.

What the runs add
-----------------
* An experiment ends. The first window of the next shot shares nothing with the
  last one of this, and the last may cover a single group. So the equation is
  applied window by window, along the shot.
* The rounds come in batches (see decoder/src/rounds.rs), and each batch begins
  with an empty queue. So it's applied shot by shot, along the batch.
* With q qubits on a core, window k of all of them falls due at once, and they are
  decoded in turn. Then U_j = W + X^1 + .. + X^j (the first j qubits' groups) takes
  the place of V, and U_j' = max(U_q + X^{j+1} + .. + X^q + 2 (X^1 + .. + X^j) - T,
  X^1 + .. + X^j).
* `--cold a,n`: after the pause between two batches the decoder is slow: the first
  shot takes 1 + a times as long, and the excess falls by a factor e every n shots.
* `--gap t`: t microseconds of each window's time that `decode` doesn't include.
"""
import argparse
import math
import os
import sys

import numpy as np

import model  # bench/model.py: reads a batch, and finds G
from batch import percentile

QUANTILES = (0.5, 0.9, 0.99, 0.999, 0.9999)
FEED_WORDS = 32768  # as in decoder/src/rounds.rs: a batch, in 64-bit words per qubit


class Queue:
    """Laws are arrays: p[i] is the probability of i steps of `step` microseconds,
    and the last entry, of that much or more."""

    def __init__(self, group, step, windows, rounds, gap=0.0, cold=(0.0, 1.0)):
        """`group` is the law of X; `windows` as model.layout has them."""
        self.group, self.step, self.rounds = group / group.sum(), step, rounds
        self.last = [last for last, _ in windows]
        self.pair = [len(covers) == 2 for _, covers in windows]
        if any(len(covers) > 2 for _, covers in windows):
            sys.exit("tail.py needs a buffer as long as the rounds committed")
        self.gap, self.cold = gap, cold
        self.n = len(group)

    # Four things that can be done to a law.

    def add(self, p, q):
        """The law of a sum of two independent times."""
        size = 2 ** math.ceil(math.log2(2 * self.n))
        out = np.fft.irfft(np.fft.rfft(p, size) * np.fft.rfft(q, size), size).clip(0)
        return np.append(out[:self.n - 1], out[self.n - 1:].sum())

    def times(self, x, j):
        """The law of j independent copies of x together."""
        out = np.zeros(self.n)
        out[0] = 1
        for _ in range(j):
            out = self.add(out, x)
        return out

    def wait(self, p, t):
        """The law of max(P - t, 0)."""
        below = self.cdf(p, np.arange(self.n) + t)
        return np.diff(below, prepend=0)

    def overlap(self, v, x, t):
        """The law of max(V + 2 X - t, X): the integral equation's right side."""
        below, cdf = np.zeros(self.n), np.append(np.cumsum(v), 1.0)
        for i in np.flatnonzero(x > 1e-13):
            at = np.arange(i, self.n) + t - 2 * i
            below[i:] += x[i] * self.lookup(cdf, at)
        below[-1] = 1
        return np.diff(below, prepend=0).clip(0)

    def cdf(self, p, at):
        return self.lookup(np.append(np.cumsum(p), 1.0), at)

    def lookup(self, cdf, at):
        """The cdf between grid points, on a straight line; 0 to the left."""
        low = np.floor(at).astype(int)
        part = at - low
        low = np.minimum(low, self.n - 1)
        left = np.where(low >= 0, cdf[low.clip(0)], 0)
        right = np.where(low >= -1, cdf[(low + 1).clip(0)], 0)
        return np.where(low >= self.n - 1, 1.0, left + part * (right - left))

    def slower(self, c):
        """The law of c X."""
        at = np.arange(self.n) * c
        low = np.minimum(at.astype(int), self.n - 1)
        part = np.where(low < self.n - 1, at - low, 0)
        return (np.bincount(low, self.group * (1 - part), self.n)
                + np.bincount(np.minimum(low + 1, self.n - 1), self.group * part, self.n))

    def latency(self, period, shots, qubits=1, independent=False):
        """The law of the latency, all windows of a batch of `shots` shots taken
        together, with `period` microseconds between rounds."""
        ends = self.last[1:] + [self.rounds + self.last[0]]
        steps = [((b - a) * period - self.gap * qubits) / self.step
                 for a, b in zip(self.last, ends)]
        wait = np.zeros(self.n)
        wait[0] = 1
        total, before = np.zeros(self.n), None
        for shot in range(shots):
            slow = 1 + self.cold[0] * math.exp(-shot / self.cold[1])
            x = self.slower(slow) if slow > 1.002 else self.group
            xs = [self.times(x, j) for j in range(qubits + 1)]
            now = np.zeros(self.n)
            u = [self.add(wait, xs[j]) for j in range(1, qubits + 1)]
            for k, (pair, t) in enumerate(zip(self.pair, steps)):
                # u[j - 1] is the law of U_j
                for j in range(1, qubits + 1):
                    now += self.add(u[j - 1], xs[j]) if pair else u[j - 1]
                if k + 1 < len(steps) and pair and not independent:
                    u = [self.overlap(self.add(u[-1], xs[qubits - j]), xs[j], t)
                         for j in range(1, qubits + 1)]
                else:
                    wait = self.wait(self.add(u[-1], xs[qubits]) if pair else u[-1], t)
                    u = [self.add(wait, xs[j]) for j in range(1, qubits + 1)]
            total += now
            settled = before is not None and abs(np.cumsum(now - before)).max() < 1e-8 * now.sum()
            if settled and slow <= 1.002:
                total += now * (shots - shot - 1)  # the rest of the batch is the same
                break
            before = now
        return total / total.sum()

    def quantiles(self, law, at=QUANTILES):
        cdf = np.cumsum(law)
        return np.array([np.searchsorted(cdf, q) for q in at]) * self.step

    def decay(self, commit, period, independent=False):
        """The rate r, per microsecond, at which the tail falls off: the solution of
        E[exp(2 r X)] = exp(r T), or of E[exp(r X)]^2 = exp(r T) if neighbours
        shared nothing. None if the decoder can't keep up."""
        some = np.flatnonzero(self.group)
        group, x = self.group[some], some * self.step
        t = commit * period - self.gap
        if 2 * (group @ x) >= t:
            return None

        def excess(r):
            a = (1 if independent else 2) * r * x
            top = a.max()
            log = top + math.log(group @ np.exp(a - top))
            return (2 if independent else 1) * log - r * t
        low, high = 0.0, 1.0
        while excess(high) < 0:
            low, high = high, 2 * high
        while high - low > 1e-6 * high or excess(low) >= 0:
            mid = (low + high) / 2
            if mid < 1e-9:
                return None
            low, high = (mid, high) if excess(mid) < 0 else (low, mid)
        return low


def law(runs, kind, step, n):
    """A histogram of these runs, on a grid of n steps of `step` counter ticks."""
    out = np.zeros(n)
    for r in runs:
        p = np.zeros(n)
        for lo, hi, count in r["hists"][kind]:
            at = np.arange(lo, hi + 1)  # a wide bucket: spread evenly
            np.add.at(p, np.minimum(at // step, n - 1), count / len(at))
        out += p / p.sum()
    return out / len(runs)


def fit(runs, rounds, step, n, **facts):
    """(Queue, wake-up time) from runs in which nothing queued."""
    windows = model.layout(rounds, *runs[0]["window"])
    sizes = {}
    for _, covers in windows:
        sizes[len(covers)] = sizes.get(len(covers), 0) + 1
    # The bucket [i, i + 1) of the grid stands for its middle.
    group = model.split(law(runs, "decode", step, n), sizes)
    wake = np.median([percentile(r, "latency", 0.5) - percentile(r, "decode", 0.5) for r in runs])
    return Queue(group, step * 1e6 / runs[0]["freq"], windows, rounds, **facts), wake


def batch_shots(path):
    """Shots in a full batch of this experiment: the detectors decide."""
    with open(path) as f:
        detectors = sum(line.startswith("D ") for line in f)
    return FEED_WORDS // -(-detectors // 64)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dir", help="a results directory of bench/batch.py, with --window")
    ap.add_argument("--periods", help="ns between rounds, for example 1500,1000 (default: those that were run)")
    ap.add_argument("--independent", action="store_true", help="as if neighbouring windows shared no work")
    ap.add_argument("--cold", default="0,1", metavar="A,N",
                    help="each batch starts 1 + A times slower, for about N shots")
    ap.add_argument("--gap", type=float, default=0.0, help="us per window that `decode` leaves out")
    ap.add_argument("--points", type=int, default=2048, help="grid points (default 2048)")
    a = ap.parse_args()

    found, rounds = model.load(a.dir)
    cold = tuple(float(x) for x in a.cold.split(","))
    print("latency in us, predicted from the slowest period's `decode` histogram; measured: "
          "average over the boots")
    print(f"{'':>30}" + "".join(f"{'p' + format(100 * q, 'g'):>9}" for q in QUANTILES)
          + f"{'one in 1e9':>12}")
    for system, periods in sorted(found.items()):
        slow = max(periods)
        base = periods[slow]
        shots = batch_shots(os.path.join(a.dir, "bin", base[0]["code"]))
        wanted = [int(p) for p in a.periods.split(",")] if a.periods else sorted(periods, reverse=True)
        for period in wanted:
            runs = periods.get(period, [])
            # The grid has to hold the tail: go wider until almost nothing is cut off.
            step = 2
            while True:
                q, wake = fit(base, rounds, step, a.points, gap=a.gap, cold=cold)
                p = q.latency(period / 1000, shots, base[0]["qubits"], a.independent)
                if p[-1] < 1e-11 or step >= 256:
                    break
                step *= 2
            if p[-1] > 1e-4:
                print(f"{system:>10} {period:>6} ns  can't keep up: the latency grows with the batch")
                continue
            row = q.quantiles(p, QUANTILES + (1 - 1e-9,)) + wake
            print(f"{system:>10} {period:>6} ns  predicted" + "".join(f"{x:>9.1f}" for x in row[:-1])
                  + f"{row[-1]:>12.1f}")
            if runs:
                got = [[percentile(r, "latency", x) for r in runs] for x in QUANTILES]
                print(f"{'measured':>30}" + "".join(
                    f"{'-':>9}" if None in x else f"{np.mean(x):>9.1f}" for x in got))


if __name__ == "__main__":
    main()
