#!/bin/sh
# Install the Brix userspace runner into the Linux 5.15 BusyBox initramfs and
# enable the /mnt/share 9P host bridge used by the browser console.
#
# Usage:
#   sh scripts/pack-brix-initramfs.sh [BRIX_BIN] [BASE_INITRAMFS]
#
# BRIX_BIN defaults to $BRIX_BIN, then /tmp/opencode/brix-linux/brix when that
# exists.  BASE_INITRAMFS defaults to $BRIX_INITRAMFS_BASE, then
# web/linux/initramfs-5.15.227.cpio.gz; the packed archive is written back to
# BASE_INITRAMFS unless $BRIX_INITRAMFS_OUT selects another path.
#
# The script is idempotent: running it again replaces /usr/bin/brix, keeps the
# cache=none mount option, and does not duplicate the /init launch line.  It
# only targets the 5.15 initramfs by default; other kernels' initramfs files
# are never touched.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$script_dir/.." && pwd)

case "${1:-}" in
    -h|--help)
        sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
esac

# Extracting/re-packing as an unprivileged user would lose the initramfs
# device nodes (dev/null, dev/ttyAMA0, ...) and root ownership.  Re-exec the
# whole script under fakeroot as one session so that metadata is retained.
if [ "${BRIX_PACK_FAKEROOT:-0}" != 1 ] && [ "$(id -u)" -ne 0 ]; then
    if command -v fakeroot >/dev/null 2>&1; then
        BRIX_PACK_FAKEROOT=1
        export BRIX_PACK_FAKEROOT
        exec fakeroot -- sh "$0" "$@"
    fi
    echo "pack-brix-initramfs.sh: run as root or install fakeroot (needed to preserve device nodes/ownership)" >&2
    exit 1
fi

BRIX_BIN=${1:-${BRIX_BIN:-}}
if [ -z "$BRIX_BIN" ] && [ -f /tmp/opencode/brix-linux/brix ]; then
    BRIX_BIN=/tmp/opencode/brix-linux/brix
fi
if [ -z "$BRIX_BIN" ]; then
    echo "pack-brix-initramfs.sh: missing BRIX_BIN (pass it as the first argument or set BRIX_BIN)" >&2
    exit 2
fi
if [ ! -f "$BRIX_BIN" ] || [ ! -s "$BRIX_BIN" ]; then
    echo "pack-brix-initramfs.sh: BRIX_BIN is not a non-empty file: $BRIX_BIN" >&2
    exit 2
fi

BASE_INITRAMFS=${2:-${BRIX_INITRAMFS_BASE:-$repo_root/web/linux/initramfs-5.15.227.cpio.gz}}
OUT_INITRAMFS=${BRIX_INITRAMFS_OUT:-$BASE_INITRAMFS}
if [ ! -f "$BASE_INITRAMFS" ]; then
    echo "pack-brix-initramfs.sh: base initramfs not found: $BASE_INITRAMFS" >&2
    exit 2
fi

WORK=$(mktemp -d "${TMPDIR:-/tmp}/pack-brix-initramfs.XXXXXX")
trap 'rm -rf "$WORK"' EXIT HUP INT TERM
EXTRACT="$WORK/root"
mkdir -p "$EXTRACT"

echo "==> extracting $BASE_INITRAMFS"
(cd "$EXTRACT" && gzip -dc "$BASE_INITRAMFS" | cpio -idmu --no-absolute-filenames >/dev/null 2>&1)
if [ ! -f "$EXTRACT/init" ]; then
    echo "pack-brix-initramfs.sh: extracted initramfs has no /init" >&2
    exit 1
fi

echo "==> installing /usr/bin/brix"
mkdir -p "$EXTRACT/usr/bin"
cp "$BRIX_BIN" "$EXTRACT/usr/bin/brix"
chmod 0755 "$EXTRACT/usr/bin/brix"

INIT="$EXTRACT/init"
if grep -q '/usr/bin/brix' "$INIT"; then
    has_brix=1
else
    has_brix=0
fi

INIT_TMP="$EXTRACT/init.brix.tmp"
echo "==> updating /init (9p cache=none + Brix launch)"
awk -v has_brix="$has_brix" '
    {
        line = $0
        is_mount = (line ~ /^[[:space:]]*mount[[:space:]]/ &&
                    line ~ /\/mnt\/share/ &&
                    line ~ /9p/)
        if (is_mount && line !~ /cache=none/) {
            sub(/-o[[:space:]]+[^[:space:]]+/, "&,cache=none", line)
        }
        print line
        if (is_mount && line ~ /cache=none/) {
            mount_ok = 1
            if (!inserted && !has_brix) {
                print ""
                print "# Brix framebuffer appliance over the 9P host bridge"
                print "/usr/bin/brix >/dev/console 2>&1 &"
                inserted = 1
            }
        }
    }
    END {
        if (!mount_ok) {
            print "pack-brix-initramfs.sh: could not find the 9p /mnt/share mount line in /init" > "/dev/stderr"
            exit 3
        }
    }
' "$INIT" > "$INIT_TMP"
if ! chmod --reference="$INIT" "$INIT_TMP" 2>/dev/null; then
    chmod 0755 "$INIT_TMP"
fi
mv "$INIT_TMP" "$INIT"

echo "==> repacking $OUT_INITRAMFS"
CPIO_TMP="$WORK/initramfs.cpio"
(cd "$EXTRACT" && find . -print | LC_ALL=C sort | cpio -o -H newc > "$CPIO_TMP" 2>/dev/null)
OUT_TMP="$WORK/initramfs.cpio.gz"
gzip -9n -c "$CPIO_TMP" > "$OUT_TMP"
if [ -e "$OUT_INITRAMFS" ] && ! chmod --reference="$OUT_INITRAMFS" "$OUT_TMP" 2>/dev/null; then
    :
fi
mkdir -p "$(dirname -- "$OUT_INITRAMFS")"
mv -f "$OUT_TMP" "$OUT_INITRAMFS"

echo "==> installed $OUT_INITRAMFS ($(wc -c < "$OUT_INITRAMFS" | tr -d ' ') bytes)"
