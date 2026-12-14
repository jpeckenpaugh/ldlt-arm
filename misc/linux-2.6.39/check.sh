#!/bin/sh
# Native Linux 2.6.39.4 acceptance: ATAGS boot to a BusyBox shell.
#
#   ./misc/linux-2.6.39/check.sh
#
# Requires `make linux-2.6.39-build` (or ./misc/linux-2.6.39/build.sh) first.
set -u

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BUILD="$ROOT/build/linux-2.6.39"
BIN="$ROOT/rust/rbrix/target/release/rbrix"
IMAGE="$BUILD/Image-2.6.39.4"
INITRAMFS="$BUILD/initramfs-2.6.39.4.cpio.gz"

for f in "$IMAGE" "$INITRAMFS"; do
    if [ ! -f "$f" ]; then
        echo "check.sh: missing $f; run make linux-2.6.39-build" >&2
        exit 2
    fi
done
if [ ! -x "$BIN" ]; then
    cargo build --manifest-path "$ROOT/rust/rbrix/Cargo.toml" --release >/dev/null
fi

COMMON="--boot --atags --root $BUILD --9p $ROOT/share --9p-tag share --image $IMAGE --initramfs $INITRAMFS --initramfs-base 0x01000000"

echo "==> boot to shell (--stop-at-shell)"
# shellcheck disable=SC2086
"$BIN" $COMMON --stop-at-shell --max-steps 100000000 \
    --cmdline "console=ttyAMA0 mem=128M rdinit=/init" \
    > "$BUILD/check-shell.log" 2>&1
if ! grep -q '~ #' "$BUILD/check-shell.log"; then
    echo "FAIL: no ~ # prompt" >&2
    tail -30 "$BUILD/check-shell.log" >&2
    exit 1
fi
echo "PASS: ~ # prompt"

echo "==> run BusyBox and shell commands"
printf 'busybox\nuname -a\necho 2.6-shell-ok\nls /mnt/share\nmount | grep /mnt/share\ncat /proc/version\n' \
    | "$BIN" $COMMON --max-steps 60000000 \
        --cmdline "console=ttyAMA0 mem=128M rdinit=/init" \
        > "$BUILD/check-commands.log" 2>&1 || true

for needle in 'BusyBox v1.38.0' '2.6-shell-ok' 'mcroot' 'type 9p' 'Linux version 2.6.39.4'; do
    if grep -q "$needle" "$BUILD/check-commands.log"; then
        echo "PASS: $needle"
    else
        echo "FAIL: missing $needle" >&2
        tail -40 "$BUILD/check-commands.log" >&2
        exit 1
    fi
done

echo "PASS: linux-2.6.39.4 native shell"
