#!/bin/bash
# Runs inside the brix-linux-3.19 container. Produces:
#   /out/Image-3.19.8
#   /out/busybox-1.38.0
#   /out/vexpress-brix-3.19.dtb
#   /out/initramfs-3.19.8.cpio.gz
#   /out/config-3.19.8
#   /out/build-info.txt
set -euo pipefail

KVER=3.19.8
KMAJOR=v3.x
SRC="/work/linux-$KVER"
TARBALL="/work/linux-$KVER.tar.xz"
OUT=/out
REPO=/repo
CROSS=arm-linux-gnueabi-
JOBS="$(nproc)"

mkdir -p "$OUT"

if [ ! -f "$TARBALL" ]; then
    echo "==> downloading linux-$KVER"
    rm -f "$TARBALL.part"
    wget --tries=3 --timeout=60 --no-check-certificate -O "$TARBALL.part" \
        "https://cdn.kernel.org/pub/linux/kernel/$KMAJOR/linux-$KVER.tar.xz"
    mv "$TARBALL.part" "$TARBALL"
fi

echo "==> verifying linux-$KVER tarball"
echo "cf4be038d57fbdd1b58636c0671330dd5b4c7829628db7c234be260830ade279  $TARBALL" \
    | sha256sum -c -

if [ -d "$SRC" ]; then
    # 3.19's `make mrproper` chokes on the Documentation/Kbuild directory with
    # newer make versions. A fresh extract is cheap (the tarball is cached).
    echo "==> resetting source tree"
    rm -rf "$SRC"
fi

echo "==> extracting linux-$KVER"
tar -C /work -xf "$TARBALL"

cd "$SRC"

# 3.19 predates compiler-gcc6.h. GCC 6 is close enough to GCC 5 for this tree.
cat > include/linux/compiler-gcc6.h <<'EOF'
#include <linux/compiler-gcc5.h>
EOF

# Debian's GCC 6 defaults to PIE. 3.19 predates that and links the kernel at a
# fixed physical address, so build both host tools and target objects non-PIE.
PIE_CFLAGS="-fno-PIE"
HOST_PIE_FLAGS="-fno-PIE -no-pie"
HOST_LD_FLAGS="-no-pie"

echo "==> vexpress_defconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" vexpress_defconfig

echo "==> applying Lodolite Brix overrides"
# Single core; the machine has no SCU/TWD/PSCI.
scripts/config --disable SMP
scripts/config --set-val NR_CPUS 1
# arm-core's MMU implements TTBCR.N=0 / TTBR0 only. Keep the 3G split.
scripts/config --disable VMSPLIT_2G
scripts/config --enable VMSPLIT_3G
# The emulated Cortex-A9 core provides VFPv3/NEON state. Keep FPA/NWFPE for
# legacy OABI binaries while enabling hardware floating point for Alpine/armhf.
scripts/config --enable VFP
scripts/config --enable NEON
scripts/config --enable OABI_COMPAT
scripts/config --enable FPE_NWFPE
scripts/config --enable FPE_NWFPE_XP
# Old userspace expects the vector-page helpers.
scripts/config --enable KUSER_HELPERS
# WFI/WFE are not decoded by arm-core yet.
scripts/config --disable CPU_IDLE
# ARM state only.
scripts/config --disable THUMB2_KERNEL
scripts/config --disable ARM_LPAE
scripts/config --enable ARM_PATCH_PHYS_VIRT
scripts/config --enable RD_LZO
# Reduce boot-time nondeterminism.
scripts/config --disable CC_STACKPROTECTOR
scripts/config --disable RANDOMIZE_BASE

echo "==> olddefconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" olddefconfig

echo "==> final config (selected options)"
grep -E '^(CONFIG_(SMP|NR_CPUS|VMSPLIT_3G|VMSPLIT_2G|VFP|VFPv3|NEON|OABI_COMPAT|FPE_NWFPE|KUSER_HELPERS|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|ARM_PATCH_PHYS_VIRT|RD_LZO|CC_STACKPROTECTOR|RANDOMIZE_BASE|BLK_DEV_INITRD|RD_LZO|VIRTIO_MMIO|NET_9P_VIRTIO|9P_FS|DEVTMPFS|SERIAL_AMBA_PL011_CONSOLE|ARCH_VEXPRESS|ARM_TIMER_SP804)=|# CONFIG_(SMP|VMSPLIT_2G|VFP|NEON|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|CC_STACKPROTECTOR) is not set)' .config || true

echo "==> building Image"
make -j"$JOBS" ARCH=arm CROSS_COMPILE="$CROSS" \
    HOSTCFLAGS="-O2 $HOST_PIE_FLAGS -std=gnu89" \
    HOSTLDFLAGS="$HOST_LD_FLAGS" \
    KCFLAGS="$PIE_CFLAGS" KAFLAGS="$PIE_CFLAGS" \
    Image

echo "==> building BusyBox 1.38.0 (musl, static, size-optimized)"
export PATH="/opt/musl/bin:$PATH"
BUSYBOX_SRC="/opt/busybox-src/busybox-1.38.0"
BUSYBOX_BUILD="/work/busybox-build"
rm -rf "$BUSYBOX_BUILD"
cp -a "$BUSYBOX_SRC" "$BUSYBOX_BUILD"
cd "$BUSYBOX_BUILD"
cp "$REPO/misc/linux-3.19/busybox-1.38.0.config" .config
# `yes` exits with SIGPIPE once oldconfig is done; don't let pipefail turn a
# successful oldconfig into a build failure.
set +o pipefail
yes "" | make ARCH=arm CROSS_COMPILE=arm-linux-musleabi- oldconfig >/dev/null
set -o pipefail
make -j"$JOBS" ARCH=arm CROSS_COMPILE=arm-linux-musleabi- busybox
arm-linux-musleabi-strip busybox
cp busybox "$OUT/busybox-1.38.0"
cd "$SRC"

echo "==> building initramfs (gzip, 9P2000.u mount, BusyBox 1.38.0)"
# 3.19's 9P client defaults to 9P2000.L; the emulated 9P server (ldlt-arm9p)
# speaks 9P2000.u. Repack as gzip with a Brix init that mounts the host share
# at /mnt/share and keeps the familiar "~ #" prompt.
initramfs_root="/tmp/initramfs-$KVER-root"
rm -rf "$initramfs_root"
mkdir -p "$initramfs_root"
(
    cd "$initramfs_root"
    lzop -dc /repo/misc/base-rootfs.cpio.lzo | cpio -idmu --quiet
    cat > init <<'EOF'
#!/bin/sh

echo "Mounting procfs"
/bin/mount -t proc none /proc

echo "Mounting share at /mnt/share"
mkdir -p /mnt/share
/bin/mount -t 9p -o trans=virtio,version=9p2000.u share /mnt/share

cd /root
export HOME=/root
PS1='~ # '
export PS1
/bin/stty -echo 2>/dev/null || true
exec /bin/setsid /bin/cttyhack /bin/sh -i
EOF
    chmod 0755 init
    # Replace the old BusyBox and its applet links with the new build.
    find . -type l -print | while IFS= read -r link; do
        target=$(readlink "$link")
        case "$target" in
            *busybox) rm -f "$link" ;;
        esac
    done
    ( cd "$BUSYBOX_BUILD" && make ARCH=arm CROSS_COMPILE=arm-linux-musleabi- \
        CONFIG_PREFIX="$initramfs_root" install >/dev/null )
    # BusyBox installs setsid under /usr/bin.
    ln -sf busybox "$initramfs_root/bin/setsid"
    # Basic static devices and group database needed by common tools (dd,
    # groups, /dev/urandom readers).
    mkdir -p "$initramfs_root/dev" "$initramfs_root/etc"
    [ -e "$initramfs_root/dev/zero" ] || mknod -m 0666 "$initramfs_root/dev/zero" c 1 5
    [ -e "$initramfs_root/dev/random" ] || mknod -m 0666 "$initramfs_root/dev/random" c 1 8
    [ -e "$initramfs_root/dev/urandom" ] || mknod -m 0666 "$initramfs_root/dev/urandom" c 1 9
    [ -f "$initramfs_root/etc/group" ] || printf 'root:x:0:\n' > "$initramfs_root/etc/group"
    find . -print | LC_ALL=C sort | cpio -o -H newc --quiet \
        | gzip -9 -n > "$OUT/initramfs-$KVER.cpio.gz"
)
rm -rf "$initramfs_root"
cd "$SRC"
initrd_bytes=$(stat -c %s "$OUT/initramfs-$KVER.cpio.gz")
initrd_end=$(printf '0x%08x' $((0x00800000 + initrd_bytes)))

echo "==> building DTB"
sed -e "s/@INITRD_START@/0x00800000/" \
    -e "s/@INITRD_END@/$initrd_end/" \
    "$REPO/misc/linux-3.19/vexpress-brix-3.19.dts.in" \
    > "$OUT/vexpress-brix-3.19.dts"
dtc -I dts -O dtb -o "$OUT/vexpress-brix-3.19.dtb" "$OUT/vexpress-brix-3.19.dts"

cp arch/arm/boot/Image "$OUT/Image-$KVER"
cp .config "$OUT/config-$KVER"

{
    echo "kernel: linux-$KVER"
    echo "compiler: $(arm-linux-gnueabi-gcc --version | head -n 1)"
    echo "image_bytes: $(stat -c %s "$OUT/Image-$KVER")"
    echo "dtb_bytes: $(stat -c %s "$OUT/vexpress-brix-3.19.dtb")"
    echo "initramfs_bytes: $initrd_bytes"
    echo "initramfs_end: $initrd_end"
    echo "busybox_version: 1.38.0"
    echo "busybox_bytes: $(stat -c %s "$OUT/busybox-1.38.0")"
    echo "busybox_toolchain: $(/opt/musl/bin/arm-linux-musleabi-gcc --version | head -n 1)"
    echo "image_sha256: $(sha256sum "$OUT/Image-$KVER" | cut -d' ' -f1)"
    echo "dtb_sha256: $(sha256sum "$OUT/vexpress-brix-3.19.dtb" | cut -d' ' -f1)"
    echo "initramfs_sha256: $(sha256sum "$OUT/initramfs-$KVER.cpio.gz" | cut -d' ' -f1)"
    echo "busybox_sha256: $(sha256sum "$OUT/busybox-1.38.0" | cut -d' ' -f1)"
    echo "config_sha256: $(sha256sum "$OUT/config-$KVER" | cut -d' ' -f1)"
} > "$OUT/build-info.txt"

echo "==> done"
cat "$OUT/build-info.txt"
