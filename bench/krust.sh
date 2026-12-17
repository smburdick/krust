#!/bin/sh
# Build krust and boot it in QEMU, as `make qemu` does, with the options
# the other platforms' run.sh scripts take, so all of them can be run on
# the same footing.
#
#   bench/krust.sh
#
# Environment overrides:
#   ACCEL=hvf     run on the Mac's own cores (Apple's hypervisor) instead of
#                 emulating a Cortex-A57; implies GIC=3
#   GIC=2|3       interrupt controller (default 2, as `make qemu`); krust
#                 detects which at boot
#   SMP=4         cores (default 2, as `make qemu`): 4 for `mstream` with 3
#                 decoder cores. Under QEMU an idle extra core still costs a
#                 host CPU (it waits with WFE, which emulators don't sleep
#                 on), so the earlier experiments keep 2.
#   QEMU_EXTRA=   extra QEMU arguments
#
# Unlike `make qemu` there is no QEMU monitor on port 4444 (it would clash
# between runs); quit with Ctrl-C.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
make -s all
# Under Apple's hypervisor QEMU can only emulate a GICv3.
if [ "${ACCEL:-}" = hvf ]; then CPU="-accel hvf -cpu host"; GIC=3; else CPU="-cpu cortex-a57"; GIC=${GIC:-2}; fi
echo "krust.sh: qemu $CPU, GICv$GIC, ${SMP:-2} cores" >&2
exec qemu-system-aarch64 \
  -machine virt,gic-version=$GIC $CPU -m 128M -smp "${SMP:-2}" \
  -serial stdio -display none -monitor none ${QEMU_EXTRA:-} \
  -kernel bin/kernel.elf
