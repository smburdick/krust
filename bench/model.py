#!/usr/bin/env python3
"""Predict streaming latency from decode times and a few facts about the OS.

    # predict each period in a batch from its slowest one, next to what was measured
    python3 bench/model.py results/pi4/no-reset

    # periods that were never run
    python3 bench/model.py results/pi4/no-reset --periods 3000,1500,800

    # check those against a later batch: the predictions still come from the first
    python3 bench/model.py results/pi4/nohz --base results/pi4/no-reset

    # what if the OS took the core away for 20 us, five times a second?
    python3 bench/model.py results/pi4/no-reset --hits 5,20

The idea
--------
A decoder core is a queue with one server. A window arrives when its last round
is due, it takes some time to decode, and it waits if the one before isn't done.
So latency needs only two things: how long windows take, and in which order.

1. How long: the `decode` histogram of a run whose rounds came so slowly that
   nothing queued. That is the only measurement the model uses.

2. In which order: a histogram has forgotten that, and it matters. Windows
   overlap. With 5 rounds to commit and 5 of buffer, each group of 5 rounds is
   decoded twice, by two windows in a row, so if it's a hard one, both are slow,
   and the second starts late *and* takes long. The model therefore gives the
   work to the rounds, not to the windows: every group of `commit` rounds costs
   an independent random amount, and a window costs the sum of its groups. The
   one distribution that explains the measured histogram is found by `split`.

   Checked on Dec 22, 2026 by timing 600,000 windows in order: decode times of
   neighbouring windows had a correlation of 0.48, of windows two apart 0.04.
   Sharing half their work would give 0.5 and 0. Taking windows as independent
   instead makes p99.99 up to half too small at high load.

What the OS can do to a decoder is then three numbers:

    slow   everything takes this many times as long: clocks, cache and TLB misses
    wake   us from a round being due to the decoder working on it
    hits   how often (per second) the core is taken away, and for how long (us)

`wake` comes from the same slow run (median latency minus median decode time).
`slow` is 1 and `hits` none unless you say otherwise, so by default the model
describes an OS that doesn't get in the way. Where a measured tail is longer
than predicted, that is what the OS, or something else that isn't in the model,
added. It can't tell which.

What it can't do: say anything about decode times it wasn't given. Another code
distance, error rate, window or processor needs a slow run of its own. And its
slowest window is about as uncertain as a measured one.
"""
import argparse
import glob
import os
import sys

import plot  # bench/plot.py: reads the logs
from batch import percentile

SIMS = 8  # simulated runs, each as long as the measured one


def layout(rounds, commit, buffer):
    """(last round, groups of rounds it covers) of each window, cut as
    decoder::window::Windows::build does."""
    if buffer % commit:
        sys.exit("the model needs a buffer that is a multiple of the rounds committed")
    groups = max(rounds // commit, 1)  # left-over rounds count with the last group
    windows = []
    k = 0
    while True:
        first, end = k * commit, (k + 1) * commit + buffer
        covers = range(k, min(end // commit, groups))
        windows.append((min(end, rounds) - 1, covers))
        if end >= rounds:
            return windows
        first, k = end, k + 1


def split(share, sizes, steps=1500):
    """The distribution of one group's work, given that of the windows' times.

    share[i] is the fraction of windows that took i units of time, sizes[j] the
    number of windows per shot that cover j groups. Looks for the a[i] whose
    sums come closest: start from a guess, then again and again give each value
    the credit for the windows it helps to explain (expectation maximisation,
    as in Richardson-Lucy deconvolution)."""
    import numpy as np
    n = len(share)
    size = 2 ** int(np.ceil(np.log2(2 * n)))
    total = sum(sizes.values())
    a = np.exp(-np.arange(n) / max(share @ np.arange(n), 1)) + 1e-6
    a /= a.sum()
    for _ in range(steps):
        f = np.fft.rfft(a, size)
        sums = {j: np.fft.irfft(f ** j, size)[:n].clip(0) for j in sizes}
        predicted = sum(k / total * sums[j] for j, k in sizes.items())
        ratio = np.divide(share, predicted, out=np.zeros(n), where=(share > 0) & (predicted > 0))
        r = np.fft.rfft(ratio, size)
        credit = sum(k / total * j * np.fft.irfft(r * np.conj(f ** (j - 1)), size)[:n].clip(0)
                     for j, k in sizes.items())
        a = a * credit
        a /= a.sum()
    return a


def queue(times, due, wake=0.0):
    """Latency of each window, and whether it had to wait for the one before.
    They are decoded in order: each starts when it's due (plus `wake`) or when
    the one before is done, whichever is later."""
    import numpy as np
    done = np.cumsum(times)
    # done[i] = max over j <= i of (due[j] + wake + times[j] + ... + times[i])
    finish = np.maximum.accumulate(due + wake - (done - times)) + done
    before = np.concatenate([[-np.inf], finish[:-1]])
    return finish - due, before > due


def in_turn(times, qubits):
    """Shots by windows, put in the order in which a core with several qubits
    decodes them: window 0 of each qubit's shot, then window 1 of each, ..."""
    shots = len(times) // qubits
    times = times[:shots * qubits].reshape(shots, qubits, -1)
    return times.transpose(0, 2, 1).ravel()


class Decoder:
    """Decode times on one system, from runs with a slow period."""

    def __init__(self, runs, rounds):
        import numpy as np
        r = runs[0]
        self.rounds, self.shots = rounds, r["n"] * r["decoders"] * r["qubits"]
        self.windows = layout(rounds, *r["window"])
        self.unit = 2e6 / r["freq"]  # two ticks of the counter, in us
        top = max(hi for r in runs for _, hi, _ in r["hists"]["decode"])
        share = np.zeros(top // 2 + 2)
        for r in runs:
            for lo, hi, count in r["hists"]["decode"]:
                at = np.arange(lo, hi + 1) // 2  # a wide bucket: spread evenly
                np.add.at(share, at, count / len(at))
        sizes = {}
        for _, covers in self.windows:
            sizes[len(covers)] = sizes.get(len(covers), 0) + 1
        self.work = split(share / share.sum(), sizes)

        def median(kind):
            return np.median([percentile(r, kind, 0.5) for r in runs])
        self.wake = median("latency") - median("decode")

    def simulate(self, period, seed, slow=1.0, wake=None, hits=(0, 0), qubits=1):
        """One run at `period` us between rounds: latencies, and waited or not. Each
        core has `qubits` logical qubits, and decodes their windows in turn."""
        import numpy as np
        rng = np.random.default_rng(seed)
        groups = 1 + max(max(covers) for _, covers in self.windows)
        cost = rng.choice(len(self.work), size=(self.shots, groups), p=self.work) * self.unit
        times = np.stack([cost[:, list(covers)].sum(1) for _, covers in self.windows], 1)
        times = in_turn(times, qubits)
        times *= slow
        if hits[0]:
            times += rng.poisson(times * hits[0] / 1e6) * hits[1]
        last = np.array([last for last, _ in self.windows])
        shots = self.shots // qubits
        due = ((np.arange(shots)[:, None] * self.rounds + last) * period).ravel().repeat(qubits)
        latency, waited = queue(times, due, self.wake if wake is None else wake)
        # as decoder/src/rounds.rs counts it: did the first of the qubits wait?
        return latency, waited[::qubits].repeat(qubits)

    def predict(self, period, **os_facts):
        """p50, p99.99 and slowest latency in us, and the fraction that waited:
        for each the middle, lowest and highest of SIMS runs."""
        import numpy as np
        out = []
        for seed in range(SIMS):
            latency, waited = self.simulate(period, seed, **os_facts)
            out.append([*np.quantile(latency, [0.5, 0.9999]), latency.max(), waited.mean()])
        return np.median(out, 0), np.min(out, 0), np.max(out, 0)


def load(directory):
    """{system: {period in ns: [runs]}}, and the DEM's number of rounds."""
    found, rounds = {}, None
    for path in sorted(glob.glob(os.path.join(directory, "*-boot*.txt"))):
        for r in plot.parse(path):
            if not r["window"] or not r["system"]:
                sys.exit(f"{path}: not a sliding-window log of bench/batch.py")
            found.setdefault(r["system"], {}).setdefault(r["period_ns"], []).append(r)
            with open(os.path.join(directory, "bin", r["code"])) as f:
                rounds = 1 + max(int(x.split()[1]) for x in f if x.startswith("D "))
    if not found:
        sys.exit(f"{directory}: no finished runs")
    return found, rounds


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dir", help="a results directory of bench/batch.py, with --window")
    ap.add_argument("--base", metavar="DIR", help="take the decode times from this directory's "
                    "slowest period (default: dir)")
    ap.add_argument("--periods", help="ns between rounds, such as 3000,1500 (default: those in "
                    "dir)")
    ap.add_argument("--systems", help="only these, such as krust,tuned")
    ap.add_argument("--slow", type=float, default=1.0, help="decoding takes this many times as "
                    "long (default: 1)")
    ap.add_argument("--wake", type=float, help="us before the decoder notices a round (default: "
                    "as in the base run)")
    ap.add_argument("--qubits", type=int, help="logical qubits on each core (default: as in "
                    "dir)")
    ap.add_argument("--hits", default="0,0", metavar="PER_SECOND,US",
                    help="interruptions of a busy core (default: none)")
    a = ap.parse_args()
    try:
        import numpy  # noqa: F401
    except ImportError:
        sys.exit("this needs numpy: pip3 install numpy")
    hits = tuple(float(x) for x in a.hits.split(","))

    measured, rounds = load(a.dir)
    base, base_rounds = load(a.base) if a.base else (measured, rounds)
    print("Latency in us. Predicted: middle of 8 simulated runs (lowest-highest).\n")
    print("| Period | System | | p50 | p99.99 | Slowest | Waited |")
    print("| --- | --- | --- | --- | --- | --- | --- |")
    for system in plot.SYSTEMS:
        if system not in measured or (a.systems and system not in a.systems.split(",")):
            continue
        source = base.get(system) or measured[system]
        slowest = max(source)
        decoder = Decoder(source[slowest], base_rounds if system in base else rounds)
        periods = ([int(p) for p in a.periods.split(",")] if a.periods
                   else sorted(measured[system], reverse=True))
        for period in periods:
            runs = measured[system].get(period) or measured[system][max(measured[system])]
            mid, low, high = decoder.predict(period / 1e3, slow=a.slow, wake=a.wake, hits=hits,
                                             qubits=a.qubits or runs[0]["qubits"])
            note = "from this run" if source is measured[system] and period == slowest else \
                "predicted"
            print(f"| {period / 1e3:g} us | {system} | {note} | {mid[0]:.2f} | "
                  f"{mid[1]:.1f} ({low[1]:.1f}-{high[1]:.1f}) | "
                  f"{mid[2]:.0f} ({low[2]:.0f}-{high[2]:.0f}) | {mid[3]:.1%} |")
            for r in measured[system].get(period, []):
                print(f"| | | measured | {percentile(r, 'latency', 0.5):.2f} | "
                      f"{percentile(r, 'latency', 0.9999):.1f} | "
                      f"{r['summaries']['latency']['max'] / r['freq'] * 1e6:.0f} | "
                      f"{r['waited']:.1%} |")


if __name__ == "__main__":
    main()
