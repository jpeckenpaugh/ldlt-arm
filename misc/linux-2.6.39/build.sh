#!/bin/sh
# Build Linux 2.6.39.4 for the Lodolite Brix (Rust Brix).
#
#   ./misc/linux-2.6.39/build.sh
#
# 2.6.39 is the last 2.6 kernel and predates device tree.  VExpress is a
# board file + ATAGS machine, so there is no DTB: the image is booted with
# `rbrix --boot --atags`.  The build reuses the pinned Debian stretch/GCC
# 6.3 toolchain image and the shared 3.19 BusyBox 1.38.0 (musl EABI) rootfs;
# 2.6 has no LZO initrd, so the rootfs is repacked as gzip.  The static /dev
# nodes come from the neutral base rootfs because 2.6 has DEVTMPFS=n.
#
# Outputs land in build/linux-2.6.39/.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TAG=brix-linux-3.19

for f in "$ROOT/build/linux-3.19/initramfs-3.19.8.cpio.gz" "$ROOT/misc/base-rootfs.cpio.lzo"; do
    if [ ! -f "$f" ]; then
        echo "build.sh: missing $f; run 'make linux-3.19-build' first" >&2
        exit 1
    fi
done

if ! docker image inspect "$TAG" >/dev/null 2>&1; then
    echo "==> building toolchain image $TAG"
    docker build --platform linux/amd64 -t "$TAG" "$ROOT/misc/linux-3.19"
fi

mkdir -p "$ROOT/build/linux-2.6.39" "$ROOT/build/linux-2.6.39/work"
docker run --rm --platform linux/amd64 \
    --tmpfs /tmp \
    -v "$ROOT:/repo:ro" \
    -v "$ROOT/build/linux-2.6.39/work:/work" \
    -v "$ROOT/build/linux-2.6.39:/out" \
    "$TAG" \
    bash /repo/misc/linux-2.6.39/build-in-container.sh
