#!/bin/sh
# Serve web/ for local development of the Linux console.
#
# Usage:
#   sh web/linux/serve.sh [port]
#
# The demo lives under /linux/ and linux.js fetches ./linux-machine.wasm,
# ./Image-*, ./initramfs-*, ./vexpress-*.dtb and ./share.bin relative to that
# directory. Serve web/ itself as the document root so /linux/ resolves:
#   http://localhost:8000/linux/
#
# Build the module first with: sh web/linux/build.sh

set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
WEB_ROOT=$(CDPATH= cd -- "$ROOT/.." && pwd)
PORT=${1:-8000}

if ! command -v python3 >/dev/null 2>&1; then
    echo "serve.sh: required tool not found: python3" >&2
    exit 1
fi

if [ ! -f "$ROOT/linux-machine.wasm" ]; then
    echo "serve.sh: missing $ROOT/linux-machine.wasm" >&2
    echo "  run: sh web/linux/build.sh" >&2
    exit 1
fi

echo "==> serving $WEB_ROOT"
echo "    http://localhost:$PORT/linux/"
exec python3 -m http.server "$PORT" --directory "$WEB_ROOT"
