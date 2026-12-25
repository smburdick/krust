# bench: the decoder experiment under an operating system

krust's `decode` command and this bench run **the same code**:
`decoder::sim::run` samples errors, decodes them with union-find, checks for a
logical failure and times every decode, then `decoder::hist::Histogram`
summarizes the timings. Both read the same clock, the ARM generic timer
(`CNTVCT_EL0`). The only thing that differs is what runs underneath: nothing
(krust) or an operating system.

So for the same arguments, **the failure count must match krust exactly**
(`surf 5 80000 100000 1` → 9874). If it doesn't, something other than the
platform changed. Only the latency histogram is allowed to differ, and that
difference is the measurement.

The same experiment also runs under FreeRTOS and NuttX: see
[freertos/README.md](freertos/README.md) and [nuttx/README.md](nuttx/README.md).

## Running

One-time setup on the Mac:

```sh
rustup target add aarch64-unknown-linux-musl   # static Linux binary; rust-lld links it
brew install qemu
```

Then, from the repository root:

```sh
bench/run.sh tuned                         # default experiment: surf 5 80000 100000 1
bench/run.sh stock surf 7 10000 100000 1   # any experiment krust's `decode` accepts
bench/run.sh native                        # this Mac, under macOS
```

Options go after the experiment: `--warmup N` (untimed shots before the
timed ones; default 1000, the same as krust) and `--dump` (the full
histogram, below).

The first QEMU run downloads Debian 13's arm64 installer kernel (36 MB) into
`target/linux-bench/`. `KERNEL=path` boots a different one.

## Modes

| mode     | where                        | scheduling                                                     |
|----------|------------------------------|----------------------------------------------------------------|
| `native` | this machine, its own OS     | whatever the OS does                                           |
| `stock`  | Linux in QEMU (`make qemu`'s machine) | default; the bench may move between CPUs              |
| `pinned` | Linux in QEMU                | pinned to CPU 1                                                |
| `tuned`  | Linux in QEMU                | CPU 1 isolated: `isolcpus=nohz,domain,managed_irq,1 nohz_full=1 rcu_nocbs=1 irqaffinity=0`; pinned there, `SCHED_FIFO`, `mlockall`, RT throttling off |

The QEMU modes use the same virtual machine as `make qemu`: `virt`, GICv2,
Cortex-A57, 2 CPUs. That's as close as emulation gets to "same chip,
different OS": the bench is `/init` in a tiny initramfs, so nothing else runs
in user space, and it powers the VM off when it finishes.

## Batches on the Raspberry Pi

`bench/batch.py` runs the streaming experiments on the Pi 4 unattended: krust
and Linux, several boots of each in random order, every histogram saved.

```sh
export KRUST_PI=user@raspberrypi.local            # your Pi, as ssh takes it; or --host each time
python3 bench/batch.py check                      # is everything set up?
python3 bench/batch.py run results/pi4/first      # krust, stock, tuned; 1M shots, a boot each
python3 bench/batch.py run results/pi4/first --boots 5   # four more of each
python3 bench/batch.py summary results/pi4/first  # a table, any time
python3 bench/compare.py results/pi4/first        # figures, any time
```

For sliding windows, give it a detector error model (made by
`tools/dem_export.py`) and the window's size:

```sh
python3 bench/batch.py run results/pi4/windows --dem d5r50.dem --window 5,5
```

That builds the DEM into krust and runs its `wstream` command, against
`bench --dem d5r50.dem --window 5 5 --stream NS` on Linux. A round arrives every
`NS` nanoseconds, each decoder core looks after a logical qubit of its own, and
the latency is from a window's last round being due until its correction is
committed. By hand, krust needs the file when it's built:
`KRUST_DEM=d5r50.dem make pi4`.

Each window is timed twice. `latency` is what happened. `ontime` is what it would
have been had every round been sent when it was due: the program that sends the
rounds stands in for hardware, and Linux can hold it up, which wouldn't happen to
the real thing. So a slow window that `latency` has and `ontime` hasn't was not
the decoder's doing. `summary` and `compare.py` show the second with `--metric
ontime`; logs from before December 23, 2026 don't have it.

By default there are two decoder cores with one logical qubit each. `--decoders 3`
adds the third core, and `--qubits 2` gives each core two logical qubits, whose
windows it decodes in turn:

```sh
python3 bench/batch.py run results/pi4/3x2 --systems krust,nohz --boots 1 \
    --dem d5r50.dem --window 5,5 --decoders 3 --qubits 2
```

`--all-qubits 7` is for numbers that the cores can't share out evenly.

With three decoder cores, the program that sends the rounds has to share core 0
with Linux, and can't be given priority over it (it never sleeps, so Linux would
stop). On krust it has core 0 to itself. Rounds are therefore late on Linux now
and then, which `latency` counts and `ontime` doesn't: compare `ontime`.

The times say how long a window takes. To see why, count what the processor did:

```sh
python3 bench/batch.py run results/pi4/counts --systems krust,tuned --boots 1 \
    --dem d5r50.dem --window 5,5 --periods 100 --count
```

`summary` then also shows, per window, cycles, instructions, and misses of the
caches, the data TLB and the branch predictor: the same events on both systems
(`decoder/src/counters.rs`). The counts take in everything a decoder core did
between the first and the last window, so give it rounds faster than it can
decode them (`--periods 100`), or it counts its own waiting as well. Don't use the
latencies of such a run. On Linux the counts include the kernel's work on those
cores. By hand: `wstream 100000 1 100 5 5 2 1000 count` on krust, and `--count` on
the bench.

Decoder cores could help each other out, if a logical qubit's next window may be
decoded on another core. What does such a move cost?

```sh
python3 bench/batch.py run results/pi4/move --systems krust,nohz \
    --dem d5r50.dem --window 5,5 --periods 10000,2000 --move
python3 bench/moves.py results/pi4/move
```

Before each window, at random, the qubits stay where they are or change cores, and
the two kinds of window are timed apart (`decoder/src/moving.rs`; `wstream ... 1000
move` on krust and `bench --move`).

It costs little, so let them. These build krust and the bench in another way each, and
so each needs a directory of its own:

```sh
for s in pinned shared urgent; do
  python3 bench/batch.py run results/pi4/d7-$s --systems krust,nohz-bare \
      --dem d7r50.dem --window 7,7 --periods 2000 --decoders 3 --qubits 2 --sched $s
done
python3 bench/batch.py summary results/pi4/d7-shared --metric reaction
```

* `pinned`: every core has its own qubits, as without `--sched`.
* `shared`: any free core takes the window that has been due the longest
  (`decoder/src/shared.rs`).
* `urgent`: the same, but one shot in eight is urgent and goes first, as if a logical
  gate were waiting for it. All three time the last windows of the same shots apart,
  as `reaction`.

`--noisy 3` gives qubit 0 three times the errors. `--colors` gives each of krust's
decoder cores a quarter of the L2 cache. To build krust alone, `make` takes the same
choices: `make pi4 DEM=d7r50.dem SCHED=shared NOISY=3 COLORS=1 LARGE=1`.

`--stagger` lets each qubit begin a few rounds after the one before, so that their
windows fall due one after the other. By default all fall due at once, the worst case.

`--replay MINUTES`, instead of `--n`, looks for the rarest delays. It draws only a few
thousand shots and streams them over and over:

```sh
python3 bench/batch.py run results/pi4/soak --systems krust,nohz-bare --decoders 3 \
    --qubits 2 --dem d7r48.dem --window 7,7 --periods 2575 --replay 60
python3 bench/batch.py summary results/pi4/soak
```

Every window comes back thousands of times. The shortest it ever took is what decoding
it needs, and what it takes beyond that is the system's doing. Whatever holds a window up
for over 0.1 ms is listed as a stall, with the time it happened. The number of logical
failures means nothing in a replay, but must still be the same on both systems.

Two systems a few per cent apart may differ only in where their tables happen to lie in
memory. Linux gives the bench new pages on every boot, so its boots show how much that
matters. krust has the same layout each time, unless it's told otherwise:

```sh
python3 bench/batch.py run results/pi4/d11-shift --systems krust --boots 10 \
    --dem d11r43.dem --window 11,11 --periods 2600 --layout shift
```

`shift` moves each table in one piece, as if krust had been built a little differently;
`scatter` puts every page somewhere else, as Linux does. If the averages of ten boots lie
further apart than krust and Linux do, the difference between the two says nothing.

A quiet machine flatters the decoders. What if something else runs, too?

```sh
python3 bench/batch.py run results/pi4/d9-busy --systems krust,nohz \
    --dem d9r35.dem --window 9,9 --periods 3000,1500 --busy
python3 bench/batch.py run results/pi4/d9-work --systems krust,nohz,nohz-work \
    --dem d9r35.dem --window 9,9 --periods 3000,1500
```

`--busy` gives the core that is left over the worst neighbour we could think of, the
same one on krust and Linux (`decoder/src/load.rs`): it shows what sharing the L2 cache
and the memory costs. `nohz-work` is Linux with ordinary programs on core 0 instead,
which also keep the kernel busy; krust has nothing like it. `nohz-bare` is the opposite:
no desktop, services or timers either. Before and after the runs of each boot,
`boots.jsonl` notes what else was running (`others`). `--clock 600` runs the cores
of either system more slowly, but not the memory. `--large` builds both with
tables eight times as large, for up to distance 25.

A core that stops for a millisecond once in an hour won't show in a run of a few
minutes. To look for that, don't decode at all:

```sh
python3 bench/batch.py run results/pi4/noise --noise 1200 --boots 3 \
    --systems krust,tuned,nohz-off,nohz
python3 bench/noise.py results/pi4/noise
```

For 20 minutes in each boot, every decoder core reads the clock over and over, and
notes each time two readings are 500 ns or more apart (`decoder/src/noise.rs`; the
same code on both, `noise 1200` on krust and `bench --noise 1200` on Linux).
`noise.py` shows how many such gaps there were an hour and draws them by length. It
also lists the longest: when they began, whether they hit several cores at the same
moment, and on Linux whether another task ran meanwhile or the kernel itself did
something. If a system had none, the table gives the rate that rules out: `< 3/T` an
hour after T hours. What this can't see is a core that keeps running, but slower.

It drives Linux over SSH and krust over the serial line, starting each through
`tryboot.txt`, so the Pi's own `config.txt` and `cmdline.txt` stay as they are
and a power cycle always brings its usual Linux back. If it stops, the same
command continues. `python3 bench/batch.py run --help` lists the options;
`LINUX` at the top of the script is the list of Linux setups. Keep the Mac
plugged in with its lid open. `bench/test_batch.py` tests it without a Pi.

`bench/compare.py` draws, into the same directory, `overview.png` (median, p99,
p99.99 and slowest sample of every system) and, for each period,
`latency-<period>ns.png`: a histogram per system and all their tails.

`bench/sharing.py` compares ways to share the decoder cores. Give it a directory for
each `--sched`, and if you like, several for different numbers of qubits:

```sh
python3 bench/sharing.py results/pi4/pool/*
```

It prints a table, and draws the tail of all windows and that of urgent shots, and how both
grow with the number of qubits. `bench/test_sharing.py` tests it.

## Warm-up

Both krust and the bench run 1000 untimed shots before the timed ones
(`warmup=` in the first output line). Without them, the first timed
decodes pay one-time costs: QEMU translating the decoder's code, caches
and branch predictors filling on hardware, page faults under Linux. That
lands in the tail of the histogram and measures start-up, not the
platform. It also made comparisons unfair: every Linux run is a fresh
boot, while a krust session that has already run a decode is warm.

Warm-up shots use their own random stream, so failure counts are the same
for any warm-up (`--warmup 0` reproduces the old behaviour).

Streamed windows (`--stream` with `--window`, `wstream` on krust) come in
batches, and between two batches the next shots are drawn, which empties the
decoder's caches. So there every batch begins with the warm-up shots, up to a
quarter of the batch, and the output has a line that says how many: `batches:
up to 744 shots, of which the first 186 aren't recorded`. Logs without that line
are from before, when only the first batch was warmed up. Their medians are
fine, but close to full load the slow start of each batch is a good part of
their p99 and beyond.

## Histograms for plotting

The summary is percentiles; for the whole distribution, add `--dump`
here, or type `hist` in krust after a `decode`/`decode1`. Both print the
same block, one CSV line per non-empty bucket:

```
histogram decode: <samples> samples, counter <Hz> Hz
lo_ticks,hi_ticks,count
<lo>,<hi>,<count>
...
end histogram
```

Every sample in a line took between `lo_ticks` and `hi_ticks` inclusive
(the same value below 1024 ticks; above, buckets are up to 1.6% wide).
To save a Linux run: `bench/run.sh tuned surf 13 50000 100000 1 --dump | tee tuned-1.txt`.

## Reading the output

The first lines match krust's `decode` output line for line. Times below
1024 ticks are exact; above that the histogram uses log-scaled buckets, and
values marked `~` are upper bounds within 1.6%. After them, the bench
reports what the OS did during the run:

- **CPU at start/end:** whether it stayed put.
- **context switches:** involuntary ones mean the scheduler took the CPU away.
- **interrupts during run, per CPU:** the most direct evidence. On `stock`,
  expect timer ticks (`arch_timer`) and IPIs on whichever CPU ran the bench.
  On `tuned`, CPU 1 should be close to silent.

## Caveats (say these out loud when showing numbers)

- **QEMU is an emulator.** Absolute times are emulation speed, not Cortex-A57
  speed, and the macOS host's scheduler adds its own noise to every mode,
  krust included. Compare *modes*, not absolute nanoseconds. Real numbers
  come from the Pi.
- Ticks are comparable between krust and the QEMU modes (same 62.5 MHz virtual
  counter). `native` on Apple silicon counts at 24 MHz, so compare it in ns.
- `stock`/`pinned`/`tuned` use a stock distro kernel. A `PREEMPT_RT` kernel is
  the obvious next configuration.

## Troubleshooting

- **Linking fails** for `aarch64-unknown-linux-musl`: `run.sh` links with
  `rust-lld`, which ships with Rust, and Rust's own copy of musl (override with
  `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=...`). That combination is untested on this Mac so far:
  if it fails, the error message says which piece is missing.
- **QEMU prints nothing:** drop `quiet` from the `-append` line in `run.sh` to
  see the kernel boot log.
