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
virtual hardware, under Linux, FreeRTOS and NuttX. For the same arguments all
report the same number of logical failures (e.g. `surf 13 50000 100000 1`
$\to$ 893 on every run), so all do identical work: what differs is the
operating system, and how the code is compiled for it.

Latest comparison, under hardware virtualization (no board yet): QEMU with
Apple's hypervisor on the Mac (`ACCEL=hvf`), so the decoder runs natively on
the M1's cores and only the timer and interrupt controller are emulated.
Rotated surface code $d = 13$, code-capacity noise $p = 5\%$, 100,000 decodes,
interrupts masked during the run; one run each.

|                | krust (core 1) | FreeRTOS (CPU 0) |
|----------------|----------------|------------------|
| median         | 1.08 µs        | 1.04 µs          |
| p99            | 3.4 µs         | 3.2 µs           |
| p99.9          | 4.8 µs         | 4.5 µs           |
| p99.99         | 10.8 µs        | 11.1 µs          |
| slowest decode | 26.7 µs        | 27.0 µs          |

* The two match to the counter's resolution (42 ns) at the median and within
  6% elsewhere, trading places: once interrupts are masked, neither kernel
  adds measurable time to a decode. The decoder machine code is identical
  (`libqecbench.a` is built from the same source for the same target).
* So any difference between operating systems lies around the decode: timer
  ticks, other interrupts, and handing syndromes from the core that
  receives them to the core that decodes. That is what streaming runs
  measure (below).

### Multicore streaming, krust vs tuned Linux

Syndromes arrive on a clock and several cores decode them: one core plays
the hardware, publishing a syndrome every period into a pool of 64 shots,
and three decoder cores pull shots from a shared lock-free queue; the
corrections are released in order. Latency counts from when each syndrome
was *due*, so a backlog counts as it would with real hardware. Krust
(`mstream`) and Linux (`bench --stream`) run the same code
([decoder/src/pool.rs](decoder/src/pool.rs),
[decoder/src/queue.rs](decoder/src/queue.rs)). Linux is tuned for its best
case: 5 CPUs, CPU 0 for its housekeeping, the producer and the three
decoder threads each on their own isolated CPU, `SCHED_FIFO`, `mlockall`.

Hardware virtualization, $d = 13$, $p = 5\%$, one syndrome every 4 µs,
100,000 shots, two alternating runs each:

|                       | krust             | tuned Linux        |
|-----------------------|-------------------|--------------------|
| latency, median       | 1.25 µs, 1.25 µs  | 1.25 µs, 1.58 µs   |
| latency, p99          | 4.2 µs, 4.4 µs    | 3.9 µs, 13.0 µs    |
| decode time, median   | 1.13 µs, 1.13 µs  | 1.13 µs, 1.21 µs   |
| interrupts on decoder cores | none (masked) | 1–3 per CPU per run |

* Krust and tuned Linux can't be told apart here. Linux's second run was
  slower throughout, but so was its decode time, pure computation on an
  isolated core that only 1–3 interrupts reached: the host, not Linux.
  Linux's isolation works: its timer ticked only on CPU 0.
* Tails (p99.9 and beyond) are not reported: under hardware virtualization
  they are dominated by macOS pausing QEMU's virtual CPUs, for up to
  several milliseconds, on every platform and with interrupts masked.
  They wait for the Raspberry Pi, along with long runs, where Linux's
  remaining interrupts and rare stalls would show if they matter.
* Handing a shot to another core through the queue costs about 0.1 µs (the
  latency median minus the decode median: 2–3 counter ticks). Two decoder cores double the
  throughput of one (emulated); three kept up with one syndrome per
  microsecond at $d = 13$ on average (hardware virtualization), with
  backlogs whenever the host paused a core.

### Earlier comparison, emulated

Before hardware virtualization, QEMU emulated the CPU (TCG), with an older
version of the decoder: three runs of 100,000 decodes on each platform.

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

Sparse cluster growth made the decoder 2.3x faster (median 16–17 µs $\to$ 7 µs in
QEMU, with identical corrections), and that is what made the gap visible:
Linux adds roughly the same 1–2 µs per decode either way, which was lost in
the noise when a decode took 16 µs.

These are emulated microseconds, so the sizes may not carry over to
hardware. Part of the 1–2 µs per-decode gap could come from differences
between the two builds or from how QEMU emulates Linux's memory mappings
rather than from the OS, and QEMU probably inflates the cost of the
interrupts behind Linux's stalls. The Raspberry Pi 4 port is for measuring
both on real hardware.

Since these runs, the decoder got faster again: each decode now touches only
the state near its defects instead of resetting whole-graph arrays. In QEMU,
alternating old and new runs, krust's mean went from 7.4–8.8 µs to 5.4 µs,
the median from 7–8 µs to 5 µs and p99 from 15–16 µs to 14 µs, with the same
893 failures; the fastest decode, with nothing to correct, from 3.3 to
0.5 µs.

Under emulation, comparisons stopped being able to tell platforms apart: at
$d = 31$ every platform had a median of 27–28 µs, and millisecond stalls
showed up even with interrupts masked, which no OS can cause. That is what
moved the measurements to hardware virtualization.

An earlier comparison, with the previous decoder, found stock Linux's p99.9
at 3–7x its median, against about 2.5x for tuned Linux and krust, so tuned
Linux is the baseline to beat.

Setup: QEMU `virt` on an M1 Mac. Emulated: GICv2, 2× Cortex-A57, the counter
advancing in 1 µs steps, so every time is rounded to a microsecond. Hardware
virtualization: GICv3 (the only one QEMU emulates under Apple's
hypervisor), the host's cores, a 24 MHz counter (42 ns per tick). Both:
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
  growth, and the whole decode against the original full-graph method
  (fresh workspace, full-scan growth, peeling over the whole graph); both
  originals are kept in the tests as references.

### Next

1. Real hardware: the same experiments on a Raspberry Pi 4 (Cortex-A72),
   krust against tuned Linux (and `PREEMPT_RT`), in long runs, reported as
   the fastest sustainable round rate, how often a correction misses a
   latency budget (1, 2, 5, 10 µs after its syndrome was due), and the
   worst stall, with its cause.
2. Measurement errors and sliding windows: syndromes as rounds, decoded in
   overlapping windows spread over the decoder cores. Plan:
   [docs/windows.md](docs/windows.md).
3. Syndromes in from a peripheral (SPI/GPIO) and decisions out on a pin,
   timed from outside with a logic analyzer.
4. PyMatching (sparse blossom) on krust, which needs a heap, floating point
   and a C++ runtime.


## Features

### Working:

* Exception handling
* GICv2 and GICv3 interrupt handling (timer, UART receive), the version
  detected at boot
* Timer tick on the EL1 virtual timer (as Linux and FreeRTOS), which runs
  natively under a hypervisor
* Memory management unit with identity mapping and caches
* Per-section memory permissions (W^X)
* Stack guard page
* Page allocator
* Dedicated decoder cores (1, 2 and 3, interrupts masked); cores 2 and 3
  wait with WFE between runs and are started only if the machine has them
* Shell commands:
    * Address peeking, poking, and translation
    * Memory layout
    * Allocate/free page
    * SMP info
    * Cross-core job round trip (`ping`)
    * Decoding runs (`decode`, `decode1`) and their histograms (`hist`)
    * Streaming runs (`stream`): core 0 publishes a syndrome every period,
      core 1 decodes them as they arrive; latency from when each syndrome
      was due to its correction (so a backlog counts, as it would with real
      hardware), decode time, and whether the producer kept to schedule
      (`hist latency`)
    * Multicore streaming runs (`mstream`): the same with 1–3 decoder
      cores pulling shots from a shared lock-free queue, and core 0
      releasing the corrections in order (`hist decoded`)
    * Sliding-window runs (`wstream`): core 0 publishes the rounds of a
      detector error model on a clock, and 1–3 decoder cores decode them
      window by window, each looking after 1–4 logical qubits (`3x2`: three
      cores with two each); latency from when a window's last round was due,
      and what it would have been with every round on time (`hist ontime`)
* Spin locks
* Job queue
* Union-find decoder [Delfosse & Nickerson 2021] for repetition and rotated
  surface codes (d ≤ 31), code-capacity noise, with sparse growth: each
  round touches only the frontiers of odd clusters, not the whole graph;
  and each decode touches only the state near its defects, putting back
  just that afterwards, so its cost follows the number of defects rather
  than the size of the graph
* Latency histograms (min, p50, p99, p99.9, p99.99, max), with a full
  CSV dump for plotting (`hist`)
* Untimed warm-up before every timed run
* Linux benchmark: the same decoder code under stock and tuned Linux
  ([bench/](bench/)), including multicore streaming (`--stream NS
  --decoders K`, the producer and each decoder thread on its own CPU)
* FreeRTOS benchmark: the same decoder machine code under FreeRTOS, in the
  same virtual machine, with a 1 kHz tick or interrupts masked, and
  streaming with a bare-metal producer on CPU 1
  ([bench/freertos/](bench/freertos/))
* Hardware virtualization on the Mac (`ACCEL=hvf`) for krust, Linux and
  FreeRTOS
* NuttX benchmark: the same decoder machine code under NuttX (SMP, decoder
  pinned to CPU 1, with a 1 kHz tick, tickless, or interrupts masked), in the
  same virtual machine ([bench/nuttx/](bench/nuttx/)); tested, not yet run on
  the Mac

### In progress:

* Raspberry Pi 4 port: entry at EL2, board addresses and timer frequency,
  cache maintenance when starting core 1
* Decoder: a more compact data layout (16-bit indices), which matters most
  on hardware, where it halves the cache footprint
* Measurement: one shared clock routine for both platforms, and cycle-counter
  timing for real hardware

### Planned:

* Streaming decoding: measurement errors and sliding windows
  ([docs/windows.md](docs/windows.md))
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
* `bench/freertos/`: the same experiment under FreeRTOS in QEMU
* `bench/nuttx/`: the same experiment under NuttX in QEMU
* `qecbench/`: the experiment as a C library (`libqecbench.a`), so other
  operating systems run the decoder krust runs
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
stream surf 13 50000 100000 1 10000   # streaming: one syndrome every 10 µs, core 0 -> core 1
mstream surf 13 50000 100000 1 4000 3 # the same with 3 decoder cores (SMP=4 bench/krust.sh)
```

These are the figure's arguments: every run must report 893 logical
failures.
Each run starts with 1,000 untimed warm-up shots (an optional sixth
argument changes the number).

The same experiment under Linux, in the same virtual machine:

```sh
bench/run.sh tuned surf 13 50000 100000 1 --dump | tee results/tuned-1.txt   # or stock, pinned, native
SMP=5 bench/run.sh tuned surf 13 50000 100000 1 --stream 4000 --decoders 3       # multicore streaming
```

And under FreeRTOS (the first run fetches FreeRTOS-Kernel):

```sh
bench/freertos/run.sh irqoff surf 13 50000 100000 1 --dump | tee results/freertos-irqoff-1.txt   # or tick
bench/freertos/run.sh tick surf 13 50000 100000 1 --stream 10000   # streaming
```

Under hardware virtualization on a Mac (QEMU with Apple's hypervisor:
the host's cores, and a GICv3, which krust detects at boot), prefix
`ACCEL=hvf` to any of the scripts; for krust, `bench/krust.sh` is
`make qemu` with that option:

```sh
ACCEL=hvf bench/krust.sh                                         # boot log: "GICv3 initialized."
ACCEL=hvf bench/freertos/run.sh irqoff surf 13 50000 100000 1    # "counter 24000000 Hz"
```

And under NuttX (the first run fetches and builds NuttX; setup in
[bench/nuttx/README.md](bench/nuttx/README.md)):

```sh
bench/nuttx/run.sh irqoff surf 13 50000 100000 1 --dump | tee results/nuttx-irqoff-1.txt   # or pinned, tickless, default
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
