# Linux 2.6.39.4 for Brix on Linux (Lodolite ARM)

> Part of the **Brix on Linux** experiment — a subset/build of
> [Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
> full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
> lives at <https://brix.lodolite.studio/>. The stock initramfs produced by this
> build is the **generic** BusyBox variant; `scripts/pack-brix-initramfs.sh`
> derives the Brix-on-Linux variant stored in `web/linux/initramfs-*.cpio.gz`.

2.6.39.4 is the last 2.6 kernel. It predates device tree and VExpress's
`ARCH_VEXPRESS` DT support: the board is `arch/arm/mach-vexpress/v2m.c`
plus **ATAGS**. This tree boots natively on `ldlt-arm-core` +
`ldlt-arm-devs` to the same BusyBox 1.38.0 (musl-static EABI) `~ #` prompt
used by the newer kernels, and mounts the host share at `/mnt/share` through a
backported virtio-mmio 9P transport.

```text
Linux version 2.6.39.4 (gcc 6.3.0) #1
Machine: ARM-Versatile Express
Memory: 128MB = 128MB total
Switching to clocksource timer3
Unpacking initramfs...
NetWinder Floating Point Emulator V0.97 (extended precision)
Mounting procfs
Mounting share at /mnt/share
~ #
```

2.6 carries the 9P client and the virtio 9P transport, but not the
virtio-mmio transport (added upstream in 3.2). The build backports that
driver and registers the host device at `0x10015000` (IRQ 47), so the share
is reachable.

## Build

```sh
make linux-3.19-build        # once: builds the pinned stretch/GCC 6.3 image
./misc/linux-2.6.39/build.sh # download/verify/build/repack
./misc/linux-2.6.39/check.sh # native acceptance
```

`build.sh` reuses the `brix-linux-3.19` toolchain image (Debian stretch,
GCC 6.3.0, binutils 2.28). It verifies

```text
63c89dd833a67d21f4a0002b92826e3a5380153097d9ec29d62a884ca5310105  linux-2.6.39.4.tar.xz
```

and writes:

```text
build/linux-2.6.39/Image-2.6.39.4                3,041,956 bytes
build/linux-2.6.39/initramfs-2.6.39.4.cpio.gz     359,258 bytes
build/linux-2.6.39/config-2.6.39.4
build/linux-2.6.39/build-info.txt
```

The build also copies `virtio_mmio.c`, `virtio_mmio.h`, and applies
`virtio-mmio-board.patch` into the kernel tree.

The initramfs starts from the shared 3.19 BusyBox 1.38.0 (musl EABI) rootfs
and is repacked as gzip because 2.6 has no LZO initrd. The 3.19 rootfs relies
on devtmpfs; 2.6 has `DEVTMPFS=n`, so the static `/dev` nodes are copied from
the neutral prebuilt base rootfs. A 2.6-specific `init` mounts proc, mounts `/mnt/share` with `version=9p2000.u`,
sets `PS1` and execs the shell. The
EABI BusyBox works on the 2.6 kernel (`AEABI=y`); the old 1.20.2 rootfs was
only a bring-up shortcut.

### Toolchain

GCC 6.3 builds 2.6.39.4 with:

- `include/linux/compiler-gcc6.h` -> `compiler-gcc4.h`;
- `-fno-PIE` for kernel objects, `-fno-PIE -no-pie` for host tools;
- `-fgnu89-inline`;
- one Perl 5.24 fix: `kernel/timeconst.pl` used `defined(@array)`,
  removed in Perl 5.22.

No jessie/GCC 4.9 fallback was needed.

## Board adaptation

`misc/linux-2.6.39/board-brix.patch` is the complete board diff:

| File | Change | Why |
|------|--------|-----|
| `mach-vexpress/include/mach/memory.h` | `PLAT_PHYS_OFFSET` `0x60000000` -> `0` | emulator RAM is at physical 0 |
| `mach-vexpress/Makefile.boot` | zreladdr/params/initrd follow the new base | zImage-only, kept consistent |
| `mach-vexpress/v2m.c` | register only `uart0_device` | `amba_device_register()` reads each peripheral-ID window; AACI/MMCI/KMI/UART1-3/WDT/RTC are not modelled |
| `mach-vexpress/ct-ca9x4.c` | skip the CT-CA9X4 AMBA registrations | CLCD/DMC/SMC/GPIO at `0x1002_0000`/`0x100e_*` are not modelled |

### Timers: no board work needed

2.6's `V2M_TIMER0` and `V2M_TIMER1` are **not two SP804 blocks**: they are
`V2M_TIMER01 + 0x00` and `+0x20`, the two channels of the single block at
`0x10011000`. The emulator already models exactly that dual timer, and both
aliases use IRQ 34 (`IRQ_V2M_TIMER0 = IRQ_V2M_TIMER1 = 32 + 2`). So
`sp804_clocksource_init(V2M_TIMER1)` uses channel 2 (`+0x20`) and
`sp804_clockevents_init(V2M_TIMER0, 34)` uses channel 1 (`+0x00`) of the
same modelled block. No second timer block and no device-model rewrite was
required.

The 24 MHz system clock (`V2M_SYS_24MHZ` at `0x1000005c`) is already
provided by `SysRegs::clock_24mhz()`; `v2m_timer_init`'s SP810 writes at
`0x10001000` land on the modelled `SysCtrl` and are harmless. The GIC at
`0x1e000000`, PL011 at `0x10009000`, and sysctl are all in the existing
machine map.

## Kernel config

`vexpress_defconfig` plus overrides. The non-obvious choices:

- `SMP=n`, `NR_CPUS=1`, `VMSPLIT_3G`, `AEABI=y`, `OABI_COMPAT=y`,
  `FPE_NWFPE=y` (2.6-era compatibility; the rootfs is EABI), `VFP=n`,
  `NEON=n`.
- **`SLAB=y` instead of `SLUB`.** With SLUB the `kmalloc-256` freelist
  head came back as stale ASCII (`dev`, then `tty6`) during `vty_init`, and
  `kmem_cache_alloc` oopsed. SLAB avoids 2.6.39's per-CPU double-cmpxchg
  freelist path and boots cleanly. This is a config workaround, not an
  allocator rewrite; it can be revisited once the core is checked against
  SLUB's exact instruction sequence.
- `DEVTMPFS=n`: the rootfs has static `/dev` nodes and the shell does not
  need it.
- Drivers for unmodelled windows are disabled (MTD, ATA, NETDEVICES, USB,
  MMC, FB/CLCD, sound, RTC, KMI/AMBAKMI). The board still registers the
  remaining platform devices; no driver means no probe.
- `NET=y`, `INET=y`, `NET_9P=y`, `NET_9P_VIRTIO=y`, `9P_FS=y`,
  `VIRTIO=y`, `VIRTIO_MMIO=y` for the host share. `NETDEVICES` stays off;
  9P needs only `NET`/`INET`, not a network card.
- `DEBUG_LL=y`, `EARLY_PRINTK=y` (boot with `earlyprintk`) for
  bring-up; harmless without it.
- `DEBUG_INFO=n`, `MODULES=n`, `WERROR` does not exist in 2.6.

## Boot

`rbrix` has a new `--atags` mode (`--cmdline` optional):

```sh
./target/release/rbrix --boot --atags \
    --root build/linux-2.6.39 \
    --image build/linux-2.6.39/Image-2.6.39.4 \
    --initramfs build/linux-2.6.39/initramfs-2.6.39.4.cpio.gz \
    --initramfs-base 0x01000000 \
    --stop-at-shell \
    --cmdline "console=ttyAMA0 mem=128M rdinit=/init"
```

`--atags` skips the DTB blob and magic check, synthesizes
`ATAG_CORE`, `ATAG_MEM` (start 0, 128 MiB by default; tiers above 256 MiB add
a second `ATAG_MEM` at `0x20000000` and use `vmalloc=128M` instead of `mem=`),
`ATAG_CMDLINE`,
`ATAG_INITRD2`, `ATAG_NONE` at `0x100`, and sets `r2 = 0x100`.

Two 2.6-specific ATAG details caused most of the bring-up time and are
worth preserving:

1. An ATAG header is **`size` then `tag`** (`struct tag_header`), not tag
   then size. Reversed headers make `__vet_atags` reject the list; the
   kernel then falls back to `CONFIG_CMDLINE` and jumps to
   `calibrate_delay` with no console.
2. 2.6 numbers the tags differently: `ATAG_INITRD = 0x54410005` is the
   deprecated tag whose handler applies `__virt_to_phys` again, while
   `ATAG_INITRD2 = 0x54420005`. Using `0x54410005` places the initrd at
   `0x01000000` instead of `0xC1000000` and oopses in
   `unpack_to_rootfs`.

### Result

`--stop-at-shell`: **38,037,591 steps**, `undefined=0` at exit:

```text
steps: 38037591
pc:    0xc0182ed8
cpsr:  0x20000093 (mode 0x13)
traps: svc=132 irq=3221 undefined=0 data_abort=92 prefetch_abort=147
uart (last line): "~ #"
```

`check.sh` additionally pipes `busybox`, `uname -a`, `echo 2.6-shell-ok`
and `cat /proc/version` and asserts:

```text
BusyBox v1.38.0 (2026-12-12 09:41:26 UTC) multi-call binary.
Linux (none) 2.6.39.4 ... armv7l GNU/Linux
2.6-shell-ok
Linux version 2.6.39.4 (gcc version 6.3.0 ...)
```

## wasm ABI

`crates/ldlt-arm-linux-wasm` gained the minimal pre-DT path (no web changes):

```text
linux_load_atags(kind, len)   kind 1=image 2=initramfs; kind 0 rejected
linux_boot_atags()            build ATAGS in guest RAM, r2=0x100, no DTB
```

`linux_load_atags` records the initramfs length for `ATAG_INITRD2`, and the
existing `linux_set_initramfs_base(0x01000000)` selects the 16 MiB
placement. `linux_run`, the terminal, and the fault handling are unchanged.

A self-contained Node check instantiates the wasm (it has no imports) and
boots the same blobs:

```sh
node misc/linux-2.6.39/wasm-check.mjs
# PASS: wasm ATAGS boot, steps=35000000
```

The browser selector is intentionally not wired here; the PM can call the
two exports above alongside the existing 3.19/4.19/5.15 assets.

## Blockers

None for the board model. The VExpress 2.6 timer layout already matched
the emulator, so no second SP804 and no device-model rewrite were needed.
The only non-board workaround left is SLAB-instead-of-SLUB, documented
above; the rest is config and ATAGS plumbing.
