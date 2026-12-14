#!/bin/sh
# Build Linux 3.19.8 for the Lodolite Brix (Rust Brix) in a pinned container.
#
#   ./misc/linux-3.19/build.sh
#
# Outputs land in build/linux-3.19/.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TAG=brix-linux-3.19

docker build --platform linux/amd64 -t "$TAG" "$ROOT/misc/linux-3.19"
mkdir -p "$ROOT/build/linux-3.19" "$ROOT/build/linux-3.19/work"
docker run --rm --platform linux/amd64 \
    --tmpfs /tmp \
    -v "$ROOT:/repo:ro" \
    -v "$ROOT/build/linux-3.19/work:/work" \
    -v "$ROOT/build/linux-3.19:/out" \
    "$TAG" \
    bash /repo/misc/linux-3.19/build-in-container.sh
