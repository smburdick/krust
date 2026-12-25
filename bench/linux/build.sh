#!/bin/sh
# Build a Linux kernel for the Raspberry Pi 4 that differs from Raspberry Pi's
# own only in the options we want to measure.
#
#   bench/linux/build.sh <nohz|nohz_rt> [work directory]
#
#   nohz     Raspberry Pi's usual options + nohz.config
#   nohz_rt  the options of their real-time kernel + nohz_rt.config
#
# Makes <name>.tar.xz in the work directory (default: target/linux-kernels), to
# copy to the Pi and install there; see README.md next to this file. The source
# is the release that the Pi's own kernel was built from, so that the comparison
# is between options and not between versions. For another, set TAG.
#
# Needs an arm64 or x86-64 Linux machine (macOS can't build Linux; a VM or
# container will do), 15 GB of disk, and:
#   sudo apt install git gcc-14-aarch64-linux-gnu make bc bison flex \
#        libssl-dev libelf-dev kmod cpio xz-utils
set -eu
NAME=${1:-}
case $NAME in
  nohz) DEFCONFIG=bcm2711_defconfig ;;
  nohz_rt) DEFCONFIG=bcm2711_rt_defconfig ;;
  *) awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"; exit 2 ;;
esac
TAG=${TAG:-stable_20261127} # Linux 6.18.65; the Pi's: cat /proc/version
CC=${CC:-aarch64-linux-gnu-gcc-14} # the compiler of Raspberry Pi's build, 14.2.0
JOBS=${JOBS:-$(($(nproc) + 1))}
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "${2:-$HERE/../../target/linux-kernels}"
WORK=$(cd "${2:-$HERE/../../target/linux-kernels}" && pwd)
SRC=$WORK/linux-$TAG
OUT=$WORK/build-$NAME

[ -d "$SRC" ] ||
  git clone --depth 1 --branch "$TAG" https://github.com/raspberrypi/linux "$SRC"
make_() { make -s -C "$SRC" O="$OUT" ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- CC="$CC" "$@"; }

make_ $DEFCONFIG
cat "$HERE/$NAME.config" >> "$OUT/.config"
[ -n "${FULL:-}" ] || cat "$HERE/fewer_modules.config" >> "$OUT/.config"
make_ olddefconfig
# An option that depends on something else is dropped without a word.
grep '^CONFIG_' "$HERE/$NAME.config" | while read -r option; do
  grep -qxF "$option" "$OUT/.config" || { echo "build.sh: $option did not take" >&2; exit 1; }
done
make_ -j"$JOBS" Image.gz modules

VERSION=$(make_ kernelrelease)
PACK=$WORK/$NAME
rm -rf "$PACK" "$PACK.tar.xz"
mkdir -p "$PACK"
make_ INSTALL_MOD_PATH="$PACK" INSTALL_MOD_STRIP=1 DEPMOD=true modules_install
mv "$PACK/lib/modules" "$PACK/modules"
rmdir "$PACK/lib"
rm -f "$PACK/modules/$VERSION/build" # a link into this machine's disk
cp "$OUT/arch/arm64/boot/Image.gz" "$OUT/.config" "$HERE/install.sh" "$PACK"
mv "$PACK/.config" "$PACK/config"
echo "$VERSION" > "$PACK/version"
tar -C "$WORK" --owner=0 --group=0 -cJf "$PACK.tar.xz" "$NAME"
echo "build.sh: $VERSION is in $PACK.tar.xz"
