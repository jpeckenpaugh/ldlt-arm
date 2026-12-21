# Linux 4.19 for Brix on Linux (Lodolite ARM)

> Part of the **Brix on Linux** experiment — a subset/build of
> [Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
> full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
> lives at <https://brix.lodolite.studio/>. The stock initramfs produced by this
> build is the **generic** BusyBox variant; `scripts/pack-brix-initramfs.sh`
> derives the Brix-on-Linux variant stored in `web/linux/initramfs-*.cpio.gz`.

4.19 is the next LTS after 3.19 and the same Versatile Express A9 board. It
boots on `ldlt-arm-core` + `ldlt-arm-devs` with the same 64 MiB default guest
(selectable 64–512 MiB in the browser) and the same BusyBox 1.38.0 rootfs as
the 3.19 image. The browser console exposes it
as the `4.19.325` option next to `3.19.8`.

## Build

Run the 3.19 build first (it produces the shared BusyBox initramfs), then:

```sh
make linux-3.19-build   # once, for the BusyBox/9P rootfs
make linux-4.19-build
make linux-4.19-check
```

The build reuses the pinned Debian stretch / GCC 6.3 toolchain image and
downloads `linux-4.19.325.tar.xz` (SHA-256 pinned in
`build-in-container.sh`). Outputs:

```text
build/linux-4.19/Image-4.19.325               7,817,656 bytes
build/linux-4.19/vexpress-brix-4.19.dtb          3,275 bytes
build/linux-4.19/initramfs-4.19.325.cpio.gz     359,282 bytes
build/linux-4.19/config-4.19.325
build/linux-4.19/build-info.txt
```

The initramfs is loaded at **`0x0100_0000`** (16 MiB), because the 4.19 Image
is 7.82 MB and would otherwise approach the 3.19 8 MiB initrd base. The DTB
declares `linux,initrd-start/end` accordingly.

## Kernel config

`vexpress_defconfig` plus the Brix on Linux kernel overrides:

- `SMP=n`, `NR_CPUS=1`, `VMSPLIT_3G`, `ARM_LPAE=n`, `THUMB2_KERNEL=n`
- `VFP=n`, `NEON=n`, `CPU_IDLE=n`, `OABI_COMPAT=y`, `FPE_NWFPE=y`
- `VIRTIO_MMIO=y`, `NET_9P=y`, `NET_9P_VIRTIO=y`, `9P_FS=y`
- `DEVTMPFS`/`DEVTMPFS_MOUNT`, PL011 console, gzip initrd, SP804
- `STACKPROTECTOR=n`, `RANDOMIZE_BASE=n`

For the first boot these 4.19 defaults are disabled:

- `CPU_SW_DOMAIN_PAN` (domain-based uaccess)
- `HARDEN_BRANCH_PREDICTOR` / `HARDEN_BRANCH_HISTORY` (Cortex-A9 `BPIALL`)
- `STRICT_KERNEL_RWX` / `STRICT_MODULE_RWX`
- `ARM_PSCI`, `MCPM`, `ARCH_VEXPRESS_TC2_PM`, `ARCH_VEXPRESS_DCSCB`

They can be re-enabled one at a time once the core models the corresponding
paths. `CONFIG_EXPERT=y` is set only so the two branch-predictor options have
prompts and can actually be disabled.

## Device tree

`vexpress-brix-4.19.dts.in` is deliberately minimal: CPU, GIC, 64 MiB default
RAM (`memory@0` has a second bank for up to 512 MiB), PL011, SP804 and
virtio-9p. The UART and timer use fixed clocks (24 MHz and
1 MHz), so the console and clocksource do not depend on the SP810/VExpress
config-bridge. There is no `arm,vexpress,config-bus`, `sysreg`, `dcc` or
poweroff node; the kernel boots without them. `bootargs` includes `nokaslr`.

The kernel prints a harmless
`OF: amba_device_add() failed (-19) for .../timer@11000`; the `arm,sp804`
clocksource still registers and timer IRQs work.

## Core workaround: `v7_invalidate_l1`

4.19 calls `v7_invalidate_l1()` unconditionally from `__v7_setup`. It uses the
set/way cache maintenance form `DCISW` (`MCR p15,0,Rt,c7,c6,2`), which
`ldlt-arm-core` 0.1.3 does not decode. There is no cache to invalidate in the
emulator, so `build-in-container.sh` patches the extracted kernel source to
make that function an immediate `ret lr`. This is a build-time workaround, not
a change to the committed kernel tarball. Once the core models
`DCISW`/`DCCSW`/`DCCISW`, the patch can be dropped.

## Boot result

```text
~ # busybox 2>&1 | head -n 1
BusyBox v1.38.0 (2026-12-12 09:41:26 UTC) multi-call binary.
~ # echo $((6*7))
42
~ # mount | grep /mnt/share
share on /mnt/share type 9p (rw,sync,dirsync,relatime,access=user,trans=virtio,version=9p2000.u)
```

Native `--stop-at-shell`: 92,772,407 steps, `undefined=0`. Wasm headless check:
94.0M steps in ~3 s. See
[`docs/results/2026-12-12-linux-4.19.md`](../../docs/results/2026-12-12-linux-4.19.md).
