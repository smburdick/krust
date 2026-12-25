#!/usr/bin/env python3
"""Tests of bench/sharing.py: python3 bench/test_sharing.py

On logs made up here, so small that the answers can be worked out by hand.
"""
import contextlib
import io
import os
import shutil
import sys
import tempfile
import unittest

import sharing

TICKS = 54  # a microsecond


def log(system="krust", way="shared", qubits=6, period=2000, boot=1, us=((5, 900), (50, 100)),
        decode=5, urgent=((4, 90), (40, 10)), fails=7, waited=0, more=""):
    """A run of 1000 windows: `us` are (microseconds, how many of the windows took them)."""
    each = (f"{qubits // 3} logical qubits each" if qubits % 3 == 0 and qubits > 3 else
            "a logical qubit each" if qubits == 3 else f"{qubits} logical qubits in all")
    text = (f"# system: {system}\n# boot: {boot}\n"
            f"x.dem: 6 detectors, 9 edges, 9 mechanisms n=100 seed={boot} warmup=10\n"
            "windows: 10 per shot, each commits 5 and looks 5 further\n"
            f"wstream: one round every {period} ns (54 ticks), core 0 -> 3 decoder cores, {each}\n"
            + (f"scheduling: {way} (whatever)\n" if way else "") + more
            + f"logical failures: {fails} (2 ppm)\n")
    hists = dict(latency=us, ontime=us, decode=((decode, 1000),), reaction=urgent)
    for label, samples in hists.items():
        text += (f"{label}: {sum(c for _, c in samples)} samples, 0 >= 1024 ticks\n"
                 f"  max  {samples[-1][0] * TICKS} ticks  1 ns\n")
    text += f"waited: {waited} of 1000 windows were complete\n"
    for label, samples in hists.items():
        text += (f"histogram {label}: {sum(c for _, c in samples)} samples, counter 54000000 Hz\n"
                 "lo_ticks,hi_ticks,count\n"
                 + "".join(f"{t * TICKS},{t * TICKS},{c}\n" for t, c in samples)
                 + "end histogram\n")
    return text + "ran with interrupts masked on every core\n"


class Sharing(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.dir)

    def write(self, name, **what):
        """A run, in the batch `name`."""
        directory = os.path.join(self.dir, name)
        os.makedirs(directory, exist_ok=True)
        system, period, boot = (what.get(k, d) for k, d in
                                (("system", "krust"), ("period", 2000), ("boot", 1)))
        with open(os.path.join(directory, f"{system}-x-{period}ns-boot{boot}.txt"), "w") as f:
            f.write(log(**what))
        return directory

    def test_sorted_by_what_the_logs_say(self):
        dirs = [self.write("b", way="urgent"), self.write("a", way="pinned"),
                self.write("a", way="pinned", period=1000),
                self.write("a", way="pinned", boot=2),
                self.write("b", way="urgent", system="nohz-bare"),
                self.write("c", way="pinned", qubits=7),
                self.write("d", way="pinned", more="noise: qubit 0 has 3 times the errors\n"),
                self.write("e", way="pinned", more="stagger: the qubits begin at round 0, 1\n")]
        found = sharing.load(sorted(set(dirs)), "ontime")
        self.assertEqual(list(found), [(6, False, 2000, 1), (6, False, 1000, 1),
                                       (6, False, 2000, 3), (6, True, 2000, 1),
                                       (7, False, 2000, 1)])
        first = found[6, False, 2000, 1]
        self.assertEqual(list(first), [("krust", "pinned"), ("krust", "urgent"),
                                       ("nohz-bare", "urgent")])
        self.assertEqual([r["seed"] for r in first["krust", "pinned"]], [1, 2])

    def test_what_it_refuses(self):
        good = self.write("good")
        with self.assertRaisesRegex(SystemExit, "no finished runs"):
            sharing.load([good, self.dir], "ontime")
        with self.assertRaisesRegex(SystemExit, "not a run of .*--sched"):
            sharing.load([self.write("plain", way=None)], "ontime")
        with self.assertRaisesRegex(SystemExit, "krust urgent counted 8 .* krust shared 7"):
            sharing.load([good, self.write("wrong", way="urgent", fails=8)], "ontime")
        # another seed is another experiment: it may fail another number of times
        sharing.load([good, self.write("other", way="urgent", fails=8, boot=2)], "ontime")
        path = os.path.join(self.write("other-code", way="urgent"), "krust-x-2000ns-boot1.txt")
        with open(path) as f:
            text = f.read()
        with open(path, "w") as f:
            f.write(text.replace("x.dem", "y.dem"))
        with self.assertRaisesRegex(SystemExit, "different experiments"):
            sharing.load([good, os.path.dirname(path)], "ontime")

    def runs(self, **what):
        return [r for sides in sharing.load([self.write("some", **what)], "ontime").values()
                for r in next(iter(sides.values()))]

    def test_how_busy_the_cores_are(self):
        # Six qubits, a window every 5 rounds of 2 us for each, 5 us to decode one: 30 us
        # of work in 10 us, on three cores.
        r, = self.runs(decode=5)
        self.assertAlmostEqual(sharing.busy(r), 1)
        self.assertTrue(sharing.overloaded([r]))
        r, = self.runs(decode=4)
        self.assertAlmostEqual(sharing.busy(r), 0.8)
        self.assertFalse(sharing.overloaded([r]))
        self.assertTrue(sharing.overloaded(self.runs(decode=4, waited=990)))
        # Seven are 4 * 7 = 28 us of work in 30 for a pool. Pinned, one core has three of
        # them, 12 us of work in 10.
        for way, late in (("shared", False), ("urgent", False), ("pinned", True)):
            r, = self.runs(decode=4, qubits=7, way=way)
            self.assertAlmostEqual(sharing.busy(r), 28 / 30)
            self.assertEqual(sharing.overloaded([r]), late, way)

    def test_tails(self):
        self.write("some", us=((5, 900), (50, 100)))
        directory = self.write("some", us=((5, 500), (20, 500)), boot=2)
        (runs,), = (s.values() for s in sharing.load([directory], "ontime").values())
        every, least, most = sharing.tails(runs, "ontime", [1, 5, 19, 20, 49, 50])
        # slower than 1, 5, .. us, of all 2000 windows, and in the better and worse boot
        for got, want in ((every, [1, 0.3, 0.3, 0.05, 0.05, 0]), (least, [1, 0.1, 0.1, 0, 0, 0]),
                          (most, [1, 0.5, 0.5, 0.1, 0.1, 0])):
            for g, w in zip(got, want):
                self.assertAlmostEqual(g, w)

    def main(self, *args):
        argv, out = sys.argv, io.StringIO()
        sys.argv = ["sharing.py", *args]
        try:
            with contextlib.redirect_stdout(out):
                sharing.main()
        finally:
            sys.argv = argv
        return out.getvalue()

    def test_table(self):
        self.write("p", way="pinned", decode=4)
        dirs = [self.write("p", way="pinned", decode=4, boot=2, us=((6, 900), (60, 100))),
                self.write("s", way="shared", decode=4), self.write("q", qubits=7, way="pinned")]
        text = self.main(*dirs, "--table")
        self.assertIn("## x.dem, 6 logical qubits on 3 cores\n", text)
        self.assertIn("Cores 80% busy, a round every 2 µs. Times (ontime) in µs", text)
        self.assertIn("| krust | pinned | 2 | 5.5 (5.0–6.0) | 55.0 (50.0–60.0) | – | – | "
                      "55.0 (50.0–60.0) | 4.0 (4.0–4.0) | – |", text)
        self.assertIn("| krust | shared | 1 | 5.0 | 50.0 | – | – | 50.0 | 4.0 | – |", text)
        self.assertIn("## x.dem, 7 logical qubits on 3 cores\n", text)
        self.assertIn("| krust | pinned (can't keep up) | 1 |", text)
        self.assertNotIn("Stalls", text)

    def test_replays(self):
        """Replays of three ways to share the cores: who stalled how often?"""
        stalls = ("stalls: 1 of more than 100 us in 1800.000 s\n"
                  "  at 1.500000 s: up to 2345 us late, 812 windows, over after 9876 us\n")
        none = "stalls: 0 of more than 100 us in 1800.000 s\n"
        dirs = [self.write("p", way="pinned", decode=4, more=none),
                self.write("s", decode=4, system="nohz", more=stalls)]
        text = self.main(*dirs, "--table")
        self.assertIn("| 2 µs | krust, pinned | 0.50 | 0 | 0 | – | 0 |", text)
        self.assertIn("| 2 µs | nohz, shared | 0.50 | 1 | 2 | 2.35 ms | 812 |", text)

    def test_figures(self):
        try:
            import matplotlib  # noqa: F401
        except ImportError:
            self.skipTest("no matplotlib")
        self.assertEqual(set(sharing.SCHEDS), set(sharing.MEANS))
        dirs = []
        for qubits in (6, 7, 8):
            for way in sharing.SCHEDS:
                for system in ("krust", "nohz-bare"):
                    for boot in (1, 2):
                        dirs.append(self.write(f"{qubits}-{way}", way=way, qubits=qubits, decode=4,
                                               system=system, boot=boot))
        dirs.append(self.write("noisy", way="pinned", decode=4,
                               more="noise: qubit 0 has 3 times the errors\n"))
        dirs.append(self.write("stagger", decode=4, more="stagger: the qubits begin at round 0\n"))
        text = self.main(*sorted(set(dirs)))
        # 8 qubits are 32 us of work in 30: too much even for a pool
        self.assertIn("8 qubits: nobody can keep up, so there is nothing to draw", text)
        self.assertEqual(sorted(f for f in os.listdir(self.dir) if f.endswith(".png")),
                         ["qubits.png", "sharing-6-qubits-staggered.png", "sharing-6-qubits.png",
                          "sharing-7-qubits.png"])
        out = os.path.join(self.dir, "out")
        self.main(os.path.join(self.dir, "6-shared"), "--out", out, "--format", "pdf")
        self.assertEqual(os.listdir(out), ["sharing-6-qubits.pdf"], "one number of qubits")


if __name__ == "__main__":
    unittest.main()
