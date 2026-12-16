#!/bin/sh
# Run the decoder experiment under FreeRTOS, in the same QEMU machine as
# krust (`make qemu`) and the Linux bench (bench/run.sh).
#
#   bench/freertos/run.sh <mode> [rep|surf <d> <p_ppm> <n> <seed>] [--dump] [--warmup N]
#                                [--stream PERIOD_NS]
#
# modes:
#   tick    the decoder in a FreeRTOS task at the highest priority, the
#           1 kHz tick interrupting it: FreeRTOS as it is normally used
#   irqoff  the same, with interrupts masked for the whole run: krust's
#           decode1 conditions
#
# --stream PERIOD_NS: krust's `stream` instead of `decode1`. CPU 1, bare
# metal outside FreeRTOS, publishes one syndrome every PERIOD_NS (0: as
# fast as they're taken) and the FreeRTOS task decodes them as they
# arrive, in the mode's conditions; reports latency (arrival to
# correction) as well as decode time.
#
# The experiment is libqecbench.a (the qecbench crate): the decoder built for
# krust's target with krust's compiler settings. The experiment defaults to
# `surf 5 80000 100000 1`; krust gives 9874 failures for it, and so must
# every mode here. As with Linux, the arguments travel on QEMU's -append,
# and the machine powers off when the run is done.
#
# The first run fetches FreeRTOS-Kernel (FREERTOS_TAG) into
# target/freertos-bench. Needs: qemu-system-aarch64, git, Rust with the
# target aarch64-unknown-none-softfloat, and an AArch64 bare-metal GCC
# (Homebrew's aarch64-elf-gcc, which krust's Makefile already uses, or
# Arm's aarch64-none-elf-gcc).
#
# Environment overrides:
#   CROSSDEV=prefix   toolchain prefix (default: aarch64-elf- if found,
#                     else aarch64-none-elf-)
#   FREERTOS_TAG=tag  FreeRTOS-Kernel release (default V11.3.3)
#   ACCEL=hvf         run on the Mac's own cores (Apple's hypervisor)
#                     instead of emulating a Cortex-A57; implies GIC=3
#   GIC=2|3           interrupt controller (default 2, as `make qemu`); 3
#                     builds FreeRTOS's GICv3 port (ARM_AARCH64_SRE)
#   CFLAGS_EXTRA=...  extra compiler flags (-DFREERTOS_DEBUG: assertions on)
#   QEMU_EXTRA=...    extra QEMU arguments
set -eu

MODE=${1:-}
if [ $# -gt 0 ]; then shift; fi
EXP=${*:-surf 5 80000 100000 1}

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
WORK=target/freertos-bench
TAG=${FREERTOS_TAG:-V11.3.3}
RUST_TARGET=aarch64-unknown-none-softfloat
SRC=bench/freertos

die() { echo "run.sh: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 not found${2:+ ($2)}"; }

case $MODE in
  tick)   BARGS="" ;;
  irqoff) BARGS="--irqoff" ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2 ;;
esac

need qemu-system-aarch64 "brew install qemu"
need git
need cargo
if command -v rustup >/dev/null 2>&1; then
  rustup target list --installed 2>/dev/null | grep -qx "$RUST_TARGET" ||
    die "missing Rust target: rustup target add $RUST_TARGET"
fi
if [ -z "${CROSSDEV+set}" ]; then
  if command -v aarch64-elf-gcc >/dev/null 2>&1; then CROSSDEV=aarch64-elf-
  else CROSSDEV=aarch64-none-elf-; fi
fi
CC=${CROSSDEV}gcc
need "$CC" "brew install aarch64-elf-gcc, or set CROSSDEV"

# -- 1. FreeRTOS-Kernel (once) ---------------------------------------------
K=$WORK/FreeRTOS-Kernel
if [ ! -d "$K/.git" ]; then
  echo "run.sh: fetching FreeRTOS-Kernel $TAG (once)" >&2
  mkdir -p "$WORK"
  rm -rf "$K.part"
  git -c advice.detachedHead=false clone -q --depth 1 --branch "$TAG" \
    https://github.com/FreeRTOS/FreeRTOS-Kernel.git "$K.part"
  mv "$K.part" "$K"
fi
have=$(git -C "$K" describe --tags --exact-match 2>/dev/null || echo unknown)
[ "$have" = "$TAG" ] || die "$K is at $have, not $TAG (move it away to refetch)"

# -- 2. the decoder library --------------------------------------------------
cargo build -q -p qecbench --release --target "$RUST_TARGET"
LIB=target/$RUST_TARGET/release/libqecbench.a

# -- 3. FreeRTOS + board support + the app, at -O2 (as Linux) ----------------
# -mgeneral-regs-only: no FP/SIMD, so FreeRTOS never needs to save FPU state
# (the decoder is softfloat, like krust). -DGUEST: the port's EL1 variant.
# There is no C library: memset and friends come from libqecbench.a.
if [ "${ACCEL:-}" = hvf ]; then GIC=3; else GIC=${GIC:-2}; fi
case $GIC in
  2) P=$K/portable/GCC/ARM_AARCH64; GICFLAG= ;;
  3) P=$K/portable/GCC/ARM_AARCH64_SRE; GICFLAG=-DGIC_V3 ;;
  *) die "GIC must be 2 or 3" ;;
esac
# (-Wno-cpp: the EL1 path's #warning that it is meant for Xen guests.)
CFLAGS="-O2 -g -ffreestanding -mcpu=cortex-a57 -mgeneral-regs-only
  -ffunction-sections -fdata-sections -DGUEST -Wall -Wno-cpp
  -I$SRC/include -I$SRC -Iqecbench -I$K/include -I$P $GICFLAG ${CFLAGS_EXTRA:-}"
OBJ=$WORK/obj
rm -rf "$OBJ"
mkdir -p "$OBJ"
for f in "$K/tasks.c" "$K/list.c" "$K/queue.c" "$K/portable/MemMang/heap_4.c" \
         "$P/port.c" "$P/portASM.S" "$SRC/start.S" "$SRC/main.c"; do
  $CC $CFLAGS -c "$f" -o "$OBJ/$(basename "$f").o" || die "compiling $f failed"
done
$CC -nostdlib -static -no-pie -Wl,--gc-sections -Wl,--build-id=none -T "$SRC/link.ld" \
  "$OBJ"/*.o "$LIB" -lgcc -o "$WORK/freertos.elf"

# -- 4. boot: the same machine as `make qemu`; arguments via -append --------
if [ "${ACCEL:-}" = hvf ]; then CPU="-accel hvf -cpu host"; else CPU="-cpu cortex-a57"; fi
echo "run.sh: FreeRTOS-Kernel $TAG, mode $MODE, GICv$GIC, qemu $CPU, toolchain $CC ($($CC -dumpversion))"
exec qemu-system-aarch64 \
  -machine virt,gic-version=$GIC $CPU -smp 2 -m 128M \
  -display none -serial stdio -monitor none -no-reboot ${QEMU_EXTRA:-} \
  -kernel "$WORK/freertos.elf" -append "$EXP $BARGS"
