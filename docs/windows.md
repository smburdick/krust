# Step 2: measurement errors and sliding windows

Plan for taking krust's decoder from code-capacity noise (one perfect
syndrome per shot) to the real-time problem: noisy syndromes arriving one
round at a time, decoded in overlapping windows, in parallel, on several
cores, with corrections committed in order.

Status: draft, nothing implemented yet. The multicore machinery it builds
on is done: the lock-free queue (`decoder/src/queue.rs`), the shot pool
with in-order release (`decoder/src/pool.rs`), and `mstream` / `bench
--stream`, which run it on krust and Linux.

## Revision (Dec 21): detector error models from Stim

Decided: phase 1 builds the space-time graph from a Stim **detector error
model** (DEM) instead of a hand-written phenomenological builder. One path
covers every noise model Stim can describe, and the paper can decode the
same circuits as Google 2025 and Astra & Li 2026.

* **Export (host, Python + Stim, on the Mac).** `tools/dem_export.py`
  generates `surface_code:rotated_memory_z` for a given d, rounds and noise,
  takes `detector_error_model(decompose_errors=True)`, flattens it, and
  writes a small text file krust's tools can read without Stim:
  * `D <t>` per detector: its round (the last detector coordinate);
  * `E <u> <v> <p> <obs>` per graph edge (v = `B` for the boundary;
    parallel edges merged, probabilities combined; obs = 1 if it flips the
    logical observable);
  * `M <p> <e1> [<e2> ...]` per error mechanism: the edges it flips
    together (a decomposed hyperedge flips several).
* **Load (Rust).** The bench reads the file; krust embeds a converted copy
  at build time (`include_bytes!`). It becomes a `DecodingGraph`: detectors
  are checks, one boundary vertex, logical = the obs edges.
* **Sample (Rust, no Stim needed).** Each mechanism fires independently
  with its probability and flips its edges; detection events and the true
  logical parity follow. Same seeded RNG scheme as now, so krust, Linux and
  FreeRTOS decode identical shots.
* **Phenomenological noise is a special case:** generate with only
  `before_round_data_depolarization` and `before_measure_flip_probability`
  set. Its threshold (about 2.6%, Delfosse & Nickerson) is the first check.
* **Correctness check:** decode the same DEMs with PyMatching on the Mac
  and compare logical error rates. Union-find, unweighted for now, should
  be slightly worse, never better, and cross at a lower threshold.

Phase 0 (make room) is unchanged and comes first. Phase 1's
`DecodingGraph::space_time` and hand-written sampling are replaced by the
three steps above; phases 2–5 work on the loaded graph unchanged, with
windows cut by detector round.

## Why this is needed

Today each shot is one perfect measurement of every check, decoded on its
own. Real hardware measures the checks every round (about 1 µs on
superconducting chips), and the measurements themselves fail. A single
round can't tell a data error from a measurement error, so the decoder has
to look at several rounds together: a *space-time* graph. And since the
rounds never stop, it can't wait for the end: it decodes overlapping
*windows* of rounds and commits the early part of each.

This changes what the experiments measure. A correction for round *t* can't
be final until some rounds after *t* have arrived (the window's buffer), so
reaction time has an inherent floor of *b* rounds plus the decode, set by
the decoding scheme, not the OS. The OS question becomes: how much does it
add on top of that floor, and how often does it make a window late?

It is also what the paper needs: code-capacity noise is a standard first
test but not the real-time problem.

## The model

Phenomenological noise first, the standard next step after code capacity:

* each round, each data qubit gets an X error with probability *p*;
* each check measurement is wrong with probability *q* (usually *q = p*);
* a memory experiment of *R* noisy rounds ends with one perfect round (the
  data qubits read out directly), which closes the graph in time.

The decoder sees *detection events*: a check whose measured value differs
from the previous round's. A data error between rounds flips the checks
around it in one round, as now; a measurement error flips one check in two
consecutive rounds.

The space-time graph, for the rotated surface code (Z checks, X errors,
as today):

* **Vertices:** (check, layer) for layers 0..=R, plus the two boundary
  vertices, shared by every layer.
* **Space-like edges:** one per data qubit per layer, between the same
  checks (or boundaries) as today's 2D edge for that qubit.
* **Time-like edges:** one per check per pair of consecutive layers,
  (c, t) to (c, t + 1): a measurement error in round *t*. The last noisy
  round's errors reach into the final layer, which compares against it;
  the final layer has no measurement errors of its own, so no edges lead
  out of it.
* **Logical:** the space-like edges of the qubits on the logical's support,
  in every layer. A failure is a correction whose parity on them differs
  from the errors'.

Union-find needs no change for this: it already decodes any graph given as
edges and incidence lists (`DecodingGraph::with_incidence`), with unit
weights. Delfosse and Nickerson report a threshold of about 2.6% for
phenomenological noise on the toric code (to check against the paper),
against 9.9% for code capacity.

Sizes at *d* = 13 (84 Z checks, 169 qubits):

| graph | vertices | edges |
|---|---|---|
| today (one round) | 86 | 169 |
| batch, *R* = 13 | 1,178 | 3,458 |
| window of 26 rounds | 2,186 | 6,494 |

Today's limits are 1,024 edges (`sim::MAX_QUBITS`) and 2,048 vertices
(`uf::MAX_VERTEX_WORDS`), and a `Shot` carries room for every vertex
(4 KB). So phase 0 raises the limits and stops sizing per-shot buffers by
the whole graph.

## Phases

Each phase ends with a check that doesn't depend on timing, so all of it
can be built and verified in QEMU before the Pi arrives.

### Phase 0: make room (small)

* Raise the decoder's limits: edges to 8,192, vertices to 4,096 (64-word
  bitsets), or make them const generics so code-capacity runs keep today's
  footprint. Check what the bigger `Workspace` costs in cache on the
  existing runs (failure counts and timings unchanged).
* Rename "qubit" to "edge" (fault mechanism) where the decoder means an
  edge: in the space-time graph most edges aren't qubits.
* Keep every existing golden count.

### Phase 1: the space-time graph, decoded whole (medium)

* `DecodingGraph::space_time(base, rounds, ...)`: build the 3D graph from
  any 2D one (repetition or surface), so both codes get it for free.
* Phenomenological sampling: per round, data errors and measurement errors;
  detection events by XOR with the previous round; the final round perfect.
  Same seeded RNG scheme as now, so runs are reproducible.
* `sim::run_memory(code, d, p, q, rounds, n, seed, ...)`: n memory
  experiments, each decoded whole (batch), timed per decode.

Checks:

* A single measurement error anywhere produces two time-adjacent events
  and no correction on the logical; a single data error is corrected as
  today.
* Every fault set of weight up to (d − 1)/2 in space-time is corrected
  (extend `bench/examples/lowweight.rs`).
* Extend `bench/mwpm_check.py` to the 3D graph (networkx) and compare
  logical outcomes on a sample, as for code capacity.
* Threshold: logical failure rate against *p* for d = 5, 7, 9, 11 with
  R = d; the curves should cross near the published value.

### Phase 2: sequential sliding windows (medium)

A window covers *w* = *c* + *b* layers: a *commit* region of *c* layers and a
*buffer* of *b* layers after it (both = *d* to start). Decode the window,
keep the part of the correction in the commit region, slide forward by *c*.

* **What gets committed:** space-like edges in commit layers, and
  time-like edges that start in a commit layer.
* **The boundary:** a committed time-like edge from the last commit layer
  into the buffer flips the detection event at the first buffer layer. That
  flip is carried into the next window's syndrome (an artificial event), so
  the next window sees what's left to explain.
* The final window of an experiment reaches the perfect layer and commits
  everything.

Checks:

* With *b* ≥ *d*, the logical failure rate matches the batch decoder's
  within statistical error, for each *d* and *p*.
* Shrinking *b* below *d* raises it (the expected effect, and a check that
  the buffer matters).
* Corrections are deterministic for a given seed.

### Phase 3: parallel windows (hard)

Sequential windows can't use several cores: each needs the one before it.
Parallel window decoding (Skoric et al. 2023; Tan et al. 2023) splits the
work into two layers:

* **A windows** sit apart, each with a buffer on both sides. They don't
  depend on each other and run in parallel on any core; each commits its
  middle.
* **B windows** fill the gaps. B<sub>k</sub> lies between A<sub>k</sub> and
  A<sub>k+1</sub> and takes their committed boundaries as fixed, so it can
  start only when both are done.

Mapping onto what exists:

* Tasks go through the shared queue as small descriptors: kind (A or B),
  first and last layer, commit range. The round data stays in place (below).
* Each B<sub>k</sub> has an atomic counter; the core that finishes the
  second of A<sub>k</sub>, A<sub>k+1</sub> brings it to 2 and pushes
  B<sub>k</sub>. No scheduler, no locks.
* A reorder buffer releases committed regions in time order (A<sub>k</sub>,
  B<sub>k</sub>, A<sub>k+1</sub>, ...), as `pool.rs` releases shots now.

Checks:

* The logical failure rate matches sequential windows.
* **Identical corrections for 1, 2 and 3 decoder cores.** Each window's
  result depends only on its inputs and the A results it waits for, never
  on timing, so any difference is a bug. This is the strongest test of the
  scheduler, and it runs under QEMU.
* Stress: random delays injected into decoder cores (in tests) must not
  change the corrections either.

### Phase 4: streaming rounds (medium)

The producer now plays the hardware one *round* at a time:

* A ring of rounds indexed by round number: each round's detection events
  (84 bits at d = 13, so a ring of thousands of rounds is a few tens of
  KB). Windows refer to ranges of it; nothing is copied.
* The producer publishes a round every period (1 µs is the target) and
  pushes a window task when its last layer has arrived.
* To count failures over an endless stream, it runs memory experiments of
  *R* rounds back to back (R much larger than a window, say 10,000), each
  ending with a perfect round. It keeps the true errors; the in-order
  release compares them with the committed corrections at each
  experiment's end.

Measurements, per committed region, from when its last round was due:

* **reaction time:** until its correction is released in order. Its floor
  is the buffer (*b* rounds) plus the decode; report the floor separately
  so what the OS adds is visible;
* how often it misses a budget (1, 2, 5, 10 µs past the floor);
* sustained rate: the shortest period kept up indefinitely;
* worst stall, and on Linux, the interrupts that reached decoder cores.

### Phase 5: everywhere (small)

* `bench --stream` runs the same windows under tuned Linux, as it runs
  `pool.rs` now.
* On the Pi: long runs (minutes), krust against tuned Linux and
  `PREEMPT_RT`.

## Later

* **Circuit-level noise from detector error models.** Stim describes a
  circuit's faults as a detector error model: detectors and the faults
  that flip them, with probabilities. That is exactly a decoding graph. A
  host-side tool could turn a DEM file into the edges and incidence lists
  krust embeds at build time. Since tqec generates Stim circuits, this
  would let krust decode tqec's own layouts.
* Weighted growth, once edges have different probabilities.

## Decisions to make

* ~~Phenomenological noise first, or go straight to DEMs?~~ Decided Dec 21:
  DEMs, with phenomenological noise as a Stim-generated special case (see
  the revision at the top).
* Raise the limits, or make them const generics? Generics keep
  code-capacity runs lean but complicate `qecbench`'s C interface.
* Window sizes: *c* = *b* = *d* is standard; worth one plot of the failure
  rate and reaction time against *b*.
* Experiment length *R* for streaming: long enough that window edges are
  rare, short enough to count failures often.

## References

* N. Delfosse and N. H. Nickerson, "Almost-linear time decoding algorithm
  for topological codes," Quantum 5, 595 (2021). Union-find, including
  phenomenological noise.
* E. Dennis, A. Kitaev, A. Landahl and J. Preskill, "Topological quantum
  memory," J. Math. Phys. 43, 4452 (2002). Space-time decoding and
  overlapping windows.
* L. Skoric, D. E. Browne, K. M. Barnes, N. I. Gillespie and E. T.
  Campbell, "Parallel window decoding enables scalable fault tolerant
  quantum computation," Nature Communications 14, 7040 (2023).
* X. Tan, F. Zhang, R. Chao, Y. Shi and J. Chen, "Scalable surface code
  decoders with parallelization in time," PRX Quantum 4, 040344 (2023).
