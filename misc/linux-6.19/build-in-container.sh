#!/bin/bash
# Runs inside the pinned brix-linux-3.19 toolchain container.
# Produces /out/Image-6.19.14, vexpress-brix-6.19.dtb,
# initramfs-6.19.14.cpio.gz, config-6.19.14 and build-info.txt.
set -euo pipefail

KVER=6.19.14
KMAJOR=v6.x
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
echo "cde8bf6739be4a0777fedbbba5330b8188c55680c45a922a4dfa289cbec6f185  $TARBALL" \
    | sha256sum -c -

if [ -d "$SRC" ]; then
    # Reuse the extracted tree so iterative builds are incremental. The build
    # re-applies vexpress_defconfig and every source patch below, so a stale
    # .config cannot leak into the result.
    echo "==> reusing source tree"
else
    echo "==> extracting linux-$KVER"
    tar -C /work -xf "$TARBALL"
fi

cd "$SRC"

# arm-core 0.1.2 models cache maintenance by MVA (DCIMVAC/DCCMVAC/DCCIMVAC)
# but not the set/way form DCISW (MCR p15,0,Rt,c7,c6,2). 6.19's
# v7_invalidate_l1() runs unconditionally from __v7_setup; there is no cache to
# invalidate in the emulator, so turn the function into an immediate return.
# Guarded so a future tree that drops the symbol still builds.
CACHE_V7=arch/arm/mm/cache-v7.S
if grep -q '^ENTRY(v7_invalidate_l1)$' "$CACHE_V7"; then
    echo "==> patching v7_invalidate_l1 (core lacks DCISW)"
    awk '/^ENTRY\(v7_invalidate_l1\)$/ {
             print
             print "\tret\tlr\t\t@ brix: no caches to invalidate (core lacks DCISW)"
             next
         }
         { print }' "$CACHE_V7" > "$CACHE_V7.new"
    mv "$CACHE_V7.new" "$CACHE_V7"
else
    echo "==> v7_invalidate_l1 not present; no cache patch needed"
fi

# ldlt-arm-core 0.1.2 treats unimplemented CP15 ID-register reads as undefined
# instructions. 6.19's cpuid_init_hwcaps() reads two registers the core does
# not decode:
#   ISAR6  mrc p15, 0, Rt, c0, c2, 7   (first fault: c0a5749c)
#   PFR2   mrc p15, 0, Rt, c0, c3, 4   (would be next)
# A real A9 RAZs (or Linux would not boot), so report both as zero. This is a
# kernel build-time workaround; the published core is untouched.
CPUID_SRC=arch/arm/kernel/setup.c
if grep -q 'isar6 = read_cpuid_ext(CPUID_EXT_ISAR6);' "$CPUID_SRC"; then
    echo "==> patching cpuid_init_hwcaps (core lacks ISAR6/PFR2)"
    sed -i \
        -e 's/isar6 = read_cpuid_ext(CPUID_EXT_ISAR6);/isar6 = 0; \/* brix: core UNDEFs c0,c2,7 *\//' \
        -e 's/pfr2 = read_cpuid_ext(CPUID_EXT_PFR2);/pfr2 = 0; \/* brix: core UNDEFs c0,c3,4 *\//' \
        "$CPUID_SRC"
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
scripts/config --disable OABI_COMPAT
scripts/config --disable FPE_NWFPE
scripts/config --disable FPE_NWFPE_XP
scripts/config --enable KUSER_HELPERS
scripts/config --disable CPU_IDLE
scripts/config --disable THUMB2_KERNEL
scripts/config --disable ARM_LPAE
scripts/config --enable ARM_PATCH_PHYS_VIRT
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
# 6.19 turns on new security/coherency paths by default. Disable them for the
# first boot; re-enable one at a time once the shell is stable.
scripts/config --enable EXPERT
scripts/config --disable ARM_PSCI
scripts/config --disable ARM_PSCI_FW
scripts/config --disable MCPM
scripts/config --disable ARCH_VEXPRESS_TC2_PM
scripts/config --disable ARCH_VEXPRESS_DCSCB
scripts/config --disable ARCH_VEXPRESS_SPC
scripts/config --disable ARM_PAN
scripts/config --disable CPU_SW_DOMAIN_PAN
scripts/config --disable HARDEN_BRANCH_PREDICTOR
scripts/config --disable HARDEN_BRANCH_HISTORY
scripts/config --disable STRICT_KERNEL_RWX
scripts/config --disable STRICT_MODULE_RWX
scripts/config --disable RANDOMIZE_BASE
scripts/config --disable STACKPROTECTOR
scripts/config --disable STACKPROTECTOR_STRONG
scripts/config --disable VMAP_STACK
scripts/config --disable RANDOMIZE_KSTACK_OFFSET
scripts/config --disable KSTACK_ERASE
scripts/config --disable INIT_ON_ALLOC_DEFAULT_ON
scripts/config --disable INIT_ON_FREE_DEFAULT_ON
scripts/config --disable INIT_STACK_ALL_ZERO
scripts/config --disable INIT_STACK_ALL_PATTERN
scripts/config --disable DEBUG_INFO_BTF
scripts/config --disable KASAN
scripts/config --disable KCSAN
scripts/config --disable CPU_MITIGATIONS
scripts/config --disable RANDOM_KMALLOC_CACHES
scripts/config --disable FORTIFY_SOURCE
# 6.19 can turn warnings into build failures; GCC 6.3 emits new warnings on a
# kernel built for newer compiler defaults, so keep WERROR off.
scripts/config --disable WERROR

echo "==> olddefconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" olddefconfig

echo "==> final config (selected options)"
grep -E '^(CONFIG_(SMP|NR_CPUS|VMSPLIT_3G|VMSPLIT_2G|VFP|NEON|OABI_COMPAT|FPE_NWFPE|KUSER_HELPERS|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|ARM_PATCH_PHYS_VIRT|RD_GZIP|STACKPROTECTOR|RANDOMIZE_BASE|BLK_DEV_INITRD|VIRTIO_MMIO|NET_9P|NET_9P_VIRTIO|9P_FS|DEVTMPFS|SERIAL_AMBA_PL011_CONSOLE|ARCH_VEXPRESS|ARM_TIMER_SP804|CPU_SW_DOMAIN_PAN|HARDEN_BRANCH_PREDICTOR|HARDEN_BRANCH_HISTORY|STRICT_KERNEL_RWX|CPU_MITIGATIONS)=|# CONFIG_(SMP|VMSPLIT_2G|VFP|NEON|CPU_IDLE|ARM_ARCH_TIMER|THUMB2_KERNEL|ARM_LPAE|STACKPROTECTOR|RANDOMIZE_BASE|CPU_SW_DOMAIN_PAN|HARDEN_BRANCH_PREDICTOR|HARDEN_BRANCH_HISTORY|STRICT_KERNEL_RWX|CPU_MITIGATIONS) is not set)' .config || true

echo "==> building Image"
make -j"$JOBS" ARCH=arm CROSS_COMPILE="$CROSS" \
    HOSTCFLAGS="-O2 $HOST_PIE_FLAGS" \
    HOSTLDFLAGS="$HOST_LD_FLAGS" \
    KCFLAGS="$PIE_CFLAGS" KAFLAGS="$PIE_CFLAGS" \
    Image

cp arch/arm/boot/Image "$OUT/Image-$KVER"
image_bytes=$(stat -c %s "$OUT/Image-$KVER")

# Reuse the 3.19 BusyBox 1.38.0 / 9P initramfs; it is a kernel-independent
# EABI rootfs and already mounts /mnt/share with 9p2000.u (still accepted by 6.19).
INITRAMFS_SRC="$REPO/build/linux-3.19/initramfs-3.19.8.cpio.gz"
if [ ! -f "$INITRAMFS_SRC" ]; then
    echo "build-in-container: missing $INITRAMFS_SRC (run make linux-3.19-build)" >&2
    exit 1
fi
cp "$INITRAMFS_SRC" "$OUT/initramfs-$KVER.cpio.gz"
initrd_bytes=$(stat -c %s "$OUT/initramfs-$KVER.cpio.gz")

# 16 MiB is enough while the kernel Image stays below 15.5 MiB; otherwise move
# the initrd to 32 MiB so the two never overlap.
if [ "$image_bytes" -ge $((0x01000000 - 0x8000)) ]; then
    INITRAMFS_BASE=0x02000000
else
    INITRAMFS_BASE=0x01000000
fi
initrd_end=$(printf '0x%08x' $((INITRAMFS_BASE + initrd_bytes)))
if [ "$initrd_end" -gt $((0x08000000)) ]; then
    echo "build-in-container: initrd end $initrd_end exceeds 128 MiB RAM" >&2
    exit 1
fi

echo "==> building DTB (initrd base $INITRAMFS_BASE)"
sed -e "s/@INITRD_START@/$INITRAMFS_BASE/" \
    -e "s/@INITRD_END@/$initrd_end/" \
    "$REPO/misc/linux-6.19/vexpress-brix-6.19.dts.in" \
    > "$OUT/vexpress-brix-6.19.dts"
dtc -I dts -O dtb -o "$OUT/vexpress-brix-6.19.dtb" "$OUT/vexpress-brix-6.19.dts"

cp .config "$OUT/config-$KVER"

{
    echo "kernel: linux-$KVER"
    echo "compiler: $(arm-linux-gnueabi-gcc --version | head -n 1)"
    echo "image_bytes: $image_bytes"
    echo "dtb_bytes: $(stat -c %s "$OUT/vexpress-brix-6.19.dtb")"
    echo "initramfs_bytes: $initrd_bytes"
    echo "initramfs_base: $INITRAMFS_BASE"
    echo "initramfs_end: $initrd_end"
    echo "initramfs: reused 3.19 BusyBox 1.38.0 rootfs"
    echo "image_sha256: $(sha256sum "$OUT/Image-$KVER" | cut -d' ' -f1)"
    echo "dtb_sha256: $(sha256sum "$OUT/vexpress-brix-6.19.dtb" | cut -d' ' -f1)"
    echo "initramfs_sha256: $(sha256sum "$OUT/initramfs-$KVER.cpio.gz" | cut -d' ' -f1)"
    echo "config_sha256: $(sha256sum "$OUT/config-$KVER" | cut -d' ' -f1)"
} > "$OUT/build-info.txt"

echo "==> done"
cat "$OUT/build-info.txt"
