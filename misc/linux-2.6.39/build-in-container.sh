#!/bin/bash
# Runs inside the pinned brix-linux-3.19 toolchain container.
# Produces /out/Image-2.6.39.4, initramfs-2.6.39.4.cpio.gz,
# config-2.6.39.4 and build-info.txt.
#
# 2.6.39.4 is pre-device-tree.  There is no DTB and no vexpress DTS: the
# board is arch/arm/mach-vexpress/v2m.c + ATAGS.  The emulator RAM is at
# physical 0, so the one required board patch is PLAT_PHYS_OFFSET -> 0.
# The stock timer layout already fits the model: V2M_TIMER0 and V2M_TIMER1
# are the two channels of the single SP804 block at 0x10011000, and both use
# IRQ 34, which is the modelled dual timer.
set -euo pipefail

KVER=2.6.39.4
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
        "https://cdn.kernel.org/pub/linux/kernel/v2.6/linux-$KVER.tar.xz"
    mv "$TARBALL.part" "$TARBALL"
fi

echo "==> verifying linux-$KVER tarball"
echo "63c89dd833a67d21f4a0002b92826e3a5380153097d9ec29d62a884ca5310105  $TARBALL" \
    | sha256sum -c -

if [ -d "$SRC" ]; then
    echo "==> resetting source tree"
    rm -rf "$SRC"
fi

echo "==> extracting linux-$KVER"
tar -C /work -xf "$TARBALL"

cd "$SRC"

# 2.6.39 predates compiler-gcc6.h.  GCC 6 is close enough to GCC 4 for the
# attributes this tree uses; GCC 5/6 need the same __visible-free shim 3.19
# uses.  Keep the include pointed at the newest header the tree ships.
cat > include/linux/compiler-gcc6.h <<'EOF'
#include <linux/compiler-gcc4.h>
EOF

# --- board adaptation -------------------------------------------------------
# 2.6.39 has no DTB.  Apply the Lodolite Brix VExpress board patch:
#  - PLAT_PHYS_OFFSET -> 0 (the emulator maps RAM at physical 0)
#  - Makefile.boot base addresses follow it
#  - register only modelled AMBA devices (amba_device_register reads each
#    peripheral-ID window; AACI/MMCI/KMI/UART1-3/WDT/RTC and the CT-CA9X4
#    CLCD/DMC/SMC/GPIO blocks are absent)
# v2m.c's clocksource (V2M_TIMER1) and clockevents (V2M_TIMER0) already land
# on the two channels of the modelled SP804 at 0x10011000, both IRQ 34.
echo "==> adding virtio-mmio (9P) to the 2.6 tree"
# Linux 2.6.39 predates the virtio-mmio transport (added in 3.2).  Backport
# the 3.2 driver and register the host device as a platform device.
cp "$REPO/misc/linux-2.6.39/virtio_mmio.c" drivers/virtio/
cp "$REPO/misc/linux-2.6.39/virtio_mmio.h" include/linux/
cat >> drivers/virtio/Kconfig <<'EOF'

config VIRTIO_MMIO
	tristate "Platform bus driver for memory mapped virtio devices (EXPERIMENTAL)"
	depends on EXPERIMENTAL
	select VIRTIO
	select VIRTIO_RING
	---help---
	  This drivers provides support for virtio based paravirtual device
	  drivers over a memory mapped transport.  The Lodolite Brix VExpress board
	  registers the 9P device statically at 0x10015000.

	  If unsure, say N.
EOF
echo 'obj-$(CONFIG_VIRTIO_MMIO) += virtio_mmio.o' >> drivers/virtio/Makefile
# 2.6 only sources drivers/virtio/Kconfig from KVM arch sections, not ARM.
# Source it globally so VIRTIO/VIRTIO_MMIO can be selected on VExpress.
echo 'source "drivers/virtio/Kconfig"' >> drivers/Kconfig
patch -p1 < "$REPO/misc/linux-2.6.39/virtio-mmio-board.patch"

echo "==> applying Lodolite Brix VExpress board patch"
patch -p1 < "$REPO/misc/linux-2.6.39/board-brix.patch"

# --- toolchain compatibility -------------------------------------------------
# Perl 5.24 (stretch) removed `defined(@array)`, used by 2.6's timeconst.pl.
sed -i 's/if (!defined(@val))/if (!@val)/' kernel/timeconst.pl

# Debian's GCC 6 defaults to PIE. 2.6.39 predates PIE and links the kernel at
# a fixed physical address, so build both host tools and target objects
# non-PIE.  -fgnu89-inline keeps the pre-C99 inline semantics this tree and
# its userspace headers assume.
PIE_CFLAGS="-fno-PIE -fgnu89-inline"
HOST_PIE_FLAGS="-fno-PIE -no-pie"
HOST_LD_FLAGS="-no-pie"

echo "==> vexpress_defconfig"
make ARCH=arm CROSS_COMPILE="$CROSS" vexpress_defconfig

echo "==> applying Lodolite Brix overrides"
# Single core; the machine has no SCU/TWD.
scripts/config --disable SMP
scripts/config --set-val NR_CPUS 1
scripts/config --disable HOTPLUG_CPU
# 3G user/kernel split; arm-core models TTBCR.N=0 / TTBR0.
scripts/config --disable VMSPLIT_2G
scripts/config --enable VMSPLIT_3G
# The base rootfs is OABI/FPA-compatible; keep NWFPE and OABI, drop
# hardware VFP/NEON (not modelled).
scripts/config --enable AEABI
scripts/config --enable OABI_COMPAT
scripts/config --enable FPE_NWFPE
scripts/config --enable FPE_NWFPE_XP
scripts/config --disable VFP
scripts/config --disable NEON
scripts/config --disable THUMB2_KERNEL
scripts/config --disable MODULES
# Ramdisk + console + a tiny rootfs.
scripts/config --enable BLK_DEV_INITRD
scripts/config --enable RD_GZIP
# The base initramfs carries static /dev nodes; devtmpfs is not needed and
# its 2.6.39 allocator interactions are not worth debugging before the shell.
scripts/config --disable DEVTMPFS
scripts/config --disable DEVTMPFS_MOUNT
scripts/config --enable PROC_FS
scripts/config --enable SYSFS
scripts/config --enable TMPFS
scripts/config --enable SERIAL_AMBA_PL011
scripts/config --enable SERIAL_AMBA_PL011_CONSOLE
# 9P over the host's legacy virtio-mmio device (0x10015000, IRQ 47).
scripts/config --enable EXPERIMENTAL
scripts/config --enable VIRTIO
scripts/config --enable VIRTIO_RING
scripts/config --enable VIRTIO_MMIO
scripts/config --enable NET_9P
scripts/config --enable NET_9P_VIRTIO
scripts/config --enable 9P_FS
# Early printk via the machine debug-macro (physical 0x10009000), so the
# first boot can be followed before the PL011 driver's arch_initcall.
scripts/config --enable DEBUG_LL
scripts/config --enable EARLY_PRINTK
scripts/config --enable DEBUG_KERNEL
# Drop every driver whose MMIO is not modelled. The board still registers
# the AMBA/platform devices, but with no driver they are never probed, so
# they cannot fault on the absent 0x10020000/0x100e* windows.
scripts/config --disable MTD
scripts/config --disable ATA
# 9P needs the network stack (NET + INET) even though it has no netdevice.
scripts/config --enable NET
scripts/config --enable INET
scripts/config --disable NETDEVICES
scripts/config --disable SMSC911X
scripts/config --disable USB
scripts/config --disable USB_ISP1760_HCD
scripts/config --disable USB_STORAGE
scripts/config --disable MMC
scripts/config --disable MMC_ARMMMCI
scripts/config --disable FB
scripts/config --disable FB_ARMCLCD
scripts/config --disable FRAMEBUFFER_CONSOLE
scripts/config --disable SOUND
scripts/config --disable SND
scripts/config --disable SND_ARMAACI
scripts/config --disable RTC_CLASS
scripts/config --disable RTC_DRV_PL031
scripts/config --disable SERIO_AMBAKMI
scripts/config --disable CACHE_L2X0
scripts/config --disable PROFILING
scripts/config --disable OPROFILE
# 2.6.39's SLUB freelist handling trips on this core/toolchain combination
# (slab freelist heads come back as stale ASCII pointers during vt init).
# SLAB is simpler and has no per-cpu double-cmpxchg path.
scripts/config --disable SLUB
scripts/config --enable SLAB
scripts/config --disable DEBUG_INFO
scripts/config --disable DETECT_HUNG_TASK
scripts/config --disable IKCONFIG
scripts/config --disable IKCONFIG_PROC

echo "==> oldconfig"
set +o pipefail
yes "" | make ARCH=arm CROSS_COMPILE="$CROSS" oldconfig >/dev/null
set -o pipefail

echo "==> final config (selected options)"
grep -E '^(CONFIG_(SMP|NR_CPUS|VMSPLIT_3G|VMSPLIT_2G|AEABI|OABI_COMPAT|FPE_NWFPE|VFP|NEON|THUMB2_KERNEL|BLK_DEV_INITRD|RD_GZIP|DEVTMPFS|SERIAL_AMBA_PL011_CONSOLE|ARCH_VEXPRESS|ARCH_VEXPRESS_CA9X4|ARM_GIC|ARM_TIMER_SP804|CACHE_L2X0|NET|INET|VIRTIO|VIRTIO_MMIO|NET_9P|NET_9P_VIRTIO|9P_FS)=|# CONFIG_(SMP|VMSPLIT_2G|VFP|NEON|THUMB2_KERNEL|CACHE_L2X0) is not set)' .config || true

echo "==> building Image"
make -j"$JOBS" ARCH=arm CROSS_COMPILE="$CROSS" \
    HOSTCFLAGS="-O2 $HOST_PIE_FLAGS" \
    HOSTLDFLAGS="$HOST_LD_FLAGS" \
    KCFLAGS="$PIE_CFLAGS" KAFLAGS="-fno-PIE" \
    Image

# 2.6 has no LZO initrd support.  Start from the shared 3.19 BusyBox 1.38.0
# (musl-static EABI) rootfs, which is the same userspace all the newer kernels
# use.  The 3.19 rootfs relies on devtmpfs; 2.6 has DEVTMPFS=n, so copy the
# static /dev nodes from the base rootfs and add /root + the 2.6 init.
echo "==> repacking initramfs as gzip (BusyBox 1.38.0)"
IR=/tmp/initramfs-2.6
DEVSRC=/tmp/initramfs-2.6-dev
rm -rf "$IR" "$DEVSRC"
mkdir -p "$IR" "$DEVSRC"
( cd "$IR" && gzip -dc "$REPO/build/linux-3.19/initramfs-3.19.8.cpio.gz" \
    | cpio -idm --no-absolute-filenames >/dev/null 2>&1 )
( cd "$DEVSRC" && lzop -dc "$REPO/misc/base-rootfs.cpio.lzo" \
    | cpio -idm --no-absolute-filenames >/dev/null 2>&1 )
rm -rf "$IR/dev"
cp -a "$DEVSRC/dev" "$IR/dev"
mkdir -p "$IR/root"
cat > "$IR/init" <<'EOF'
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
exec /bin/setsid /bin/cttyhack /bin/sh -i
EOF
chmod 0755 "$IR/init"
( cd "$IR" && find . -print0 | cpio --null -o -H newc 2>/dev/null | gzip -9 ) \
    > "$OUT/initramfs-$KVER.cpio.gz"
initrd_bytes=$(stat -c %s "$OUT/initramfs-$KVER.cpio.gz")
initrd_end=$(printf '0x%08x' $((INITRAMFS_BASE + initrd_bytes)))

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
    echo "initramfs_bytes: $initrd_bytes"
    echo "initramfs_base: $INITRAMFS_BASE"
    echo "initramfs_end: $initrd_end"
    echo "initramfs: 3.19 BusyBox 1.38.0 (musl EABI) + static base /dev (gzip)"
    echo "board: PLAT_PHYS_OFFSET=0, TIMER0/1 = single SP804 at 0x10011000"
    echo "9p: virtio-mmio backport, device at 0x10015000 IRQ 47, 9p2000.u"
    echo "boot: ATAGS (no DTB)"
    echo "image_sha256: $(sha256sum "$OUT/Image-$KVER" | cut -d' ' -f1)"
    echo "initramfs_sha256: $(sha256sum "$OUT/initramfs-$KVER.cpio.gz" | cut -d' ' -f1)"
    echo "config_sha256: $(sha256sum "$OUT/config-$KVER" | cut -d' ' -f1)"
} > "$OUT/build-info.txt"

echo "==> done"
cat "$OUT/build-info.txt"
