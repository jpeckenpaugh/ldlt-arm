#!/bin/bash
# Runs inside the pinned brix-linux-3.19 toolchain container.
# Produces /out/Image-4.19.325, vexpress-brix-4.19.dtb,
# initramfs-4.19.325.cpio.gz, config-4.19.325 and build-info.txt.
set -euo pipefail

KVER=4.19.325
KMAJOR=v4.x
SRC="/work/linux-$KVER"
TARBALL="/work/linux-$KVER.tar.xz"
OUT=/out
REPO=/repo
CROSS=arm-linux-gnueabi-
JOBS="$(nproc)"
INITRAMFS_BASE=0x01000000

mkdir -p "$OUT"

if [ ! -f "$TARBALL" ]; then
    echo "==> downloading linux-$KVER"
    rm -f "$TARBALL.part"
    wget --tries=3 --timeout=60 --no-check-certificate -O "$TARBALL.part" \
        "https://cdn.kernel.org/pub/linux/kernel/$KMAJOR/linux-$KVER.tar.xz"
    mv "$TARBALL.part" "$TARBALL"
fi

echo "==> verifying linux-$KVER tarball"
echo "607bed7de5cda31a443df4c8a78dbe5e8a9ad31afde2a4d28fe99ab4730e8de1  $TARBALL" \
    | sha256sum -c -

if [ -d "$SRC" ]; then
    echo "==> resetting source tree"
    rm -rf "$SRC"
fi

echo "==> extracting linux-$KVER"
tar -C /work -xf "$TARBALL"

cd "$SRC"

# arm-core 0.1.2 models cache maintenance by MVA (DCIMVAC/DCCMVAC/DCCIMVAC)
# but not the set/way form DCISW (MCR p15,0,Rt,c7,c6,2). 4.19's
# v7_invalidate_l1() runs unconditionally from __v7_setup and loops over
# CCSIDR; 3.19 used v7_flush_dcache_louis(), which is a no-op here because
# CLIDR reads as zero. There is no cache to invalidate in the emulator, so
# turn the function into an immediate return until the core grows DCISW.
CACHE_V7=arch/arm/mm/cache-v7.S
if ! grep -q "brix: no caches to invalidate" "$CACHE_V7"; then
    awk '/^ENTRY\(v7_invalidate_l1\)$/ {
             print
             print "\tret\tlr\t\t@ brix: no caches to invalidate (core lacks DCISW)"
             next
         }
         { print }' "$CACHE_V7" > "$CACHE_V7.new"
    mv "$CACHE_V7.new" "$CACHE_V7"
fi

# Debian's GCC 6 defaults to PIE. Keep the kernel and host tools non-PIE.
PIE_CFLAGS="-fno-PIE"
HOST_PIE_FLAGS="-fno-PIE -no-pie"
HOST_LD_FLAGS="-no-pie"

echo "==> vexpress_defconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" vexpress_defconfig

echo "==> applying Lodolite Brix overrides"
scripts/config --disable SMP
scripts/config --set-val NR_CPUS 1
scripts/config --disable VMSPLIT_2G
scripts/config --enable VMSPLIT_3G
scripts/config --disable VFP
scripts/config --disable NEON
scripts/config --enable OABI_COMPAT
scripts/config --enable FPE_NWFPE
scripts/config --enable FPE_NWFPE_XP
scripts/config --enable KUSER_HELPERS
scripts/config --disable CPU_IDLE
scripts/config --disable THUMB2_KERNEL
scripts/config --disable ARM_LPAE
scripts/config --enable ARM_PATCH_PHYS_VIRT
scripts/config --enable RD_LZO
scripts/config --enable RD_GZIP
scripts/config --enable BLK_DEV_INITRD
scripts/config --enable DEVTMPFS
scripts/config --enable DEVTMPFS_MOUNT
scripts/config --enable SERIAL_AMBA_PL011
scripts/config --enable SERIAL_AMBA_PL011_CONSOLE
scripts/config --enable VIRTIO_MMIO
scripts/config --enable NET_9P
scripts/config --enable NET_9P_VIRTIO
scripts/config --enable 9P_FS
scripts/config --enable ARM_TIMER_SP804
# 4.19 turns on new security/coherency paths by default. Disable them for the
# first boot; re-enable one at a time once the shell is stable.
scripts/config --disable ARM_PSCI
scripts/config --disable MCPM
scripts/config --disable ARCH_VEXPRESS_TC2_PM
scripts/config --disable ARCH_VEXPRESS_DCSCB
scripts/config --disable ARCH_VEXPRESS_SPC
scripts/config --disable CPU_SW_DOMAIN_PAN
# HARDEN_BRANCH_PREDICTOR/HARDEN_BRANCH_HISTORY default to y but only have a
# prompt when EXPERT is enabled. Cortex-A9 selects the BPIALL workaround, which
# arm-core does not decode yet, so expose the prompts and turn both off.
scripts/config --enable EXPERT
scripts/config --disable HARDEN_BRANCH_PREDICTOR
scripts/config --disable HARDEN_BRANCH_HISTORY
scripts/config --disable STRICT_KERNEL_RWX
scripts/config --disable STRICT_MODULE_RWX
scripts/config --disable RANDOMIZE_BASE
scripts/config --disable STACKPROTECTOR
scripts/config --disable STACKPROTECTOR_STRONG

echo "==> olddefconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" olddefconfig

echo "==> final config (selected options)"
grep -E '^(CONFIG_(SMP|NR_CPUS|VMSPLIT_3G|VMSPLIT_2G|VFP|NEON|OABI_COMPAT|FPE_NWFPE|KUSER_HELPERS|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|ARM_PATCH_PHYS_VIRT|RD_GZIP|STACKPROTECTOR|RANDOMIZE_BASE|BLK_DEV_INITRD|VIRTIO_MMIO|NET_9P|NET_9P_VIRTIO|9P_FS|DEVTMPFS|SERIAL_AMBA_PL011_CONSOLE|ARCH_VEXPRESS|ARM_TIMER_SP804|CPU_SW_DOMAIN_PAN|HARDEN_BRANCH_PREDICTOR|HARDEN_BRANCH_HISTORY|STRICT_KERNEL_RWX)=|# CONFIG_(SMP|VMSPLIT_2G|VFP|NEON|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|STACKPROTECTOR|RANDOMIZE_BASE|CPU_SW_DOMAIN_PAN|HARDEN_BRANCH_PREDICTOR|HARDEN_BRANCH_HISTORY|STRICT_KERNEL_RWX) is not set)' .config || true

echo "==> building Image"
make -j"$JOBS" ARCH=arm CROSS_COMPILE="$CROSS" \
    HOSTCFLAGS="-O2 $HOST_PIE_FLAGS -std=gnu89" \
    HOSTLDFLAGS="$HOST_LD_FLAGS" \
    KCFLAGS="$PIE_CFLAGS" KAFLAGS="$PIE_CFLAGS" \
    Image

# Reuse the 3.19 BusyBox 1.38.0 / 9P initramfs; it is a kernel-independent
# EABI rootfs and already mounts /mnt/share with 9p2000.u.
INITRAMFS_SRC="$REPO/build/linux-3.19/initramfs-3.19.8.cpio.gz"
if [ ! -f "$INITRAMFS_SRC" ]; then
    echo "build-in-container: missing $INITRAMFS_SRC (run make linux-3.19-build)" >&2
    exit 1
fi
cp "$INITRAMFS_SRC" "$OUT/initramfs-$KVER.cpio.gz"
initrd_bytes=$(stat -c %s "$OUT/initramfs-$KVER.cpio.gz")
initrd_end=$(printf '0x%08x' $((INITRAMFS_BASE + initrd_bytes)))

echo "==> building DTB"
sed -e "s/@INITRD_START@/$INITRAMFS_BASE/" \
    -e "s/@INITRD_END@/$initrd_end/" \
    "$REPO/misc/linux-4.19/vexpress-brix-4.19.dts.in" \
    > "$OUT/vexpress-brix-4.19.dts"
dtc -I dts -O dtb -o "$OUT/vexpress-brix-4.19.dtb" "$OUT/vexpress-brix-4.19.dts"

cp arch/arm/boot/Image "$OUT/Image-$KVER"
cp .config "$OUT/config-$KVER"

image_bytes=$(stat -c %s "$OUT/Image-$KVER")
if [ "$image_bytes" -ge $((INITRAMFS_BASE - 0x8000)) ]; then
    echo "build-in-container: Image ($image_bytes bytes) overlaps initramfs base $INITRAMFS_BASE" >&2
    exit 1
fi

{
    echo "kernel: linux-$KVER"
    echo "compiler: $(arm-linux-gnueabi-gcc --version | head -n 1)"
    echo "image_bytes: $image_bytes"
    echo "dtb_bytes: $(stat -c %s "$OUT/vexpress-brix-4.19.dtb")"
    echo "initramfs_bytes: $initrd_bytes"
    echo "initramfs_base: $INITRAMFS_BASE"
    echo "initramfs_end: $initrd_end"
    echo "initramfs: reused 3.19 BusyBox 1.38.0 rootfs"
    echo "image_sha256: $(sha256sum "$OUT/Image-$KVER" | cut -d' ' -f1)"
    echo "dtb_sha256: $(sha256sum "$OUT/vexpress-brix-4.19.dtb" | cut -d' ' -f1)"
    echo "initramfs_sha256: $(sha256sum "$OUT/initramfs-$KVER.cpio.gz" | cut -d' ' -f1)"
    echo "config_sha256: $(sha256sum "$OUT/config-$KVER" | cut -d' ' -f1)"
} > "$OUT/build-info.txt"

echo "==> done"
cat "$OUT/build-info.txt"
