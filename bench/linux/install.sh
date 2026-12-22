#!/bin/sh
# Runs on the Pi, as root, from the unpacked kernel made by build.sh: puts the
# kernel next to the Pi's own, which stays as it is.
#
# Nothing uses the new kernel until config.txt or tryboot.txt says
# `kernel=kernel8_<name>.img`. bench/batch.py does that in tryboot.txt, for one
# boot at a time.
#
# To remove it again: sudo ./install.sh --remove
set -eu
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "install.sh: run it with sudo" >&2; exit 1; }
NAME=$(basename "$PWD")
VERSION=$(cat version)
BOOT=/boot/firmware
if [ "${1:-}" = --remove ]; then
  rm -rf "/lib/modules/$VERSION" "/boot/config-$VERSION" \
    "$BOOT/kernel8_$NAME.img" "$BOOT/initramfs8_$NAME"
  echo "install.sh: removed $VERSION"
  exit
fi

free_mb() { df -Pm "$1" | awk 'NR == 2 { print $4 }'; }
[ "$(free_mb $BOOT)" -ge 60 ] || { echo "install.sh: $BOOT needs 60 MB free" >&2; exit 1; }
[ "$(free_mb /)" -ge 500 ] || { echo "install.sh: / needs 500 MB free" >&2; exit 1; }

rm -rf "/lib/modules/$VERSION"
cp -r "modules/$VERSION" /lib/modules/
depmod "$VERSION"
cp config "/boot/config-$VERSION"
cp Image.gz "$BOOT/kernel8_$NAME.img"
# The firmware loads the initramfs that goes with the kernel's name, if there is
# one. The SD card's drivers are built in, so the Pi can boot without.
mkinitramfs -o "$BOOT/initramfs8_$NAME" "$VERSION" ||
  { rm -f "$BOOT/initramfs8_$NAME"; echo "install.sh: no initramfs (that's fine)"; }
sync
echo "install.sh: installed $VERSION as $BOOT/kernel8_$NAME.img"
