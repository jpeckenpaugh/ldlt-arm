#!/bin/sh
# Build the pinned Alpine Linux 3.19 armhf minirootfs initramfs for the
# Lodolite Linux 3.19.8 appliance.
#
# Usage:
#   sh misc/alpine-3.19/build-initramfs.sh
#
# Output:
#   web/linux/initramfs-3.19.8-alpine.cpio.gz
#
# The downloaded minirootfs tarball is cached in build/alpine-3.19/ and
# verified against the pinned SHA-256 below. Override the cache directory with
# ALPINE_MINIROOTFS_CACHE, the download with ALPINE_MINIROOTFS_TARBALL, or the
# output path with ALPINE_INITRAMFS_OUT. The archive is deterministic: fixed
# ordering, normalized mtimes/inodes, ownership root:root, and gzip -n.
set -eu

ALPINE_VERSION=3.19.9
ALPINE_BRANCH=v3.19
ALPINE_ARCH=armhf
ALPINE_FILE="alpine-minirootfs-${ALPINE_VERSION}-${ALPINE_ARCH}.tar.gz"
ALPINE_URL="https://dl-cdn.alpinelinux.org/alpine/${ALPINE_BRANCH}/releases/${ALPINE_ARCH}/${ALPINE_FILE}"
ALPINE_SHA256=3c3694263d7994a63bd1f2de4afd9fd653ed750b441e3b24607e8a2a8fdc4690
ALPINE_PROXY_BASE=${ALPINE_PROXY_BASE:-http://10.0.2.2:8765/alpine}
ALPINE_MTIME=${ALPINE_MTIME:-1759901460} # 2025-10-08T05:31:00Z, release epoch

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$script_dir/../.." && pwd)

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
fi
if [ "$#" -ne 0 ]; then
    echo "build-initramfs.sh: unexpected argument: $1" >&2
    exit 2
fi

out=${ALPINE_INITRAMFS_OUT:-$repo_root/web/linux/initramfs-3.19.8-alpine.cpio.gz}
cache_dir=${ALPINE_MINIROOTFS_CACHE:-$repo_root/build/alpine-3.19}
tarball=${ALPINE_MINIROOTFS_TARBALL:-$cache_dir/$ALPINE_FILE}

# Extracting with root ownership and creating device nodes needs root or
# fakeroot. Re-exec the whole script under fakeroot as one session.
if [ "${ALPINE_BUILD_FAKEROOT:-0}" != 1 ] && [ "$(id -u)" -ne 0 ]; then
    if command -v fakeroot >/dev/null 2>&1; then
        ALPINE_BUILD_FAKEROOT=1
        export ALPINE_BUILD_FAKEROOT
        exec fakeroot -- sh "$0" "$@"
    fi
    echo "build-initramfs.sh: run as root or install fakeroot (needed to preserve device nodes/ownership)" >&2
    exit 1
fi

for tool in cpio gzip tar sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "build-initramfs.sh: missing required tool: $tool" >&2
        exit 1
    }
done

if [ ! -f "$tarball" ]; then
    mkdir -p "$(dirname -- "$tarball")"
    part="$tarball.part.$$"
    trap 'rm -f "$part"' EXIT HUP INT TERM
    echo "==> downloading $ALPINE_URL"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --connect-timeout 20 -o "$part" "$ALPINE_URL"
    elif command -v wget >/dev/null 2>&1; then
        wget -q --tries=3 --timeout=60 -O "$part" "$ALPINE_URL"
    else
        echo "build-initramfs.sh: need curl or wget to download $ALPINE_FILE" >&2
        exit 1
    fi
    mv "$part" "$tarball"
    trap - EXIT HUP INT TERM
fi

echo "==> verifying $ALPINE_FILE"
printf '%s  %s\n' "$ALPINE_SHA256" "$tarball" | sha256sum -c -

WORK=$(mktemp -d "${TMPDIR:-/tmp}/alpine-3.19-initramfs.XXXXXX")
trap 'rm -rf "$WORK"' EXIT HUP INT TERM
ROOT="$WORK/root"
mkdir -p "$ROOT"

echo "==> extracting $ALPINE_FILE"
tar --same-owner --numeric-owner -xzf "$tarball" -C "$ROOT"

# Required host/guest directories. The gateway serves APKs from the host
# relay at 10.0.2.2:8765, so no guest DNS/TLS setup is needed.
mkdir -p "$ROOT"/proc "$ROOT"/sys "$ROOT"/dev "$ROOT"/tmp "$ROOT"/root \
    "$ROOT"/mnt/share "$ROOT"/etc/apk/keys "$ROOT"/var/cache/apk "$ROOT"/run \
    "$ROOT"/home
chmod 0755 "$ROOT"/proc "$ROOT"/sys "$ROOT"/dev "$ROOT"/mnt/share \
    "$ROOT"/var/cache/apk "$ROOT"/run "$ROOT"/home
chmod 01777 "$ROOT"/tmp
chmod 0700 "$ROOT"/root

# Static fallback device nodes (overmounted by devtmpfs when available).
add_dev() {
    node=$ROOT/dev/$1
    [ -e "$node" ] && return 0
    mknod -m "$2" "$node" "$3" "$4" "$5"
}
add_dev console 0600 c 5 1
add_dev null    0666 c 1 3
add_dev zero    0666 c 1 5
add_dev full    0666 c 1 7
add_dev random  0666 c 1 8
add_dev urandom 0666 c 1 9
add_dev tty     0666 c 5 0
add_dev tty0    0600 c 4 0
add_dev ttyAMA0 0600 c 204 64
add_dev kmsg    0644 c 1 11

cat > "$ROOT/etc/apk/repositories" <<EOF
${ALPINE_PROXY_BASE}/${ALPINE_BRANCH}/main
${ALPINE_PROXY_BASE}/${ALPINE_BRANCH}/community
EOF
chmod 0644 "$ROOT/etc/apk/repositories"

printf 'lodolite\n' > "$ROOT/etc/hostname"
chmod 0644 "$ROOT/etc/hostname"

cat > "$ROOT/init" <<'EOF'
#!/bin/sh
# Lodolite Alpine 3.19 test rootfs init (PID 1).
# Minimal bring-up: pseudo-filesystems, 9P share, static eth0, and an
# interactive Alpine shell. It intentionally does not auto-start oc.sh/Brix.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

mkdir -p /proc /sys /dev /tmp /root /mnt/share /var/cache/apk /etc/apk /run 2>/dev/null || true

mountpoint -q /proc 2>/dev/null || mount -t proc proc /proc 2>/dev/null || true
mountpoint -q /sys 2>/dev/null || mount -t sysfs sysfs /sys 2>/dev/null || true

if ! mountpoint -q /dev 2>/dev/null; then
    if grep -qs devtmpfs /proc/filesystems; then
        mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
    fi
    if ! mountpoint -q /dev 2>/dev/null; then
        mount -t tmpfs tmpfs /dev 2>/dev/null || true
    fi
    # Keep essential nodes usable even without devtmpfs.
    [ -c /dev/console ] || mknod -m 0600 /dev/console c 5 1 2>/dev/null || true
    [ -c /dev/null ]    || mknod -m 0666 /dev/null c 1 3 2>/dev/null || true
    [ -c /dev/zero ]    || mknod -m 0666 /dev/zero c 1 5 2>/dev/null || true
    [ -c /dev/tty ]     || mknod -m 0666 /dev/tty c 5 0 2>/dev/null || true
    [ -c /dev/ttyAMA0 ] || mknod -m 0600 /dev/ttyAMA0 c 204 64 2>/dev/null || true
    [ -c /dev/random ]  || mknod -m 0666 /dev/random c 1 8 2>/dev/null || true
    [ -c /dev/urandom ] || mknod -m 0666 /dev/urandom c 1 9 2>/dev/null || true
fi

# 9P host share is best-effort; the shell must still come up without it.
mkdir -p /mnt/share
if ! mountpoint -q /mnt/share 2>/dev/null; then
    mount -t 9p -o trans=virtio,version=9p2000.u share /mnt/share 2>/dev/null || true
fi

# Configure eth0 on the virtual gateway if the interface exists.
if [ -d /sys/class/net/eth0 ]; then
    if command -v ifconfig >/dev/null 2>&1; then
        ifconfig eth0 10.0.2.15 netmask 255.255.255.0 up 2>/dev/null || true
        if command -v route >/dev/null 2>&1; then
            route add default gw 10.0.2.2 2>/dev/null || true
        fi
    elif command -v ip >/dev/null 2>&1; then
        ip link set eth0 up 2>/dev/null || true
        ip addr add 10.0.2.15/24 dev eth0 2>/dev/null || true
        ip route add default via 10.0.2.2 2>/dev/null || true
    fi
fi

hostname lodolite 2>/dev/null || true
cd /root 2>/dev/null || true
export HOME=/root
PS1='~ # '
export PS1

# Match the existing browser terminal: guest echo starts off and the wasm
# runner injects `stty echo` once it sees the "~ #" prompt.
stty -echo 2>/dev/null || true

if [ -x /bin/cttyhack ]; then
    exec /bin/setsid /bin/cttyhack /bin/sh -i
fi
if [ -x /usr/bin/cttyhack ]; then
    exec /usr/bin/setsid /usr/bin/cttyhack /bin/sh -i
fi
exec /bin/sh -i
EOF
chmod 0755 "$ROOT/init"

# Normalize timestamps for a reproducible cpio archive.
find "$ROOT" -exec touch -h -d "@$ALPINE_MTIME" {} +

echo "==> packing $out"
mkdir -p "$(dirname -- "$out")"
CPIO_TMP="$WORK/initramfs.cpio"
(
    cd "$ROOT"
    find . -print | LC_ALL=C sort |
        cpio -o -H newc --reproducible --quiet > "$CPIO_TMP"
)
OUT_TMP="$out.tmp.$$"
trap 'rm -rf "$WORK" "$OUT_TMP"' EXIT HUP INT TERM
gzip -9 -n -c "$CPIO_TMP" > "$OUT_TMP"
chmod 0644 "$OUT_TMP"
mv -f "$OUT_TMP" "$out"
trap 'rm -rf "$WORK"' EXIT HUP INT TERM

echo "==> built $out ($(wc -c < "$out" | tr -d ' ') bytes)"
echo "    sha256 $(sha256sum "$out" | cut -d' ' -f1)"
