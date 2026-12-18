#!/bin/sh
# Build the Lodolite System Manager as a static ARM EABI5 soft-float binary.
# Usage: sh misc/lodolite-loader/build.sh [OUTPUT]
set -eu

DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
OUT=${1:-/tmp/opencode/lodolite-loader/lodolite-loader}
TARGET=${LOADER_TARGET:-arm-unknown-linux-musleabi}

if [ -d /tmp/opencode/rustup ] && [ -d /tmp/opencode/cargo ]; then
    export RUSTUP_HOME=${RUSTUP_HOME:-/tmp/opencode/rustup}
    export CARGO_HOME=${CARGO_HOME:-/tmp/opencode/cargo}
    PATH="/tmp/opencode/cargo/bin:$PATH"
    export PATH
fi

mkdir -p "$(dirname -- "$OUT")"
rustc --edition=2021 --target "$TARGET" \
    -C opt-level=z \
    -C lto=fat \
    -C codegen-units=1 \
    -C panic=abort \
    -C linker=rust-lld \
    -C link-self-contained=yes \
    -C relocation-model=static \
    -C strip=symbols \
    "$DIR/main.rs" -o "$OUT"
chmod 0755 "$OUT"
SIZE=$(wc -c < "$OUT" | tr -d ' ')
SHA=$(sha256sum "$OUT" | awk '{print $1}')
echo "==> installed $OUT ($SIZE bytes, sha256 $SHA)"
