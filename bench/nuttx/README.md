# The decoder experiment under NuttX

[NuttX](https://nuttx.apache.org/) is a small POSIX real-time OS. Running
the decoder experiment under it answers the question a comparison of krust
with Linux leaves open: is krust's advantage specific to krust, or does any
small RTOS get it?

It complements the [FreeRTOS benchmark](../freertos/README.md). FreeRTOS
runs on one core with no C library. NuttX runs on both cores (SMP), with a
C library, a POSIX layer, and either a 1 kHz tick or none, so it can pin
the decoder to a core of its own and measure what the tick costs there.

The comparison is meant to be as tight as the one with Linux:

* **Same machine.** QEMU `virt` exactly as `make qemu` sets it up: GICv2,
  2× Cortex-A57, 128 MB, booted at EL1.
* **Same decoder machine code.** The experiment is `libqecbench.a` (the
  [qecbench](../../qecbench) crate, a C interface to `decoder::sim`), built
  for krust's target (`aarch64-unknown-none-softfloat`) with krust's compiler
  settings. Before it is linked into NuttX, every symbol except the
  `qecbench_*` interface is made private, so the decoder keeps the same
  `memset`/`memcpy` it has in krust, and NuttX keeps its own C library.
  The Linux bench, by contrast, is compiled for Linux and uses musl.
* **Same clock.** The library reads `CNTVCT_EL0` itself, as krust does.
* **Same output.** `qecbench` prints krust's `decode` lines, and with
  `--dump` the same histogram block, so [plot.py](../plot.py) reads it. The
  failure count must match krust's (`surf 13 50000 100000 1` → 893).

## Running

One-time setup on the Mac:

```sh
brew install --cask gcc-aarch64-embedded   # aarch64-none-elf-gcc (or: brew install aarch64-elf-gcc)
brew install make discoteq/discoteq/flock  # GNU make 4, flock (NuttX's build uses both)
pip3 install kconfiglib                    # NuttX's configuration tool; put its scripts on PATH
```

(Plus what krust already needs: Rust with `aarch64-unknown-none-softfloat`,
and QEMU.) Then, from the repository root:

```sh
bench/nuttx/run.sh irqoff surf 13 50000 100000 1 --dump | tee results/nuttx-irqoff-1.txt
```

The first run clones NuttX and nuttx-apps (release `nuttx-13.1.1`, about
600 MB) into `target/nuttx-bench/` and builds them, which takes a few
minutes. Later runs rebuild only what changed. The script boots NuttX, types
the command at its shell, and powers the machine off when the run is done.

## Modes

| mode       | NuttX build | where the decoder runs                                         |
|------------|-------------|----------------------------------------------------------------|
| `default`  | 1 kHz tick  | as an app runs out of the box: priority 100, CPU chosen by the scheduler |
| `pinned`   | 1 kHz tick  | CPU 1, `SCHED_FIFO` at the highest priority (255)              |
| `tickless` | tickless    | CPU 1, `SCHED_FIFO` 255                                        |
| `irqoff`   | 1 kHz tick  | CPU 1, `SCHED_FIFO` 255, interrupts masked on CPU 1 for the whole run: krust's `decode1` conditions |

Before starting, `qecbench` moves itself to CPU 1 and checks that it got
there: NuttX 13.1 records a new affinity mask at once but only moves a
running task when it next blocks, so `qecbench` sleeps 1 ms at a time
until the move has happened. If pinning or `SCHED_FIFO` fails, it prints
`FAILED` and doesn't run, rather than producing results labelled with a
configuration they didn't have. The line `qecbench: ran on CPU 1 (start) /
1 (end)` confirms where the decodes ran.

`irqoff` against krust isolates what's left once no OS code runs during the
decode: the build, and the state the OS leaves the machine in (page tables,
caches). `pinned` against `irqoff` measures the cost of the timer tick.
`tickless` shows how much of that a tickless kernel removes. `default` is
what most people would deploy.

Options after the experiment are passed to `qecbench`: `--warmup N`,
`--dump`. Environment overrides: `CROSSDEV` (toolchain prefix),
`NUTTX_TAG`, `ACCEL=hvf` (see below), `MEM`, `QEMU_EXTRA`, `TIMEOUT`.

## Measuring the emulator's share

`ACCEL=hvf bench/nuttx/run.sh ...` runs the same NuttX image on the Mac's
own cores through Apple's hypervisor (`-accel hvf -cpu host`), instead of
emulating a Cortex-A57. The counter then is the Mac's real 24 MHz counter,
so compare in nanoseconds, not ticks. Comparing the same mode under TCG and
under hvf shows how much of the latency, and of the tail, the emulator adds.

## What's in this directory

* `run.sh`: fetches, configures and builds NuttX with the app, boots it in
  QEMU and drives its shell.
* `console.py`: types a command at NuttX's shell over QEMU's serial
  console, copies the output (minus terminal escape codes), powers off.
* `defconfig`: the NuttX configuration. It is `qemu-armv8a:nsh_smp`
  changed to match krust's machine and to be a production build: `-O2`, no
  debug assertions, no coverage instrumentation (which `nsh_smp` applies to
  the whole OS), PSCI through `hvc` (what `ARCH_CHIP_QEMU_WITH_HV` selects,
  needed when booting at EL1), and the shell waiting for programs to finish.
* `qecbench/`: the NuttX app (Kconfig, Makefiles, and `qecbench_main.c`,
  which also builds on Linux and macOS for testing the library:
  `cc -I qecbench bench/nuttx/qecbench/qecbench_main.c target/release/libqecbench.a`).

## Caveats

* Everything in [bench/README.md](../README.md#caveats-say-these-out-loud-when-showing-numbers)
  about QEMU applies here too.
* NuttX's own code is compiled with GCC, krust's and the decoder with rustc.
  That only matters for the OS paths (interrupt entry, the scheduler), which
  is what the comparison is about.
* `--irqoff` masks interrupts on CPU 1 only. NuttX's other CPU keeps
  running; if it needs CPU 1 (to reschedule, say) it waits until the run is
  over.
* Tested so far by building with a native GCC in an AArch64 Linux VM and
  running under QEMU 6.2 there (all four modes: 893 failures, decoder on
  the requested CPU), not yet with the macOS toolchain or with `ACCEL=hvf`.
