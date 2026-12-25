#!/usr/bin/env python3
"""Tests for the log parsing in plot.py (no matplotlib or numpy needed).

    python3 bench/test_plot.py
"""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import plot


def hist(label, buckets, samples=None, hz=54_000_000):
    """A histogram block, as decoder::hist::Histogram::dump writes it."""
    n = sum(c for *_, c in buckets) if samples is None else samples
    rows = "".join(f"{lo},{hi},{c}\n" for lo, hi, c in buckets)
    return (f"histogram {label}: {n} samples, counter {hz} Hz\n"
            f"lo_ticks,hi_ticks,count\n{rows}end histogram\n")


def summary(label, p50, top):
    """The part of Histogram::report that plot.py reads."""
    return (f"{label}: 4 samples, 0 >= 1024 ticks\n"
            f"  p50    {p50:>9} ticks  {p50 * 18:>11} ns\n"
            f"  max    {top:>9} ticks  {top * 18:>11} ns\n")


LATENCY, DECODED, DECODE = ([(30, 30, 3), (90, 90, 1)], [(30, 30, 3), (60, 60, 1)],
                            [(15, 15, 3), (1024, 1039, 1)])
HEADER = "rotated surface d=5 p=20000 ppm n=4 seed=1 warmup=10\n"
SUMMARIES = summary("latency", 30, 90) + summary("decoded", 30, 60) + summary("decode", 15, 1030)
HISTS = hist("latency", LATENCY) + hist("decoded", DECODED) + hist("decode", DECODE)


def linux_stream(config="cpu=1 mlock fifo", cmdline="quiet isolcpus=domain,1-3"):
    """bench --stream 1000 --decoders 2 --dump"""
    return (f"bench: cmdline: {cmdline}\nbench: counter 54000000 Hz\n"
            f"bench: config: {config}\n{HEADER}"
            "mstream: one syndrome every 1000 ns (54 ticks), producer -> 2 decoder threads\n"
            f"logical failures: 2 (500000 ppm)\n{SUMMARIES}"
            f"bench: producer on CPU 1\n{HISTS}")


def krust_mstream():
    """mstream, then hist latency, hist decoded and hist, over a serial line"""
    text = (f"krust> mstream surf 5 20000 4 1 1000 2\n{HEADER}"
            "mstream: one syndrome every 1000 ns (54 ticks), core 0 -> 2 decoder cores\n"
            f"logical failures: 2 (500000 ppm)\n{SUMMARIES}"
            "ran with interrupts masked on every core\n"
            f"krust> hist latency\n{hist('latency', LATENCY)}"
            f"krust> hist decoded\n{hist('decoded', DECODED)}"
            f"krust> hist\n{hist('decode', DECODE)}krust> ")
    return text.replace("\n", "\r\n")


class Parse(unittest.TestCase):
    def parse(self, text):
        with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False, newline="") as f:
            f.write(text)
        self.addCleanup(os.unlink, f.name)
        return plot.parse(f.name)

    def test_streaming_histograms_stay_apart(self):
        """The bug this file started with: all three landed in one list."""
        for text in (linux_stream(), krust_mstream()):
            (run,) = self.parse(text)
            self.assertEqual(run["hists"],
                             {"latency": LATENCY, "decoded": DECODED, "decode": DECODE})
            self.assertEqual(run["summaries"]["latency"], {"p50": 30, "max": 90})
            self.assertEqual(run["summaries"]["decode"], {"p50": 15, "max": 1030})
            self.assertEqual((run["n"], run["fails"], run["freq"]), (4, 2, 54_000_000))
            self.assertEqual((run["period_ns"], run["decoders"]), (1000, 2))

    def test_select(self):
        runs = plot.select(self.parse(linux_stream()), "latency")
        self.assertEqual((runs[0]["buckets"], runs[0]["summary"]["max"]), (LATENCY, 90))
        plain = self.parse(HEADER + hist("decode", DECODE))
        with self.assertRaisesRegex(SystemExit, "no latency histogram"):
            plot.select(plain, "latency")

    def test_platforms(self):
        def label(text):
            return self.parse(text)[0]["label"]
        self.assertEqual(label(krust_mstream()), "krust (interrupts masked)")
        self.assertEqual(label(HEADER + "ran on core 1 (interrupts masked)\n"),
                         "krust (core 1, interrupts masked)")
        self.assertEqual(label(HEADER + "ran on core 0 (timer interrupts on)\n"),
                         "krust (core 0, timer interrupts on)")
        self.assertEqual(label(linux_stream()), "tuned Linux (isolated CPUs)")
        self.assertEqual(label(linux_stream(cmdline="quiet")),
                         "Linux, SCHED_FIFO (CPUs not isolated)")
        self.assertEqual(label(linux_stream(config="untuned")), "Linux (untuned)")
        self.assertEqual(label("freertos: config: irqoff\n" + HEADER),
                         "FreeRTOS irqoff (interrupts masked)")
        self.assertEqual(label("qecbench: config: fifo cpu=1\n" + HEADER),
                         "NuttX pinned (CPU 1, SCHED_FIFO, 1 kHz tick)")

    def test_two_platforms_in_one_log(self):
        """A serial console logs krust and Linux in turn as the Pi reboots."""
        runs = self.parse(krust_mstream() + "\nLinux boots...\n" + linux_stream()
                          + linux_stream("untuned") + "\nkrust boots...\n" + krust_mstream())
        self.assertEqual([r["label"] for r in runs],
                         ["krust (interrupts masked)", "tuned Linux (isolated CPUs)",
                          "Linux (untuned)", "krust (interrupts masked)"])

    def test_dem_run(self):
        (run,) = self.parse("bench: config: untuned\nx/d5.dem: 120 detectors, 502 edges, "
                            "1953 mechanisms n=4 seed=1 warmup=10\n"
                            "logical failures: 0 (0 ppm)\n" + hist("decode", DECODE))
        self.assertEqual((run["code"], run["d"], run["n"]), ("d5.dem", None, 4))

    def test_choices_made_when_building(self):
        head = ("x.dem: 6 detectors, 9 edges, 9 mechanisms n=9 seed=1 warmup=5\n"
                "wstream: one round every 1000 ns (54 ticks), core 0 -> 3 decoder cores, "
                "2 logical qubits each\n")
        r, = self.parse(head)
        self.assertEqual((r["sched"], r["stagger"], r["noisy"]), (None, False, 1))
        r, = self.parse(head + "scheduling: urgent (as shared, but windows of urgent shots go "
                        "first)\nnoise: qubit 0 has 3 times the errors\n"
                        "stagger: the qubits begin at round 0, 1, 2, 3, 4, 5\n")
        self.assertEqual((r["sched"], r["stagger"], r["noisy"]), ("urgent", True, 3))

    def test_replay(self):
        head = ("x.dem: 6 detectors, 9 edges, 9 mechanisms n=9 seed=1 warmup=5\n"
                "wstream: one round every 1000 ns (54 ticks), core 0 -> 1 decoder core, "
                "a logical qubit each\n")
        listed = ("  at 1.500000 s: up to 2345 us late, 812 windows, over after 9876 us\n"
                  "  at 70.250000 s: up to 130 us late, 1 window, over after 170 us\n")
        r, = self.parse(head + "stalls: 2 of more than 100 us in 90.000 s\n" + listed)
        self.assertEqual(r["stalls"], [
            dict(at_s=1.5, late_us=2345, windows=812, over_us=9876),
            dict(at_s=70.25, late_us=130, windows=1, over_us=170)])
        self.assertEqual((r["streamed_s"], r["stalls_left_out"]), (90, 0))
        self.assertEqual(plot.stalls_of(r), "2 stalls in 1.5 minutes, the longest 2.35 ms")
        r, = self.parse(head + "stalls: over 2 of more than 100 us in 90.000 s\n" + listed
                        + "  and more, with 77 windows\n")
        self.assertEqual(r["stalls_left_out"], 77)
        self.assertTrue(plot.stalls_of(r).startswith("over 2 stalls"))
        r, = self.parse(head + "stalls: 0 of more than 100 us in 90.000 s\n")
        self.assertEqual(r["stalls"], [])
        self.assertEqual(plot.stalls_of(r), "no stalls in 1.5 minutes")
        r, = self.parse(head)
        self.assertIsNone(r["stalls"], "no replay")
        with self.assertRaises(SystemExit):  # a line is missing
            self.parse(head + "stalls: 3 of more than 100 us in 90.000 s\n" + listed)

    def test_histogram_printed_twice(self):
        """`hist` typed twice shows the same run again; it isn't more data."""
        (run,) = self.parse(HEADER + hist("decode", DECODE) * 2)
        self.assertEqual(run["hists"]["decode"], DECODE)

    def test_damaged_logs_are_refused(self):
        with self.assertRaisesRegex(SystemExit, "lines are missing"):
            self.parse(HEADER + hist("decode", DECODE, samples=5))
        cut = HEADER + hist("decode", DECODE).replace("end histogram\n", "")
        for text in (cut, cut + HEADER):
            with self.assertRaisesRegex(SystemExit, "cut short"):
                self.parse(text)


if __name__ == "__main__":
    unittest.main()
