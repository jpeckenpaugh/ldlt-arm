#!/bin/sh
# Build the Linux browser console's wasm module into web/linux/.
#
# Usage:
#   sh web/linux/build.sh
#
# Requires the wasm32-unknown-unknown Rust target. The module is produced by the
# ldlt-arm-linux-wasm cdylib crate and installed as web/linux/linux-machine.wasm
# (which is intentionally not committed; this script regenerates it).

set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$ROOT/../.." && pwd)
OUT="$ROOT/linux-machine.wasm"
CRATE_WASM="$REPO_ROOT/target/wasm32-unknown-unknown/release/ldlt_arm_linux_wasm.wasm"

for tool in cargo rustc; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "build.sh: required tool not found: $tool" >&2
        exit 1
    fi
done

if command -v rustup >/dev/null 2>&1; then
    if ! rustup target list --installed 2>/dev/null | grep -qx wasm32-unknown-unknown; then
        echo "build.sh: wasm32-unknown-unknown target is not installed" >&2
        echo "  run: rustup target add wasm32-unknown-unknown" >&2
        exit 1
    fi
fi

# Cargo discovers .cargo/config.toml from the current working directory, not
# from --manifest-path. The repo root config sets the 8 MiB wasm stack that
# lterm's resize path needs; building from elsewhere silently gets the default
# 1 MiB stack and crashes at boot. Run from the repo root to pick it up.
cd "$REPO_ROOT"

echo "==> cargo build (ldlt-arm-linux-wasm, wasm32-unknown-unknown, release)"
cargo build \
    --manifest-path "$REPO_ROOT/Cargo.toml" \
    -p ldlt-arm-linux-wasm \
    --target wasm32-unknown-unknown \
    --release

if [ ! -f "$CRATE_WASM" ]; then
    echo "build.sh: missing build output: $CRATE_WASM" >&2
    exit 1
fi

cp "$CRATE_WASM" "$OUT"
chmod 0644 "$OUT"

SIZE=$(wc -c < "$OUT" | tr -d ' ')
if command -v shasum >/dev/null 2>&1; then
    SHA=$(shasum -a 256 "$OUT" | awk '{print $1}')
    echo "==> installed $OUT ($SIZE bytes, sha256 $SHA)"
elif command -v sha256sum >/dev/null 2>&1; then
    SHA=$(sha256sum "$OUT" | awk '{print $1}')
    echo "==> installed $OUT ($SIZE bytes, sha256 $SHA)"
else
    echo "==> installed $OUT ($SIZE bytes)"
fi
