# Linux 5.15 for Brix on Linux (Lodolite ARM)

> Part of the **Brix on Linux** experiment — a subset/build of
> [Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
> full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
> lives at <https://brix.lodolite.studio/>. The stock initramfs produced by this
> build is the **generic** BusyBox variant; `scripts/pack-brix-initramfs.sh`
> derives the Brix-on-Linux variant stored in `web/linux/initramfs-*.cpio.gz`.

5.15 is the LTS after 4.19 and runs on the same Versatile Express A9 board.
It boots on `ldlt-arm-core` + `ldlt-arm-devs` with a 128 MiB default guest
(selectable 64–512 MiB in the browser) and the same BusyBox 1.38.0 / 9P rootfs
as the 3.19 and 4.19 images. The browser
console exposes it as the `5.15.227` option next to `3.19.8` and `4.19.325`.

## Build

Run the 3.19 build first (it produces the shared BusyBox initramfs), then:

```sh
make linux-3.19-build   # once, for the BusyBox/9P rootfs
make linux-5.15-build
make linux-5.15-check
```

The build reuses the pinned Debian stretch / GCC 6.3 toolchain image and
downloads `linux-5.15.227.tar.xz` (SHA-256 pinned in
`build-in-container.sh`). Outputs:

```text
build/linux-5.15/Image-5.15.227               9,618,804 bytes
build/linux-5.15/vexpress-brix-5.15.dtb          3,275 bytes
build/linux-5.15/initramfs-5.15.227.cpio.gz     359,282 bytes
build/linux-5.15/config-5.15.227
build/linux-5.15/build-info.txt
```

The initramfs is loaded at **`0x0100_0000`** (16 MiB). The 5.15 Image is
9.62 MB, still under the 15.5 MiB threshold, so the 32 MiB fallback base is
not needed.

## Kernel config

`vexpress_defconfig` plus the Brix on Linux kernel overrides:

- `SMP=n`, `NR_CPUS=1`, `VMSPLIT_3G`, `ARM_LPAE=n`, `THUMB2_KERNEL=n`
- `VFP=n`, `NEON=n`, `CPU_IDLE=n`, `OABI_COMPAT=n`, `FPE_NWFPE=n`
  (the rootfs is EABI5, so the 4.19 OABI/NWFPE compatibility is not needed)
- `VIRTIO_MMIO=y`, `NET_9P=y`, `NET_9P_VIRTIO=y`, `9P_FS=y`
- `DEVTMPFS`/`DEVTMPFS_MOUNT`, PL011 console, gzip initrd, SP804
- `STACKPROTECTOR=n`, `RANDOMIZE_BASE=n`, `WERROR=n`

For the first boot these 5.15 defaults are disabled:

- `CPU_SW_DOMAIN_PAN` (domain-based uaccess)
- `HARDEN_BRANCH_PREDICTOR` / `HARDEN_BRANCH_HISTORY` (Cortex-A9 `BPIALL`)
- `STRICT_KERNEL_RWX` / `STRICT_MODULE_RWX`
- `ARM_PSCI`, `MCPM`, `ARCH_VEXPRESS_TC2_PM`, `ARCH_VEXPRESS_DCSCB`,
  `ARCH_VEXPRESS_SPC`
- `VMAP_STACK`, `RANDOMIZE_KSTACK_OFFSET`
- `INIT_ON_ALLOC_DEFAULT_ON` / `INIT_ON_FREE_DEFAULT_ON`, `DEBUG_INFO_BTF`
  (avoids `pahole`), `KASAN` / `KCSAN`

`CONFIG_EXPERT=y` is set only so the branch-predictor and memory-protection
prompts exist and can actually be disabled. `CONFIG_WERROR` is disabled
because GCC 6.3 emits warnings that newer kernels would otherwise turn into
build failures.

## Device tree

`vexpress-brix-5.15.dts.in` is deliberately minimal: CPU, GIC, 128 MiB default
RAM (`memory@0` has a second bank for up to 512 MiB), PL011, SP804 and
virtio-9p. The UART and timer use fixed clocks (24 MHz and
1 MHz), so the console and clocksource do not depend on the SP810/VExpress
config-bridge. There is no `arm,vexpress,config-bus`, `sysreg`, `dcc` or
poweroff node; the kernel boots without them. `bootargs` includes `nokaslr`.

As on 4.19, the kernel prints a harmless
`OF: amba_device_add() failed (-19) for .../timer@11000`; the `arm,sp804`
clocksource still registers and timer IRQs work.

## Core workaround: `v7_invalidate_l1`

5.15 still calls `v7_invalidate_l1()` unconditionally from `__v7_setup`. It
uses the set/way cache maintenance form `DCISW` (`MCR p15,0,Rt,c7,c6,2`),
which `ldlt-arm-core` 0.1.3 does not decode. There is no cache to invalidate
in the emulator, so `build-in-container.sh` patches the extracted kernel
source to make that function an immediate `ret lr`. This is a build-time
workaround, not a change to the committed kernel tarball. Once the core models
`DCISW`/`DCCSW`/`DCCISW`, the patch can be dropped (KI-14).

## Boot result

```text
~ # busybox 2>&1 | head -n 1
BusyBox v1.38.0 (2026-12-12 09:41:26 UTC) multi-call binary.
~ # echo $((6*7))
42
~ # mount | grep /mnt/share
share on /mnt/share type 9p (rw,sync,dirsync,relatime,access=user,msize=65536,trans=virtio,version=9p2000.u)
```

Native `--stop-at-shell`: 317,546,448 steps, `undefined=0`:

```text
steps: 317546448
pc:    0xc03b8230
cpsr:  0x40000093 (mode 0x13)
traps: svc=147 irq=30812 undefined=0 data_abort=44 prefetch_abort=40
uart:  ~ #
```

See [`docs/results/2026-12-12-linux-5.15.md`](../../docs/results/2026-12-12-linux-5.15.md).
