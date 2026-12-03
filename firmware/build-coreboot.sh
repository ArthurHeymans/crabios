#!/usr/bin/env bash
# Rebuild the base coreboot ROMs in this directory from upstream coreboot.
#
# Usage: firmware/build-coreboot.sh [XGCCPATH]
#
# XGCCPATH is a coreboot i386 toolchain matching the pinned release, e.g.
#   $(nix build nixpkgs#coreboot-toolchain.i386 --no-link --print-out-paths)/bin/
# If omitted, the toolchain is built with `make crossgcc-i386 CPUS=$(nproc)`.
set -euo pipefail

COREBOOT_TAG=26.09
COREBOOT_URL=https://review.coreboot.org/coreboot.git

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

git clone --quiet --branch "$COREBOOT_TAG" --depth 1 "$COREBOOT_URL" "$work/coreboot"
cd "$work/coreboot"
git submodule update --quiet --init --depth 1 3rdparty/vboot

if [ $# -ge 1 ]; then
    export XGCCPATH="$1"
else
    make crossgcc-i386 CPUS="$(nproc)"
fi

for variant in qemu-q35 qemu-q35-lfb; do
    rm -rf build .config .xcompile
    cp "$here/coreboot-$variant.defconfig" defconfig
    make defconfig KBUILD_DEFCONFIG=defconfig >/dev/null
    make -j"$(nproc)" >/dev/null
    zstd -q -19 -f build/coreboot.rom -o "$here/coreboot-$variant.rom.zst"
    sha256sum build/coreboot.rom | sed "s|build/coreboot.rom|coreboot-$variant.rom|"
done
