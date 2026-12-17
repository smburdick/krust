# The decoder experiment under FreeRTOS

The Linux bench asks how much a general-purpose OS adds to decode latency.
This one asks the follow-up: is krust's result specific to krust, or does
any small real-time OS get it? [FreeRTOS](https://www.freertos.org/) is the
most widely used RTOS, and its kernel has a 64-bit Arm port
(`portable/GCC/ARM_AARCH64`).

It is set up the same way as the Linux bench:

* **Same machine.** QEMU `virt` as `make qemu` sets it up: GICv2,
  2× Cortex-A57, 128 MB, booted at EL1.
* **Same decoder machine code.** The experiment is `libqecbench.a` (the
  [qecbench](../../qecbench) crate, a C interface to `decoder::sim`), built
  for krust's target with krust's compiler settings. There is no C library:
  `memset`, `memcpy` and friends come from the Rust library, the same
  routines krust uses.
* **Same clock.** The library reads `CNTVCT_EL0` itself, as krust does.
* **Same interface.** The experiment goes in on QEMU's `-append` (FreeRTOS
  reads it from the device tree), the output matches the Linux bench's
  with `freertos:` for `bench:`, `--dump` prints the same histogram block
  for [plot.py](../plot.py), and the machine powers off at the end. The
  failure count must match krust's (`surf 13 50000 100000 1` → 893).

## Running

Nothing to install beyond what krust needs: QEMU, Rust with
`aarch64-unknown-none-softfloat`, and `aarch64-elf-gcc` (krust's Makefile
links with it). From the repository root:

```sh
bench/freertos/run.sh irqoff surf 13 50000 100000 1 --dump | tee results/freertos-irqoff-1.txt
bench/freertos/run.sh tick   surf 13 50000 100000 1 --dump | tee results/freertos-tick-1.txt
```

The first run clones FreeRTOS-Kernel (release `V11.3.3`) into
`target/freertos-bench/`. Each run rebuilds FreeRTOS (a few seconds) and
boots it.

## Modes

| mode     | what runs during the decodes                                              |
|----------|---------------------------------------------------------------------------|
| `tick`   | the decoder in a FreeRTOS task at the highest priority, the 1 kHz tick interrupting it: FreeRTOS as it is normally used |
| `irqoff` | the same, with interrupts masked for the whole run: krust's `decode1` conditions |

`irqoff` against krust compares two systems in which no OS code runs during
a decode, so what's left is the state each leaves the machine in. `tick`
against `irqoff` is the cost of the tick. The output reports the number of
timer ticks during the run (about one per millisecond in `tick`, none in
`irqoff`).

## Streaming (`--stream`)

`--stream PERIOD_NS` runs krust's `stream` command instead of `decode1`:
syndromes arrive on a schedule and the decoder has to keep up.

```sh
bench/freertos/run.sh irqoff surf 13 50000 100000 1 --stream 10000 | tee results/freertos-stream-irqoff-1.txt
bench/freertos/run.sh tick   surf 13 50000 100000 1 --stream 10000 | tee results/freertos-stream-tick-1.txt
```

CPU 1 plays the hardware. It is started with PSCI `CPU_ON`, runs bare metal
outside FreeRTOS (which only ever runs on CPU 0) with interrupts masked,
and publishes one syndrome every `PERIOD_NS` nanoseconds (0: as fast as
they're taken) into a 64-shot queue. The FreeRTOS task on CPU 0 decodes
them as they arrive, in the mode's conditions. Only the decoding side runs
under the OS being measured, as in krust (where core 0 produces and core 1
decodes). Both sides are `libqecbench.a`'s `qecbench_stream_*`, the same
`decoder::stream` code krust runs.

The output matches krust's `stream` (except the line naming the CPUs):
**latency** is from when a syndrome was due to its correction, so it
includes waiting behind earlier shots, and any wait for room in the queue
before it could be published (real hardware delivers on schedule whether
the decoder is ready or not); **decode** is the decode alone. The
producer line shows whether the hardware side itself kept to schedule.
`--dump` prints both histograms.

In `tick` mode a tick doesn't only delay the shot being decoded: the shots
that arrive meanwhile queue up behind it, so the tick shows up in the
latency tail far more than in the decode-time tail.

Environment overrides: `CROSSDEV` (toolchain prefix), `FREERTOS_TAG`,
`ACCEL=hvf` (the Mac's own cores through Apple's hypervisor instead of
emulation; untested), `CFLAGS_EXTRA` (`-DFREERTOS_DEBUG` turns FreeRTOS's
assertions on), `QEMU_EXTRA`.

## What's in this directory

* `run.sh`: fetches FreeRTOS-Kernel, builds it with the files below and the
  decoder library, boots it in QEMU.
* `main.c`: board support and the app: identity-mapped MMU with RAM
  write-back cacheable (as krust), GICv2, the tick on the virtual timer,
  PL011 output, PSCI power-off, the arguments from the device tree, the
  decoder task, and for `--stream` CPU 1's producer loop.
* `start.S`: entry points (CPU 0, and CPU 1 for `--stream`) and exception
  vectors (FreeRTOS's handlers for yields and interrupts; anything else is
  reported and powers off).
* `FreeRTOSConfig.h`: preemptive, 1 kHz tick, 32 GIC priority levels,
  assertions off (as in production; one of them reads a GIC register on
  every tick).
* `link.ld`, `include/`: memory layout (the image starts 2 MB into RAM,
  after the device tree QEMU puts there; a stack for each CPU), and the two C library headers
  FreeRTOS includes.

## Differences from krust worth knowing

* FreeRTOS runs on one core: the decoder is on CPU 0 and CPU 1 stays off.
  krust decodes on core 1 while core 0 sleeps; tuned Linux uses CPU 1.
* FreeRTOS's AArch64 port runs at EL1 through its "guest" variant, which the
  port marks as not fully tested (it was written for running under Xen).
* The MMU maps memory in 1 GB blocks; krust uses 4 KB pages with per-section
  permissions. Under QEMU this shouldn't matter; on hardware, TLB behavior
  differs.
* FreeRTOS's own code is compiled with GCC at `-O2`.
* Tested so far with a native Linux GCC and QEMU 6.2 (893 failures in both
  modes), not yet with the macOS toolchain.
