#!/bin/sh
# Build Linux 5.15.y for the Lodolite Brix (Rust Brix).
#
#   ./misc/linux-5.15/build.sh
#
# Reuses the pinned Debian stretch/GCC 6.3 toolchain image from 3.19 and the
# 3.19 BusyBox/initramfs rootfs (same EABI userspace). Outputs land in
# build/linux-5.15/.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TAG=brix-linux-3.19
INITRAMFS="$ROOT/build/linux-3.19/initramfs-3.19.8.cpio.gz"

if [ ! -f "$INITRAMFS" ]; then
    echo "build.sh: $INITRAMFS is missing; run 'make linux-3.19-build' first" >&2
    exit 1
fi

if ! docker image inspect "$TAG" >/dev/null 2>&1; then
    echo "==> building toolchain image $TAG"
    docker build --platform linux/amd64 -t "$TAG" "$ROOT/misc/linux-3.19"
fi

mkdir -p "$ROOT/build/linux-5.15" "$ROOT/build/linux-5.15/work"
docker run --rm --platform linux/amd64 \
    --tmpfs /tmp \
    -v "$ROOT:/repo:ro" \
    -v "$ROOT/build/linux-5.15/work:/work" \
    -v "$ROOT/build/linux-5.15:/out" \
    "$TAG" \
    bash /repo/misc/linux-5.15/build-in-container.sh
