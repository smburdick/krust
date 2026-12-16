# Krust

Fault-tolerant quantum computers require real-time decoding via classical
coprocessing. Software decoders on general-purpose CPUs usually run on Linux,
which adds unpredictable latency (scheduling, interrupts, page faults); in
high-performance computing, this kind of OS noise is a known cause of lost
performance at scale [Petrini et al. 2003]. Krust is a bare-metal AArch64
kernel for measuring how much of a decoder's tail latency comes from the OS,
and how much a minimal kernel can remove, on inexpensive off-the-shelf boards.

**Research question: How much of a quantum decoder's tail latency can a minimal
bare-metal kernel remove, compared to tuned Linux?**

Recent CPU streaming decoders report p99 feedback delays two to three times the
mean on a shared Linux host, with deadline misses that don't recur when the same
syndrome data is replayed [Astra & Li 2026]. Krust asks how much of that tail is
created by the operating system.

The target is superconducting architectures, where syndrome rounds arrive
about every microsecond, so a decoder must keep pace at that rate with bounded
tail latency.

## Status

The decoder experiment runs on krust and, with the same code on the same
(emulated) hardware, as a Linux program. For the same arguments both report
the same number of logical failures (e.g. `surf 13 50000 100000 1` -> 893 on
every run), so both do identical work: what differs is the operating system,
and how the code is compiled for it.

Latest comparison, in QEMU (no hardware yet): rotated surface code $d = 13$,
code-capacity noise $p = 5\%$, three runs of 100,000 decodes on each platform.

![Decode-time histogram and tail, krust vs tuned Linux](results/d13_sparse_decode_latency.png)

|                | krust (core 1, interrupts masked) | tuned Linux (isolated CPU 1) |
|----------------|-----------------------------------|------------------------------|
| mean           | 7.7 µs                            | 8.8–9.4 µs                   |
| p99            | 15.0 µs                           | 18.2–19.2 µs                 |
| p99.9          | 19–20 µs                          | 24–25 µs                     |
| p99.99         | 33–43 µs                          | 37–44 µs                     |
| slowest decode | 61–70 µs                          | 50, 852, 961 µs              |

* Krust is faster from the median to p99.9, in every run: tuned Linux takes
  about 20% longer on average and 19–31% longer at p99.9.
* Two of the three Linux runs stalled for 0.5–1 ms; krust never took more
  than 70 µs. In every Linux run, 4 interrupts still reached the isolated
  CPU (1 timer tick, 3 inter-processor interrupts); krust's decoder core
  takes none.
* From p99.99 on, apart from those stalls, both platforms are dominated by
  emulator noise.

Sparse cluster growth made the decoder 2.3x faster (median 16–17 µs → 7 µs in
QEMU, with identical corrections), and that is what made the gap visible:
Linux adds roughly the same 1–2 µs per decode either way, which was lost in
the noise when a decode took 16 µs.

These are emulated microseconds, so the sizes may not carry over to
hardware. Part of the 1–2 µs per-decode gap could come from differences
between the two builds or from how QEMU emulates Linux's memory mappings
rather than from the OS, and QEMU probably inflates the cost of the
interrupts behind Linux's stalls. The Raspberry Pi 4 port is for measuring
both on real hardware.

An earlier comparison, with the previous decoder, found stock Linux's p99.9
at 3–7x its median, against about 2.5x for tuned Linux and krust, so tuned
Linux is the baseline to beat.

Setup: QEMU `virt` (GICv2, 2× Cortex-A57) on an M1 Mac, whose emulated
counter advances in 1 µs steps, so every time is rounded to a microsecond;
1,000 untimed warm-up decodes before each run; Linux is Debian 13's 6.12
kernel with the
benchmark as `/init`, CPU 1 isolated (`isolcpus`, `nohz_full`, `rcu_nocbs`),
`SCHED_FIFO` and `mlockall`. Raw data in [results/](results/), plotted by
[bench/plot.py](bench/plot.py); details and caveats in
[bench/README.md](bench/README.md).

### Correctness

The decoder's answers are checked independently of the timing (commands
under [Building and running](#building-and-running)):

* Every shot of the published run was re-decoded by an exact minimum-weight
  decoder, written separately in Python from the textbook definition of the
  code ([bench/mwpm_check.py](bench/mwpm_check.py)). All 100,000 union-find
  corrections are valid and their logical outcomes match. Union-find fails
  about twice as often (893 vs 468 failures), the known price of its speed.
* Every error of up to (d − 1)/2 qubits is corrected, as union-find
  guarantees: all errors of up to 3 qubits at distances up to 13, and every
  straight run of errors plus 300,000 tightly packed ones at distances 5 to
  31 ([bench/examples/lowweight.rs](bench/examples/lowweight.rs)).
* The threshold is between 9.5% and 10%, close to the 9.9% that Delfosse and
  Nickerson report for the toric code.
* Sparse growth is checked shot by shot against the original full-scan
  growth, which is kept in the tests as the reference.

### Next

1. Real hardware: the same experiment on a Raspberry Pi 4 (Cortex-A72), timed
   with the cycle counter.
2. Find the cause of the 1–2 µs gap: compare the code the two builds generate
   for `decode`, and run both under hardware virtualization instead of
   emulation.
3. Streaming decoding: measurement errors, sliding windows and syndromes
   arriving on a clock, where an OS stall turns into a backlog.
4. PyMatching (sparse blossom) on krust, which needs a heap, floating point
   and a C++ runtime.


## Features

### Working:

* Exception handling
* GICv2 interrupt handling (timer, UART receive)
* Memory management unit with identity mapping and caches
* Per-section memory permissions (W^X)
* Stack guard page
* Page allocator
* Dedicated decoder core (core 1, interrupts masked)
* Shell commands:
    * Address peeking, poking, and translation
    * Memory layout
    * Allocate/free page
    * SMP info
    * Cross-core job round trip (`ping`)
    * Decoding runs (`decode`, `decode1`) and their histograms (`hist`)
* Spin locks
* Job queue
* Union-find decoder [Delfosse & Nickerson 2021] for repetition and rotated
  surface codes (d ≤ 31), code-capacity noise, with sparse growth: each
  round touches only the frontiers of odd clusters, not the whole graph
* Latency histograms (min, p50, p99, p99.9, p99.99, max), with a full
  CSV dump for plotting (`hist`)
* Untimed warm-up before every timed run
* Linux benchmark: the same decoder code under stock and tuned Linux
  ([bench/](bench/))

### In progress:

* Raspberry Pi 4 port: entry at EL2, board addresses and timer frequency,
  cache maintenance when starting core 1
* Decoder: reset only the state each decode touched (today every decode
  clears whole-graph arrays: the fastest decode, with nothing to correct,
  still takes 3 µs of a typical 7 µs), and a more compact data layout
* Measurement: one shared clock routine for both platforms, and cycle-counter
  timing for real hardware

### Planned:

* Streaming decoding: measurement errors, sliding windows, syndromes on a clock
* Tracing the interrupts that still reach Linux's isolated CPU
* `PREEMPT_RT` Linux comparison
* Syndrome input from an external source (GPIO/SPI)
* Heap allocation
* C++ stdlib + pymatching port
* Weighted growth and smarter peeling, for accuracy closer to matching

## Repository layout

* `kernel/`: krust itself (`no_std`; linked into `bin/kernel.elf`)
* `decoder/`: union-find decoder, codes, noise simulation and latency
  histogram (`no_std`; shared by the kernel and the bench)
* `bench/`: the same experiment as a Linux program, a script that boots it in
  QEMU under stock or tuned Linux, the correctness checks (`examples/`,
  `mwpm_check.py`) and the plotting script (`plot.py`)
* `results/`: raw logs and figures

## Building and running

Requirements:

* `rustc` with the `aarch64-unknown-none-softfloat` target (`rustup target add aarch64-unknown-none-softfloat`) (FP/SIMD not touched)
* `clang` (for boot.S)
* `aarch64-elf-binutils` and `aarch64-elf-gcc` (for linking; on macOS via Homebrew)
* `qemu-system-aarch64`
* For the Linux benchmark: the `aarch64-unknown-linux-musl` target and Python 3
* For the checks and plots: Python 3 with `networkx`, `matplotlib` and `numpy`

`make qemu` builds krust and boots it. At the shell:

```
decode1 surf 13 50000 100000 1  # code, distance, error rate (ppm), shots, seed; on core 1
hist                            # the last run's full histogram, as CSV
decode surf 13 50000 100000 1   # the same on core 0, with timer interrupts on
```

These are the figure's arguments: every run must report 893 logical
failures.
Each run starts with 1,000 untimed warm-up shots (an optional sixth
argument changes the number).

The same experiment under Linux, in the same virtual machine:

```sh
bench/run.sh tuned surf 13 50000 100000 1 --dump | tee results/tuned-1.txt   # or stock, pinned, native
```

Checking and plotting, on the host (Python needs `networkx`, `matplotlib`
and `numpy`):

```sh
cargo test -p decoder        # unit tests, including sparse vs full-scan growth
cargo run --release -p bench --example replay -- 13 50000 100000 1 shots.txt   # 893 failures, 0 invalid
python3 bench/mwpm_check.py 13 shots.txt                    # independent minimum-weight check, ~4 min
cargo run --release -p bench --example lowweight -- 13 3 300000                 # 0 failures expected
python3 bench/plot.py results/krust.txt results/tuned-sparse*.txt -o results/d13_sparse_decode_latency.png
```

## AI usage disclosure

This work was conducted with assistance from Claude Code and ChatGPT.

## License

Licensed under the Apache License, Version 2.0. See LICENSE.

## References and further reading

* GPT-6.2-Astra and R. Li, "Practical Streaming Decoding of Surface Codes on a Single CPU," [arXiv:2612.16049](https://arxiv.org/abs/2612.16049) (2026).
* L. Lao et al., "Real-time decoding of quantum error correction codes using high-performance computing," [arXiv:2608.03948](https://arxiv.org/abs/2608.03948) (2026).
* Y. Chen et al., "Real-Time Quantum Error Correction System Stack: Architecture, Algorithms, and Engineering Practice," [arXiv:2605.30765](https://arxiv.org/abs/2605.30765) (2026).
* M. Ye, A. Maksymov and N. Delfosse, "Real-Time Decoder for a MegaQuOp Quantum Computer Using a Single CPU," [arXiv:2608.25027](https://arxiv.org/abs/2608.25027) (2026).
* F. Battistel et al., "Real-Time Decoding for Fault-Tolerant Quantum Computing: Progress, Challenges and Outlook," [arXiv:2303.00054](https://arxiv.org/abs/2303.00054) (2023).
* Google Quantum AI and Collaborators, "Quantum error correction below the surface code threshold," Nature (2025), [arXiv:2408.13687](https://arxiv.org/abs/2408.13687).
* O. Higgott and C. Gidney, "Sparse Blossom: correcting a million errors per core second with minimum-weight matching," Quantum 9, 1600 (2025) [arXiv:2303.15933](https://arxiv.org/abs/2303.15933).
* N. Delfosse and N. H. Nickerson, "Almost-linear time decoding algorithm for topological codes," Quantum 5, 595 (2021) [arXiv:1709.06218](https://arxiv.org/abs/1709.06218).
* F. Petrini, D. J. Kerbyson, and S. Pakin, "The Case of the Missing Supercomputer Performance: Achieving Optimal Performance on the 8,192 Processors of ASCI Q," SC '03, p. 55, 2003.
