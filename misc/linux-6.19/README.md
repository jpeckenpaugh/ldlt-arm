# Linux 6.19 for Brix on Linux (Lodolite ARM)

> Part of the **Brix on Linux** experiment — a subset/build of
> [Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
> full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
> lives at <https://brix.lodolite.studio/>. The stock initramfs produced by this
> build is the **generic** BusyBox variant; `scripts/pack-brix-initramfs.sh`
> derives the Brix-on-Linux variant stored in `web/linux/initramfs-*.cpio.gz`.

6.19 is the newest kernel that still carries the Versatile Express A9 board
(`ARCH_VEXPRESS` in `arch/arm/mach-versatile/Kconfig`, `vexpress_defconfig`,
upstream DTS under `arch/arm/boot/dts/arm/`). It boots on `ldlt-arm-core` +
`ldlt-arm-devs` with a 128 MiB default guest (selectable 64–512 MiB in the
browser) and the same BusyBox 1.38.0 / 9P rootfs as the 3.19, 4.19 and 5.15
images.

This scaffold was copied from `misc/linux-5.15`, but the toolchain had to
change: 6.19's `scripts/Kconfig.include` enforces **GCC 8.1.0 or newer**, so
the 3.19/4.19/5.15 stretch image (GCC 6.3) is rejected. The build therefore
uses a dedicated Debian bullseye image (`misc/linux-6.19/Dockerfile`, GCC 10,
binutils 2.35), cached as `brix-linux-6.19`. It still reuses the 3.19
BusyBox/9P initramfs.

## Build

Run the 3.19 build first (it produces the shared BusyBox initramfs), then:

```sh
make linux-3.19-build   # once, for the BusyBox/9P rootfs
make linux-6.19-build
make linux-6.19-boot    # unlimited step cap
```

The build downloads `linux-6.19.14.tar.xz` and verifies its SHA-256
(`cde8bf6739be4a0777fedbbba5330b8188c55680c45a922a4dfa289cbec6f185`).
Outputs:

```text
build/linux-6.19/Image-6.19.14              11,863,728 bytes
build/linux-6.19/vexpress-brix-6.19.dtb         3,275 bytes
build/linux-6.19/initramfs-6.19.14.cpio.gz     359,282 bytes
build/linux-6.19/config-6.19.14
build/linux-6.19/build-info.txt
```

The initramfs is loaded at **`0x0100_0000`** (16 MiB). The 6.19 Image is
11.32 MiB, still under the 15.5 MiB threshold, so the 32 MiB fallback base is
not needed. If a future 6.19 Image grows to 15.5 MiB or more,
`build-in-container.sh` moves the initrd to `0x0200_0000` (32 MiB)
automatically and records the base in `build-info.txt`; `--initramfs-base`
and the Makefile variable must then match.

## Kernel config

`vexpress_defconfig` plus the Brix on Linux kernel overrides:

- `SMP=n`, `NR_CPUS=1`, `VMSPLIT_3G`, `ARM_LPAE=n`, `THUMB2_KERNEL=n`
- `VFP=n`, `NEON=n`, `CPU_IDLE=n`, `OABI_COMPAT=n`, `FPE_NWFPE=n`
  (the rootfs is EABI5, so no OABI/NWFPE compatibility is needed)
- `VIRTIO_MMIO=y`, `NET_9P=y`, `NET_9P_VIRTIO=y`, `9P_FS=y`
- `DEVTMPFS`/`DEVTMPFS_MOUNT`, PL011 console, gzip initrd, SP804
- `STACKPROTECTOR=n`, `RANDOMIZE_BASE=n`, `WERROR=n`

For the first boot these newer defaults are disabled:

- `ARM_PAN` (which forces `CPU_SW_DOMAIN_PAN`, domain-based uaccess)
- `HARDEN_BRANCH_PREDICTOR` / `HARDEN_BRANCH_HISTORY` (Cortex-A9 `BPIALL`)
- `STRICT_KERNEL_RWX` / `STRICT_MODULE_RWX`
- `ARM_PSCI`, `MCPM`, `ARCH_VEXPRESS_TC2_PM`, `ARCH_VEXPRESS_DCSCB`,
  `ARCH_VEXPRESS_SPC`
- `VMAP_STACK`, `RANDOMIZE_KSTACK_OFFSET`, `KSTACK_ERASE`
- `INIT_ON_ALLOC_DEFAULT_ON` / `INIT_ON_FREE_DEFAULT_ON`, init-stack modes
- `DEBUG_INFO_BTF` (avoids `pahole`), `KASAN` / `KCSAN`, `FORTIFY_SOURCE`
- `RANDOM_KMALLOC_CACHES`

`CONFIG_CPU_MITIGATIONS` is a `def_bool y` for ARM in 6.19 (it is not
user-selectable), so it stays enabled; it is inert here because the branch
hardening and PSCI/erratum paths it gates are disabled. `CONFIG_ARM_PAN` is
the symbol to turn off: disabling it also turns off `CPU_SW_DOMAIN_PAN`.

`CONFIG_EXPERT=y` is set only so the branch-predictor and memory-protection
prompts exist and can actually be disabled. `CONFIG_WERROR` is disabled
because the kernel would otherwise turn warnings into build failures.
32-bit ARM has no `CONFIG_RANDOMIZE_BASE` in 6.19, so `nokaslr` is simply an
unknown (ignored) command-line word; it is kept for parity with 5.15.

## Device tree

`vexpress-brix-6.19.dts.in` is deliberately minimal: CPU, GIC, 128 MiB default
RAM (`memory@0` has a second bank for up to 512 MiB), PL011, SP804 and
virtio-9p. The UART and timer use fixed clocks (24 MHz and
1 MHz), so the console and clocksource do not depend on the SP810/VExpress
config-bridge. There is no `arm,vexpress,config-bus`, `sysreg`, `dcc` or
poweroff node; the kernel boots without them. `bootargs` includes `nokaslr`.

As on 4.19/5.15, the kernel may print a harmless
`OF: amba_device_add() failed (-19) for .../timer@11000`; the `arm,sp804`
clocksource still registers and timer IRQs work.

## Core workarounds

6.19 still calls `v7_invalidate_l1()` unconditionally from `__v7_setup`. It
uses the set/way cache maintenance form `DCISW` (`MCR p15,0,Rt,c7,c6,2`),
which `ldlt-arm-core` 0.1.3 does not decode. There is no cache to invalidate
in the emulator, so `build-in-container.sh` patches the extracted kernel
source (conditionally, only if the symbol exists) to make that function an
immediate `ret lr`.

6.19's `cpuid_init_hwcaps()` also reads two CP15 ID registers that the core
treats as undefined instructions:

```text
ISAR6  mrc p15, 0, r3, c0, c2, 7   first fault at PC 0xc0a5749c
PFR2   mrc p15, 0, r3, c0, c3, 4   next read, same problem
```

A real Cortex-A9 RAZs these (or Linux would not boot on it), so the build
patches `arch/arm/kernel/setup.c` to report both as zero. Both patches are
build-time workarounds applied to the extracted kernel source, not changes to
the committed tarball or to the published CPU core. Once the core implements
these CP15 ID registers (or RAZs unknown ones), the patches can be dropped
(KI-14 covers the cache form; the ID-register gap is new to 6.19).

## Boot result

```text
~ # busybox 2>&1 | head -n 1
BusyBox v1.38.0 (2026-12-12 09:41:26 UTC) multi-call binary.
~ # echo $((6*7))
42
~ # mount | grep /mnt/share
share on /mnt/share type 9p (rw,relatime,access=user,msize=65536,trans=virtio,version=9p2000.u)
```

Native `--stop-at-shell` with `--max-steps 2000000000`:

```text
steps: 766943919
pc:    0xc049c2f8
cpsr:  0x40000093 (mode 0x13)
traps: svc=147 irq=74842 undefined=0 data_abort=44 prefetch_abort=40
uart:  ~ #
rbrix: guest shell reached
```

The boot needs ~767M steps, above `rbrix`'s 500M default boot cap. Pass
`--max-steps 0` (unlimited, as `make linux-6.19-boot` does) or at least
`--max-steps 800000000`. `scripts/rust_boot_check.py` does not expose
`--max-steps` and therefore hits the 500M default: `make linux-6.19-check`
needs a higher cap before it can be used as the 6.19 gate.

The kernel prints (as 5.15 does) an `INFO: task ... blocked for more than
125 seconds` trace-eval workqueue report during boot and a harmless
`OF: amba_device_add() failed (-19) for .../timer@11000`; neither prevents the
shell.

See the PM-owned `docs/results/` entry for the dated snapshot.

