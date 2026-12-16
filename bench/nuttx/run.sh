#!/bin/sh
# Run the decoder experiment under NuttX, a real-time OS, in the same QEMU
# machine as krust (`make qemu`) and the Linux bench (bench/run.sh).
#
#   bench/nuttx/run.sh <mode> [rep|surf <d> <p_ppm> <n> <seed>] [--dump] [--warmup N]
#
# modes:
#   default   as NuttX runs an app out of the box: 1 kHz tick, priority 100,
#             on whichever CPU the scheduler picks
#   pinned    on CPU 1, SCHED_FIFO at the highest priority; tick still on
#   tickless  as pinned, on a tickless NuttX (CONFIG_SCHED_TICKLESS)
#   irqoff    as pinned, with interrupts masked on CPU 1 during the run:
#             the conditions of krust's decode1
#
# The decoder is libqecbench.a (the qecbench crate): built for krust's target
# with krust's compiler settings, its helper functions (memset, memcpy, ...)
# made private, so it runs the same machine code as in krust while NuttX
# keeps its own C library. The experiment defaults to `surf 5 80000 100000 1`;
# krust gives 9874 failures for it, and so must every mode here.
#
# The first run fetches NuttX and nuttx-apps (NUTTX_TAG) into
# target/nuttx-bench and builds them (a few minutes); later runs only relink.
# Needs: qemu-system-aarch64, git, python3, Rust with the target
# aarch64-unknown-none-softfloat, an AArch64 bare-metal GCC (Arm's
# aarch64-none-elf-, e.g. `brew install --cask gcc-aarch64-embedded`, or
# Homebrew's aarch64-elf-gcc), GNU make, kconfiglib (pip3 install
# kconfiglib), and on macOS flock (brew install discoteq/discoteq/flock).
#
# Environment overrides:
#   CROSSDEV=prefix  toolchain prefix (default: aarch64-none-elf- if found,
#                    else aarch64-elf-)
#   NUTTX_TAG=tag    NuttX release to build (default nuttx-13.1.1)
#   ACCEL=hvf        run on the Mac's own cores (Apple's hypervisor) instead
#                    of emulating a Cortex-A57: measures the emulator's share
#   MEM=128M         guest RAM (as krust; NuttX's config assumes 128M)
#   QEMU_EXTRA=...   extra QEMU arguments
#   TIMEOUT=3600     give up after this many seconds
set -eu

MODE=${1:-}
if [ $# -gt 0 ]; then shift; fi
EXP=${*:-surf 5 80000 100000 1}

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
WORK=target/nuttx-bench
TAG=${NUTTX_TAG:-nuttx-13.1.1}
RUST_TARGET=aarch64-unknown-none-softfloat
MEM=${MEM:-128M}

die() { echo "run.sh: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 not found${2:+ ($2)}"; }

case $MODE in
  default)  VARIANT=tick;     BARGS="" ;;
  pinned)   VARIANT=tick;     BARGS="--cpu 1 --fifo" ;;
  tickless) VARIANT=tickless; BARGS="--cpu 1 --fifo" ;;
  irqoff)   VARIANT=tick;     BARGS="--cpu 1 --fifo --irqoff" ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2 ;;
esac

# -- tools ------------------------------------------------------------------
need qemu-system-aarch64 "brew install qemu"
need python3
need git
need cargo
if command -v rustup >/dev/null 2>&1; then
  rustup target list --installed 2>/dev/null | grep -qx "$RUST_TARGET" ||
    die "missing Rust target: rustup target add $RUST_TARGET"
fi
if [ -z "${CROSSDEV+set}" ]; then
  if command -v aarch64-none-elf-gcc >/dev/null 2>&1; then CROSSDEV=aarch64-none-elf-
  else CROSSDEV=aarch64-elf-; fi
fi
need "${CROSSDEV}gcc" "brew install --cask gcc-aarch64-embedded, or set CROSSDEV"
MAKE=make
if command -v gmake >/dev/null 2>&1; then MAKE=gmake; fi
$MAKE --version 2>/dev/null | head -1 | grep -q "GNU Make" || die "GNU make needed"
command -v olddefconfig >/dev/null 2>&1 || command -v kconfig-conf >/dev/null 2>&1 ||
  die "no Kconfig tool: pip3 install kconfiglib (and put its scripts on PATH)"
case $(uname -s) in
  Darwin) HOSTFLAG=-m; need flock "brew install discoteq/discoteq/flock" ;;
  *)      HOSTFLAG=-l ;;
esac
NCPU=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)

mkdir -p "$WORK/bin"
# NuttX's configure step calls kconfig-tweak (from kconfig-frontends) to set
# the build host; kconfiglib doesn't provide it, so supply a minimal one.
if ! command -v kconfig-tweak >/dev/null 2>&1; then
  cat > "$WORK/bin/kconfig-tweak" <<'EOF'
#!/bin/sh
# Minimal stand-in for kconfig-tweak: --file F, --enable SYM, --disable SYM.
file=.config
while [ $# -gt 0 ]; do
  case $1 in
    --file) file=$2; shift 2 ;;
    --enable|--disable)
      sym=CONFIG_${2#CONFIG_}
      grep -v -e "^$sym=" -e "^# $sym is not set" "$file" > "$file.tweak" || true
      if [ "$1" = --enable ]; then echo "$sym=y"; else echo "# $sym is not set"; fi >> "$file.tweak"
      mv "$file.tweak" "$file"
      shift 2 ;;
    *) echo "kconfig-tweak (krust's stand-in): unsupported: $1" >&2; exit 1 ;;
  esac
done
EOF
  chmod +x "$WORK/bin/kconfig-tweak"
fi
PATH=$ROOT/$WORK/bin:$PATH
export PATH

# -- 1. NuttX sources (once) --------------------------------------------------
for r in nuttx apps; do
  if [ ! -d "$WORK/$r/.git" ]; then
    url=https://github.com/apache/nuttx.git
    [ $r = apps ] && url=https://github.com/apache/nuttx-apps.git
    echo "run.sh: fetching $url $TAG (once)" >&2
    rm -rf "$WORK/$r.part"
    git -c advice.detachedHead=false clone -q --depth 1 --branch "$TAG" "$url" "$WORK/$r.part"
    mv "$WORK/$r.part" "$WORK/$r"
  fi
  have=$(git -C "$WORK/$r" describe --tags --exact-match 2>/dev/null || echo unknown)
  [ "$have" = "$TAG" ] || die "$WORK/$r is at $have, not $TAG (move it away to refetch)"
done

# -- 2. the decoder library, with everything but its API made private ---------
cargo build -q -p qecbench --release --target "$RUST_TARGET"
LIB=target/$RUST_TARGET/release/libqecbench.a
"${CROSSDEV}nm" -g --defined-only "$LIB" 2>/dev/null |
  awk '$3 ~ /^qecbench_/ { print $3 }' | sort -u > "$WORK/qecbench.syms"
[ -s "$WORK/qecbench.syms" ] || die "no qecbench_ symbols in $LIB"
"${CROSSDEV}ld" -r --whole-archive "$LIB" -o "$WORK/qecbench-all.o"
"${CROSSDEV}objcopy" --keep-global-symbols="$WORK/qecbench.syms" \
  "$WORK/qecbench-all.o" "$WORK/qecbench-private.o"
rm -f "$WORK/libqecbench-private.a"
"${CROSSDEV}ar" rcs "$WORK/libqecbench-private.a" "$WORK/qecbench-private.o"

# -- 3. the app, and our board configuration ---------------------------------
rm -rf "$WORK/apps/qecbench"
cp -R bench/nuttx/qecbench "$WORK/apps/qecbench"
cp qecbench/qecbench.h "$WORK/apps/qecbench/"
CONFNAME=qecbench-$VARIANT
CONFDIR=$WORK/nuttx/boards/arm64/qemu/qemu-armv8a/configs/$CONFNAME
mkdir -p "$CONFDIR"
cp bench/nuttx/defconfig "$CONFDIR/defconfig"
if [ $VARIANT = tickless ]; then echo "CONFIG_SCHED_TICKLESS=y" >> "$CONFDIR/defconfig"; fi

# -- 4. configure, if this isn't the configuration built last time -----------
STAMP="$TAG $CONFNAME $(cksum < "$CONFDIR/defconfig")"
if [ "$(cat "$WORK/configured" 2>/dev/null)" != "$STAMP" ]; then
  echo "run.sh: configuring NuttX: qemu-armv8a:$CONFNAME" >&2
  rm -f "$WORK/configured"
  if [ -f "$WORK/nuttx/.config" ]; then
    $MAKE -C "$WORK/nuttx" distclean >/dev/null 2>&1 || true
    rm -f "$WORK/nuttx/.config" "$WORK/nuttx/Make.defs"
  fi
  (cd "$WORK/nuttx" && ./tools/configure.sh $HOSTFLAG -a ../apps "qemu-armv8a:$CONFNAME") \
    > "$WORK/configure.log" 2>&1 || { tail -20 "$WORK/configure.log"; die "configure failed"; }
  grep -q "^CONFIG_QECBENCH=y" "$WORK/nuttx/.config" ||
    { tail -20 "$WORK/configure.log"; die "configure failed (see $WORK/configure.log)"; }
  echo "$STAMP" > "$WORK/configured"
fi

# -- 5. build ----------------------------------------------------------------
echo "run.sh: building NuttX (log: $WORK/build.log)" >&2
rm -f "$WORK/nuttx/nuttx"   # always relink: the library may have changed
$MAKE -C "$WORK/nuttx" -j"$NCPU" CROSSDEV="$CROSSDEV" \
  QECBENCH_LIB="$ROOT/$WORK/libqecbench-private.a" > "$WORK/build.log" 2>&1 ||
  { tail -30 "$WORK/build.log"; die "build failed (see $WORK/build.log)"; }

# -- 6. boot: the same machine as `make qemu`, and type the command ----------
if [ "${ACCEL:-}" = hvf ]; then CPU="-accel hvf -cpu host"; else CPU="-cpu cortex-a57"; fi
echo "run.sh: NuttX $TAG ($CONFNAME), mode $MODE, qemu $CPU, toolchain ${CROSSDEV}gcc"
exec python3 bench/nuttx/console.py --timeout "${TIMEOUT:-3600}" \
  --run "qecbench $EXP $BARGS" -- \
  qemu-system-aarch64 \
  -machine virt,gic-version=2 $CPU -smp 2 -m "$MEM" \
  -display none -serial stdio -monitor none -no-reboot ${QEMU_EXTRA:-} \
  -kernel "$WORK/nuttx/nuttx"
