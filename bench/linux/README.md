# Our own Linux kernels

Two questions need options that Raspberry Pi's kernels are built without:

| Kernel    | Raspberry Pi's options    | Added                                       |
|-----------|---------------------------|---------------------------------------------|
| `nohz`    | `bcm2711_defconfig`       | `CONFIG_NO_HZ_FULL`, tracers                |
| `nohz_rt` | `bcm2711_rt_defconfig`    | the same (their real-time kernel's options) |

The source is the release that the Pi's own kernel (6.18.65) was built from, and
the compiler has the same version (gcc 14.2.0). Both leave out about a thousand
modules for hardware a bare Pi 4 doesn't have (`fewer_modules.config`): they
would never be loaded, and take longest to build. That is one more reason for
the `nohz-off` control below.
The tracers (osnoise, timerlat, hwlat) do nothing until they're switched on.

`build.sh` builds one, on a Linux machine; it says what it needs. Then, with
`KRUST_PI` set to your Pi (`user@raspberrypi.local`):

```sh
scp target/linux-kernels/nohz.tar.xz "$KRUST_PI":
ssh -t "$KRUST_PI" 'tar xf nohz.tar.xz && sudo nohz/install.sh'
```

That puts it next to the Pi's own kernel, which stays the default.
`bench/batch.py` boots it, one boot at a time:

| `--systems`   | Kernel    |                                                           |
|---------------|-----------|-----------------------------------------------------------|
| `nohz-off`    | `nohz`    | set up like `tuned`, without `nohz_full=`. The control:   |
|               |           | `tuned` against this is what *our build* changes          |
| `nohz`        | `nohz`    | the tick stopped on cores 1 to 3                          |
| `nohz-contig` | `nohz`    | the same, with the decoder's tables in one piece of       |
|               |           | physical memory, as on krust (`bench --contiguous`)       |
| `nohz-work`   | `nohz`    | `nohz`, with ordinary work on core 0 meanwhile            |
| `nohz-rt`     | `nohz_rt` | `nohz` with PREEMPT_RT                                    |

If one doesn't boot, unplug the Pi and plug it back in: it comes up with its own
kernel. `sudo nohz/install.sh --remove` takes a kernel off the Pi again.

## What interrupts a core?

On one of these kernels, after `isolcpus=... nohz_full=1-3`:

```sh
sudo sh -c 'cd /sys/kernel/tracing && echo 1-3 > osnoise/cpus &&
  echo osnoise > current_tracer && sleep 10 && cat trace; echo nop > current_tracer'
```

Each line is a second on one core: the noise it saw, the longest single
interruption, and how many came from the hardware, NMIs, interrupts, softirqs and
threads.

## License

Linux is under the GPL, version 2, and so is a kernel built from it. If you give
someone the built kernel, give them the source too: this directory plus the tag
in `build.sh`. Nothing here is part of krust.
