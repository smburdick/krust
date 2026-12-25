# Krust

A fault-tolerant quantum computer needs a classical computer beside it that
decodes its errors as they happen. On superconducting qubits a round of
measurements arrives about every microsecond, and corrections that come late
hold up the computation. Software decoders usually run under Linux, which now and
then takes a core away from its program: for a timer tick, an interrupt, or
another task.

Krust is a small AArch64 kernel that never does. It boots on a Raspberry Pi 4,
gives three of the four cores to a union-find decoder with interrupts off, and
measures how long every single correction takes. The same decoder, compiled from the
same source, runs under Linux on the same board, so whatever differs is the
operating system's doing.

**The question so far: how much of a decoder's tail latency comes from the
operating system? The question next: when decoder cores are shared between logical
qubits, how should they be scheduled?**

## What we know so far

A Raspberry Pi 4 (4x Cortex-A72 at 1.5 GHz, no fan). Rotated surface code memory
experiments with circuit-level noise of 0.1%, decoded in sliding windows: `d` rounds to
commit and `d` more to look ahead. One core plays the quantum computer and sends a round
every period. Two decoder cores look after a logical qubit each. Latency counts from
when a window's last round was *due*. Every boot has new errors, the same for both
systems.

"Linux" is our own build of Raspberry Pi's kernel 6.18 with the timer tick off on the
decoder cores (`nohz_full`), everything else kept off them (`isolcpus`), real-time
priority and locked memory ([bench/linux/](bench/linux/)).

Latency in µs, averaged over the boots:

| Distance | Round every | Core busy | System | Boots | p50 | p99 | p99.9 | p99.99 |
|----------|-------------|-----------|--------|-------|-----|-----|-------|--------|
| 5  | 1 µs   | 36% | krust | 10 | 1.8  | 10.5 | 20.2 | 29.6 |
|    |        |     | Linux | 10 | 1.8  | 10.4 | 20.0 | 29.4 |
| 7  | 1.5 µs | 43% | krust | 3  | 4.8  | 17.8 | 31.4 | 49.4 |
|    |        |     | Linux | 3  | 4.7  | 17.5 | 31.0 | 48.4 |
| 9  | 1.5 µs | 57% | krust | 10 | 10.4 | 32.0 | 51.8 | 76.3 |
|    |        |     | Linux | 10 | 10.4 | 32.8 | 55.3 | 81.3 |
| 11 | 3 µs   | 54% | krust | 3  | 23.8 | 51.3 | 77.8 | 106.3 |
|    |        |     | Linux | 3  | 24.8 | 53.3 | 77.4 | 104.7 |

* **Linux with the tick off is as fast as krust.** At distances 5 to 9 their average decode
  times are within 2% of each other. At distance 11 Linux takes about 3% longer (slower on all
  nine boots in two batches), though the tails are still about even.
* **Most of that 3% is cache misses.** At distance 11 the decoder no longer fits in the 1 MB of L2 cache.
  Per window, krust misses it 145 times on every boot, Linux 164 to 183 times, and more misses
  mean slower decoding (`--count`, six boots each). Instructions, TLB misses and mispredicted
  branches are within 1%. At distance 5 there are no L2 misses to speak of.
* **Krust repeats itself.** From one boot to the next, krust's average decode time varies by
  about 0.1%, Linux's by about 1%, ten times as much, at every distance we tried. At distance
  9 (ten boots) Linux's fastest and slowest boots are 4% apart. We suspect which
  physical pages the program gets, and so which parts of the cache it uses. Linux decides
  that anew at every boot, and krust always gives the same ones. Not tested directly yet.
* **The tick matters, a little.** With the tick on, the same Linux kernel takes a decoder core
  away 900,000 times an hour, for up to 77 µs, 0.07% of the time in all. With it off: once in
  an hour, for 9 µs, all three cores together. Krust: never in 40 minutes (`noise`).
* **Most of the tail is the decoder itself.** Some windows hold more errors than others and
  take longer, and the ones behind them wait. A model that knows only the decode times
  predicts p99 and p99.9 within 7% up to a load of 60%, on both systems (`bench/tail.py`).
* **Moving a logical qubit to another core is cheap**: 85 ns at distance 5, 120 at 7,
  185 at 9 and about 300 at 11, on both systems. That is 1 to 4% of a window, so
  cores that help each other out look worthwhile.
* **One Pi looks after six logical qubits**, two on each of three cores: at distance 5 with a
  round every 1 µs (p99.99 60 µs on krust, 63 on Linux), at distance 7 every 2 µs (79 and 81).
  Distance 7 every 1.5 µs works too, but the cores are 86% busy and p99.99 goes to 170 to 190 µs.
* **One core keeps up with a round every microsecond up to distance 7.** A logical qubit that
  never stops costs a core 1.16 µs per round at distance 9 and 2.2 µs at distance 11.

What to be careful with:

* **Runs close to full load** (distance 9 at 1 µs, distance 11 at 2 µs) have a p99 that is
  probably too high, on both systems. Shots come in batches, and we think that each batch
  started with cold caches. Since commit "Warm up at the start of every batch", those shots
  aren't recorded. The table above is from before, at loads where it makes little difference.
* **Two builds.** Distances 9 and 11 ran on a build with larger tables than distances 5 and 7. That
  costs both systems about 2% at distance 9, so compare systems within a row, not times across.
* **Three decoder cores under Linux** leave no core for the program that sends the rounds: it
  shares core 0 with Linux and is up to 3.3 ms late. Compare `ontime` there, not `latency`, as
  the numbers for six qubits above do.
* **One board, one decoder, simulated errors.** Union-find also makes more logical errors than
  matching: 1.6, 2.1 and 2.7 times as many as PyMatching at distances 5, 7 and 9 (200,000
  shots, 0.3% noise).

Earlier comparisons in QEMU, with FreeRTOS and NuttX too, are in [results/](results/). They came
to the same: once interrupts are off, nobody adds measurable time to a decode.

## What's in krust

* Boots in QEMU (`virt`, `raspi4b`) and on a Raspberry Pi 4, with a shell on the serial port
* Identity-mapped MMU with caches, no page both writable and executable, a guard page under
  the boot core's stack, and a page allocator that can color pages by L2 cache set (coloring
  has been off in every result above; `make COLORS=1` turns it on)
* GICv2 and GICv3, found at boot; a 1 Hz tick on core 0; none on cores 1 to 3, which wait
  for work with interrupts masked
* The decoder: union-find [Delfosse & Nickerson 2021] for repetition and rotated surface codes,
  and for any detector error model exported from Stim, whole or in sliding windows. The work
  follows the number of errors, not the size of the graph. No allocation, and no floating
  point while decoding
* Lock-free queues between cores, and latency histograms with percentiles up to p99.99

Commands (`help` lists the rest):

| Command | What it measures |
|---------|------------------|
| `decode`, `decode1` | decoding alone, shot by shot, on core 0 or 1 |
| `stream` | shots on a clock, core 0 to core 1 |
| `mstream` | the same with 1 to 3 decoder cores sharing the shots |
| `wstream` | rounds on a clock, decoded in sliding windows; `3x2` is three cores with two logical qubits each |
| `wstream ... move` | the cost of moving a logical qubit between cores |
| `wstream ... busy` | the same decoding next to a core that keeps the L2 cache and the memory busy |
| `noise` | whether anything ever stops a core |
| `hist` | the last run's whole histogram, as CSV |

## Layout

* `kernel/`: krust itself. `kernel/smoke.py` and `kernel/integ.py` test it in QEMU
* `kcore/`: the parts of the kernel that can be tested on the host
* `decoder/`: the decoder, the codes, the noise and the streaming runs (`no_std`, shared by
  everything below)
* `bench/`: the same experiments as a Linux program, and the scripts that run batches on the Pi,
  plot them and predict them. [bench/README.md](bench/README.md) has the details
* `bench/linux/`: our Linux kernels. `bench/freertos/`, `bench/nuttx/`: the same under FreeRTOS
  and NuttX, with the decoder as a C library from `qecbench/`
* `tools/dem_export.py`: from Stim to a file that the decoder reads
* `results/`: figures and logs of the QEMU runs. Logs from the Pi aren't in the repository

## Building and running

You need `rustc` with the `aarch64-unknown-none-softfloat` target, `clang` (for `boot.S`),
`aarch64-elf-gcc` and `aarch64-elf-binutils` (Homebrew has them) and `qemu-system-aarch64`. The
bench needs the target `aarch64-unknown-linux-musl`, and the scripts Python 3 with the
packages in `requirements.txt`.

In QEMU:

```sh
make qemu
```

```
krust> decode1 surf 13 50000 100000 1     # code, distance, errors per million, shots, seed
krust> mstream surf 13 50000 100000 1 4000 3    # a shot every 4 µs, three decoder cores
```

Both must report 893 logical failures. So must every other platform: the same arguments
always mean the same errors. QEMU's times mean nothing.

Sliding windows need an experiment, which is built into the kernel:

```sh
python3 tools/dem_export.py --distance 5 --rounds 50 --p 0.001 -o d5r50.dem
KRUST_DEM=d5r50.dem make qemu
```

```
krust> wstream 1000 1 30000 5 5 2       # shots, seed, ns per round, commit, look ahead, cores
```

On the Raspberry Pi, one script builds everything, boots krust and Linux in turn, and collects
the logs. The Pi's own system stays as it is. What it needs is in
[bench/README.md](bench/README.md#batches-on-the-raspberry-pi):

```sh
export KRUST_PI=user@raspberrypi.local            # your Pi
python3 bench/batch.py check
python3 bench/batch.py run results/pi4/d9 --dem d9r35.dem --window 9,9 \
    --periods 3000,1500 --systems krust,nohz --boots 3
python3 bench/batch.py summary results/pi4/d9     # a table
python3 bench/compare.py results/pi4/d9           # figures
python3 bench/tail.py results/pi4/d9              # what the model says
```

## Tests

```sh
cargo test --workspace --exclude krust            # decoder, bench, kcore
python3 -m unittest discover -s bench             # the scripts
make && python3 kernel/smoke.py                   # krust in QEMU, every command

# krust and the bench on the same experiment: must agree on every logical failure
cargo run --release -p bench --example surface_dem -- 5 14 0.02 > small.dem
KRUST_DEM=small.dem make && cargo build --release -p bench
python3 kernel/integ.py small.dem
```

Checks of the decoder that don't share its code:

* An exact minimum-weight decoder, written separately from the textbook definition
  ([bench/mwpm_check.py](bench/mwpm_check.py)), went over all 100,000 shots of `surf 13 50000`.
  Every union-find correction was valid. It failed 893 times, the exact decoder 468.
* Every pattern of up to (d − 1)/2 errors is corrected, as union-find guarantees: all of them at
  small distances, hundreds of thousands of the worst at larger ones
  ([bench/examples/lowweight.rs](bench/examples/lowweight.rs)). The same holds with measurement
  errors, in windows of several shapes (`decoder/src/window.rs`).
* The threshold is between 9.5% and 10%, close to the 9.9% that Delfosse and Nickerson report for
  the toric code.

## Next

1. Run distance 9 at 1 µs with and without the new warm-up, to settle the cold start.
2. A qubit that never stops, in place of batches of shots.
3. A shared scheduler: any decoder core takes whichever qubit's window is most urgent. Compare it
   with fixed cores, on krust and on Linux.

## AI usage disclosure

This work was conducted with assistance from Claude Code and ChatGPT.

## License

Licensed under the Apache License, Version 2.0. See LICENSE.

## References

* GPT-6.2-Astra and R. Li, "Practical Streaming Decoding of Surface Codes on a Single CPU," [arXiv:2612.16049](https://arxiv.org/abs/2612.16049) (2026).
* M. Ye, A. Maksymov and N. Delfosse, "Real-Time Decoder for a MegaQuOp Quantum Computer Using a Single CPU," [arXiv:2608.25027](https://arxiv.org/abs/2608.25027) (2026).
* L. Lao et al., "Real-time decoding of quantum error correction codes using high-performance computing," [arXiv:2608.03948](https://arxiv.org/abs/2608.03948) (2026).
* Y. Chen et al., "Real-Time Quantum Error Correction System Stack: Architecture, Algorithms, and Engineering Practice," [arXiv:2605.30765](https://arxiv.org/abs/2605.30765) (2026).
* Google Quantum AI and Collaborators, "Quantum error correction below the surface code threshold," Nature (2025), [arXiv:2408.13687](https://arxiv.org/abs/2408.13687).
* L. Skoric et al., "Parallel window decoding enables scalable fault tolerant quantum computation," Nature Communications (2023), [arXiv:2209.08552](https://arxiv.org/abs/2209.08552).
* F. Battistel et al., "Real-Time Decoding for Fault-Tolerant Quantum Computing: Progress, Challenges and Outlook," [arXiv:2303.00054](https://arxiv.org/abs/2303.00054) (2023).
* O. Higgott and C. Gidney, "Sparse Blossom: correcting a million errors per core second with minimum-weight matching," Quantum 9, 1600 (2025), [arXiv:2303.15933](https://arxiv.org/abs/2303.15933).
* N. Delfosse and N. H. Nickerson, "Almost-linear time decoding algorithm for topological codes," Quantum 5, 595 (2021), [arXiv:1709.06218](https://arxiv.org/abs/1709.06218).
* N. Delfosse, "Hierarchical decoding to reduce hardware requirements for quantum computing," [arXiv:2001.11427](https://arxiv.org/abs/2001.11427) (2020).
* F. Petrini, D. J. Kerbyson, and S. Pakin, "The Case of the Missing Supercomputer Performance: Achieving Optimal Performance on the 8,192 Processors of ASCI Q," SC '03, p. 55, 2003.
