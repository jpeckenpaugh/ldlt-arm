#!/bin/sh
# Build Linux 6.19.y for the Lodolite Brix (Rust Brix).
#
#   ./misc/linux-6.19/build.sh
#
# Reuses the 3.19 BusyBox/initramfs rootfs (same EABI userspace) but needs a
# newer compiler than the 3.19 stretch/GCC 6.3 image: 6.19 requires GCC 8.1+
# and is built with the bullseye/GCC 10 image defined in this directory.
# Outputs land in build/linux-6.19/.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TAG=brix-linux-6.19
INITRAMFS="$ROOT/build/linux-3.19/initramfs-3.19.8.cpio.gz"

if [ ! -f "$INITRAMFS" ]; then
    echo "build.sh: $INITRAMFS is missing; run 'make linux-3.19-build' first" >&2
    exit 1
fi

if ! docker image inspect "$TAG" >/dev/null 2>&1; then
    echo "==> building toolchain image $TAG"
    docker build --platform linux/amd64 -t "$TAG" "$ROOT/misc/linux-6.19"
fi

mkdir -p "$ROOT/build/linux-6.19" "$ROOT/build/linux-6.19/work"
docker run --rm --platform linux/amd64 \
    --tmpfs /tmp \
    -v "$ROOT:/repo:ro" \
    -v "$ROOT/build/linux-6.19/work:/work" \
    -v "$ROOT/build/linux-6.19:/out" \
    "$TAG" \
    bash /repo/misc/linux-6.19/build-in-container.sh
