#!/bin/sh
# Run the decoder experiment outside krust, for comparison with `decode`.
#
#   bench/run.sh <mode> [rep|surf <d> <p_ppm> <n> <seed>] [bench options]
#
# bench options as `bench` takes them, e.g. --dump, or --stream NS
# --decoders K for krust's mstream (see SMP below for the CPUs it needs).
#
# modes:
#   native  this machine, under its own OS (e.g. macOS on Apple silicon)
#   stock   Linux in QEMU, same machine as `make qemu`; default scheduling
#   pinned  as stock, but pinned to CPU 1
#   tuned   CPU 1 isolated (isolcpus, nohz_full, rcu_nocbs, irqaffinity=0),
#           pinned there, SCHED_FIFO, mlockall
#
# The experiment defaults to `surf 5 80000 100000 1`; krust gives 9874
# failures for it, and so must every mode here. Environment overrides:
#   KERNEL=path   AArch64 Linux kernel to boot (default: Debian's, fetched once)
#   MEM=256M      guest RAM (krust uses 128M; the bench needs ~10 KB of it)
#   SMP=2         CPUs (default 2, as `make qemu`). tuned isolates all but
#                 CPU 0. For --stream with K decoders give K+2: CPU 0 for
#                 Linux's housekeeping, CPU 1 for the producer (the test's
#                 stand-in for the hardware), CPUs 2..K+1 for the decoders
#   ACCEL=hvf     run on the Mac's own cores (Apple's hypervisor) instead of
#                 emulating a Cortex-A57; implies GIC=3
#   GIC=2|3       interrupt controller (default 2, as `make qemu`)
#   QEMU_EXTRA=   extra QEMU arguments
set -eu

MODE=${1:-}
if [ $# -gt 0 ]; then shift; fi
EXP=${*:-surf 5 80000 100000 1}

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
WORK=target/linux-bench
TARGET=aarch64-unknown-linux-musl
MEM=${MEM:-256M}
# Debian 13's installer kernel: a stock distro arm64 kernel (NO_HZ_FULL on).
# "current" moves with point releases, so the sha256 is printed every run.
KERNEL_URL=https://ftp.debian.org/debian/dists/trixie/main/installer-arm64/current/images/hd-media/vmlinuz

die() { echo "run.sh: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 not found${2:+ ($2)}"; }

case $MODE in
  native)
    exec cargo run -q -p bench --release -- $EXP ;;
  stock)
    KARGS=""
    BARGS="" ;;
  pinned)
    KARGS=""
    BARGS="--cpu 1" ;;
  tuned)
    SMP=${SMP:-2}
    if [ "$SMP" -gt 2 ]; then ISO=1-$((SMP - 1)); else ISO=1; fi
    KARGS="isolcpus=nohz,domain,managed_irq,$ISO nohz_full=$ISO rcu_nocbs=$ISO irqaffinity=0 nowatchdog nosoftlockup"
    BARGS="--cpu 1 --fifo --mlock" ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2 ;;
esac

need qemu-system-aarch64 "brew install qemu"
need python3
rustup target list --installed 2>/dev/null | grep -qx "$TARGET" ||
  die "missing Rust target: rustup target add $TARGET"

# -- 1. the kernel: Debian's arm64 netboot kernel unless KERNEL is set -----
mkdir -p "$WORK"
if [ -z "${KERNEL:-}" ]; then
  KERNEL=$WORK/linux
  if [ ! -s "$KERNEL" ]; then
    need curl
    echo "run.sh: fetching kernel (once): $KERNEL_URL" >&2
    curl -fL --progress-bar -o "$KERNEL.part" "$KERNEL_URL"
    mv "$KERNEL.part" "$KERNEL"
  fi
fi
[ -s "$KERNEL" ] || die "no kernel at $KERNEL"

bytes() { od -An -tx1 -j "$1" -N "$2" "$KERNEL" 2>/dev/null | tr -d ' \n'; }
if [ "$(bytes 0 2)" = "1f8b" ]; then          # gzip: unpack to a raw Image
  gunzip -c "$KERNEL" > "$WORK/Image"
  KERNEL=$WORK/Image
elif [ "$(bytes 56 4)" != "41524d64" ]; then  # raw arm64 Image has "ARM\x64" at 56
  if [ "$(bytes 4 4)" = "7a696d67" ]; then
    echo "run.sh: note: $KERNEL is an EFI zboot image; needs a recent QEMU" >&2
  else
    die "$KERNEL doesn't look like an arm64 kernel Image"
  fi
fi
if command -v shasum >/dev/null; then SUM=$(shasum -a 256 "$KERNEL"); else SUM=$(sha256sum "$KERNEL"); fi

# -- 2. the bench: a static binary, packed as /init in an initramfs --------
# Rust ships musl's C runtime for this target, and rust-lld (also shipped
# with Rust) can link it, so no cross toolchain is needed.
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-rust-lld} \
  cargo build -q -p bench --release --target "$TARGET"
python3 bench/mkcpio.py "$WORK/initramfs.cpio" "target/$TARGET/release/bench"

# -- 3. boot: the same machine as `make qemu` -------------------------------
# Under Apple's hypervisor QEMU can only emulate a GICv3.
if [ "${ACCEL:-}" = hvf ]; then CPU="-accel hvf -cpu host"; GIC=3; else CPU="-cpu cortex-a57"; GIC=${GIC:-2}; fi
echo "run.sh: mode $MODE, qemu $CPU, ${SMP:-2} CPUs, kernel sha256 ${SUM%% *}" >&2
echo "run.sh: booting Linux; the bench runs as init and powers off when done" >&2
exec qemu-system-aarch64 \
  -machine virt,gic-version=$GIC $CPU -smp "${SMP:-2}" -m "$MEM" \
  -display none -serial stdio -monitor none -no-reboot ${QEMU_EXTRA:-} \
  -kernel "$KERNEL" -initrd "$WORK/initramfs.cpio" \
  -append "console=ttyAMA0 quiet panic=-1 $KARGS -- $EXP $BARGS"
