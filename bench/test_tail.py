"""python3 -m unittest discover -s bench"""
import math
import unittest

import numpy as np

import model
import tail

N, STEP = 1024, 0.05


def groups():
    """A law for one group's work: mostly short, now and then long. Mean 1.4 us."""
    x = np.arange(N) * STEP
    p = np.exp(-x / 0.55) * x + 0.012 * np.exp(-((x - 5) ** 2))
    return p / p.sum()


def simulated(queue, period, shots, batches, qubits=1, seed=1):
    """The same by brute force: every batch begins with an empty queue."""
    rng = np.random.default_rng(seed)
    n_groups = len(queue.pair) + 1
    out = []
    for _ in range(batches):
        x = rng.choice(N, size=(shots * qubits, n_groups), p=queue.group) * STEP
        times = np.stack([x[:, k] + (x[:, k + 1] if pair else 0)
                          for k, pair in enumerate(queue.pair)], 1)
        due = (np.arange(shots)[:, None] * queue.rounds + np.array(queue.last)) * period
        latency, _ = model.queue(model.in_turn(times, qubits), due.ravel().repeat(qubits))
        out.append(latency)
    return np.concatenate(out)


class Tail(unittest.TestCase):
    def queue(self, rounds=50, commit=5, **facts):
        return tail.Queue(groups(), STEP, model.layout(rounds, commit, commit), rounds, **facts)

    def agree(self, law, samples, within):
        """The two distributions are nowhere further apart than `within`."""
        self.assertAlmostEqual(law.sum(), 1)
        cdf = np.cumsum(law)
        seen = np.searchsorted(np.sort(samples), (np.arange(N) + 0.5) * STEP) / len(samples)
        self.assertLess(abs(cdf - seen).max(), within)

    def test_sums_and_waits(self):
        q = self.queue()
        a, b = np.zeros(N), np.zeros(N)
        a[[2, 5]] = 0.5
        b[[1, 1000]] = 0.5
        c = q.add(a, b)
        self.assertTrue(np.allclose(c[[3, 6, 1002, 1005]], 0.25))
        self.assertTrue(np.allclose(q.wait(a, 3)[[0, 2]], 0.5))
        # 5 - 2.5 is halfway from 2 to 3: half of it goes to each
        self.assertTrue(np.allclose(q.wait(a, 2.5)[:4], [0.5, 0, 0.25, 0.25]))
        # max(V + 2X - T, X) with V, X in {2, 5} and T = 6: 2, 5 (V=2, X=2 and V=5),
        # then 6 and 9 for X = 5
        self.assertTrue(np.allclose(q.overlap(a, a, 6)[[2, 3, 6, 9]], 0.25))
        self.assertAlmostEqual(q.slower(1.5) @ np.arange(N), 1.5 * q.group @ np.arange(N), 6)

    def test_like_the_simulation(self):
        q = self.queue()
        for period in (2.0, 0.65, 0.57):  # nothing waits; some do; most do
            law = q.latency(period, shots=60)
            self.agree(law, simulated(q, period, 60, 700), 0.006)

    def test_neighbours_that_share_work_make_the_tail_longer(self):
        q = self.queue()
        together, apart = q.latency(0.6, 100), q.latency(0.6, 100, independent=True)
        self.assertGreater(q.quantiles(together)[3], 1.2 * q.quantiles(apart)[3])
        # Far out it is exactly twice as long, whatever the law of X and the load: if r
        # solves E[exp(2 r X)] = exp(r T), then 2 r solves E[exp(r X)]^2 = exp(r T).
        for period in (0.6, 0.9, 2.0):
            self.assertAlmostEqual(
                q.decay(5, period, independent=True) / q.decay(5, period), 2, 3)

    def test_several_qubits(self):
        q = self.queue()
        for period, qubits in ((1.3, 2), (2.0, 3)):
            law = q.latency(period, 60, qubits)
            self.agree(law, simulated(q, period, 60, 400, qubits), 0.008)

    def test_the_far_tail_falls_as_fast_as_decay_says(self):
        # One long shot, so that all windows but the first few are alike.
        q = self.queue(rounds=1000)
        law = q.latency(0.8, 1)
        beyond = np.cumsum(law[::-1])[::-1]
        a, b = np.searchsorted(-beyond, [-1e-2, -1e-4])
        rate = math.log(beyond[a] / beyond[b]) / ((b - a) * STEP)
        self.assertAlmostEqual(rate / q.decay(5, 0.8), 1, delta=0.03)
        self.assertIsNone(q.decay(5, 0.5))  # 2.7 us of work every 2.5 us
        # An easy case by hand: X is 0 or 1 us with even odds, T = 1.5 us, so with
        # z = exp(2 r / 4): (1 + z^4) / 2 = z^3
        coin = np.zeros(N)
        coin[[0, round(1 / STEP)]] = 0.5
        q = tail.Queue(coin, STEP, model.layout(50, 5, 5), 50)
        z = math.exp(q.decay(5, 0.3) / 2)
        self.assertAlmostEqual((1 + z ** 4) / 2, z ** 3, 5)
        self.assertGreater(z, 1.01)

    def test_a_cold_start_and_a_gap(self):
        warm = self.queue().latency(0.6, 100)
        cold = self.queue(cold=(0.5, 20)).latency(0.6, 100)
        self.assertGreater(cold @ np.arange(N), 1.1 * (warm @ np.arange(N)))
        # Time between windows is as good as less time between rounds.
        gap = self.queue(rounds=1000, gap=0.1).latency(0.62, 1)
        less = self.queue(rounds=1000).latency(0.60, 1)
        self.assertLess(abs(np.cumsum(gap - less)).max(), 1e-3)


if __name__ == "__main__":
    unittest.main()
