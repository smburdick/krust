#!/usr/bin/env python3
"""Tests of bench/model.py: python3 bench/test_model.py (needs numpy)"""
import unittest

import numpy as np

import model


class Model(unittest.TestCase):
    def test_layout(self):
        """As the tests of decoder/src/window.rs cut them."""
        windows = model.layout(51, 5, 5)
        self.assertEqual([last for last, _ in windows], [9, 14, 19, 24, 29, 34, 39, 44, 49, 50])
        self.assertEqual([list(c) for _, c in windows][-2:], [[8, 9], [9]])
        self.assertEqual(model.layout(50, 5, 5)[-1], (49, range(8, 10)))
        self.assertEqual(model.layout(5, 5, 5), [(4, range(0, 1))])  # one window sees it all
        self.assertEqual(model.layout(30, 5, 0)[-1], (29, range(5, 6)))

    def test_queue(self):
        """The formula against the plain loop it stands for."""
        rng = np.random.default_rng(1)
        times, due = rng.exponential(0.8, 5000), np.arange(5000.0)
        latency, waited = model.queue(times, due, 0.1)
        done = -1.0
        for i in range(5000):
            self.assertEqual(waited[i], done > due[i])
            done = max(due[i] + 0.1, done) + times[i]
            self.assertAlmostEqual(latency[i], done - due[i], places=6)

    def test_split(self):
        """Finds how much work a group is from sums of one and two of them."""
        rng = np.random.default_rng(2)
        work = np.minimum(5 + rng.exponential(8, (400_000, 10)).astype(int), 90)
        windows = np.concatenate([work[:, :9] + work[:, 1:], work[:, 9:]], 1).ravel()
        share = np.bincount(windows, minlength=200) / windows.size
        found = np.cumsum(model.split(share, {2: 9, 1: 1}))
        truth = np.cumsum(np.bincount(work.ravel(), minlength=200) / work.size)
        self.assertLess(np.abs(found - truth).max(), 0.02)


if __name__ == "__main__":
    unittest.main()
