# Linux 3.19.8 for Brix on Linux (Lodolite ARM)

> Part of the **Brix on Linux** experiment — a subset/build of
> [Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
> full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
> lives at <https://brix.lodolite.studio/>. The stock initramfs produced by this
> build is the **generic** BusyBox variant; `scripts/pack-brix-initramfs.sh`
> derives the Brix-on-Linux variant stored in `web/linux/initramfs-*.cpio.gz`.

3.19.8 is the last 3.x kernel. It is a low-risk step between the stock Linux
image and a 4.x kernel:

- it still has `OABI_COMPAT` + `FPE_NWFPE` for the existing FPA initramfs,
- `ARCH_VEXPRESS` selects `ARM_TIMER_SP804` (no arch-timer model needed),
- the generic ARMv7 processor entry matches the synthetic `MIDR`,
- the 3.19 VExpress DT uses a minimal fixed-clock shape.

4.19.325 is built by [`misc/linux-4.19/`](../linux-4.19/README.md) and reuses
this BusyBox/9P rootfs. The browser console exposes 2.6, 3.19, 4.19, 5.15, and 6.19.

The terminal result on the Rust CPU is:

```text
Unpacking initramfs...
...
Freeing unused kernel memory: 188K (c05b9000 - c05e8000)
Mounting procfs
Mounting share at /mnt/share
~ #
```

## Build

```sh
make linux-3.19-build
```

This runs `misc/linux-3.19/build.sh`, which builds and runs a pinned
Debian stretch (GCC 6.3, amd64 host) container. Outputs:

```text
build/linux-3.19/Image-3.19.8
build/linux-3.19/busybox-1.38.0
build/linux-3.19/vexpress-brix-3.19.dtb
build/linux-3.19/vexpress-brix-3.19.dts   (generated from the .dts.in)
build/linux-3.19/initramfs-3.19.8.cpio.gz
build/linux-3.19/config-3.19.8
build/linux-3.19/build-info.txt
```

## Browser demo (wasm32)

The same kernel boots in the browser through `ldlt-arm`'s wasm32 machine:
`crates/ldlt-arm-linux-wasm` compiles the `ldlt-arm-core` CPU, the
`ldlt-arm-devs` VExpress machine, and `lterm` (the Lodolite terminal) into one
wasm32 module. The guest's PL011 is wired straight into the terminal parser,
and the committed `web/linux/share.bin` archive backs `/mnt/share`.

The console exposes three build variants:

- `?variant=brix` (default): Brix on Linux, with the subset Brix Desktop on the
  virtual GPU and the Lodolite System Manager on `ttyAMA0`;
- `?variant=generic`: the original BusyBox-only initramfs, with no Brix Desktop
  or System Manager auto-starting;
- `?variant=alpine` (3.19 only): Alpine Linux 3.19.9 `armhf` minirootfs with
  `apk`, built by `misc/alpine-3.19/build-initramfs.sh`. Guest package
  downloads use the host relay's `/alpine/*` proxy (`http://10.0.2.2:8765/alpine`).

```sh
sh web/linux/build.sh
node scripts/linux-wasm-check.mjs --dir web/linux --variant brix --kernel 3.19
node scripts/linux-wasm-check.mjs --dir web/linux --variant generic --kernel 3.19
node scripts/linux-wasm-check.mjs --dir web/linux --variant alpine --kernel 3.19
sh web/linux/serve.sh
```

The deployable assets live in `web/linux/` (the kernel is shipped as
`Image-3.19.8.gz` and unpacked in the browser). `scripts/pack-brix-initramfs.sh`
packs the Brix-on-Linux initramfs; `misc/lodolite-loader/update-share.py`
replaces the System Manager binary inside `share.bin`. See
[`web/linux/README.md`](../../web/linux/README.md) for the full asset/device
documentation and deployment gates.

The wasm build uses the published `ldlt-arm-core` 0.1.3, which includes the
ARMv7 ID-register and barrier fixes 3.19 needs.

## BusyBox 1.38.0

The initramfs carries a fresh BusyBox 1.38.0 (the current upstream stable
release), replacing the stock 1.20.2 binary from 2012. It is:

- built with the musl `arm-linux-musleabi` cross toolchain (GCC 11.2.1),
- static, EABI soft-float, large-file support, non-PIE,
- compiled with BusyBox's size-optimized `-Oz` path and stripped,
- built with the console/network toolbox (179 applets, including `vi`,
  `less`, `clear`, `top`, `sed`, `awk`, `find`, `tar`, `wget`, `nc`, `dd`,
  `split`, `flock`, `bc`, `dc`, `ar`, compression helpers, and additional
  checksum/text tools), with a usable ash: job control, aliases, tab
  completion, history, and POSIX `$((...))` math.
- configured with richer applet features: full `ls` sorting/color/timestamps,
  `grep -E/-F/-C`, `xargs -0/-I/-P`, `tail -f`/`head -c`/suffix `sleep`,
  `tr` classes, decompression aliases, and `bash` as an ash compatibility
  symlink.

The resulting binary is **714,088 bytes (~697 KiB)**; the generic gzip
initramfs is **403,105 bytes**. The stock `/init` and directory layout are
preserved; `/dev/zero`, `/dev/random`, `/dev/urandom`, and `/etc/group` are
added for common tools. `make install` recreates the applet links, and
`/bin/setsid` is added because the stock `/init` calls it by that path.

Pinned sources:

```text
busybox-1.38.0.tar.bz2
  sha256 34f9ea6ff8636f2c9241153b9114eefa9e65674a45318ae1ef95bb5f31c53bb2

arm-linux-musleabi-cross.tgz
  sha256 d70c607101fee5330083463feacf5992892a85b826d1626094500e0c37ec7d25
```

The applet/feature set lives in
`misc/linux-3.19/busybox-1.38.0.config`. Add applets there and rebuild.

## Boot

```sh
make linux-3.19-boot
make linux-3.19-check
```

The 3.19 init turns off the guest TTY echo. The host terminal keeps its
local echo, so you see what you type (including backspace), and the guest does
not echo the line a second time.
The boot reuses the stock initramfs, repacked as gzip. 3.19's LZO initrd path
rejects the stock lzop file (`Initramfs unpacking failed: file corrupted`);
the same cpio stream as gzip unpacks cleanly.

The initramfs also mounts the virtio-9P share at **`/mnt/share`**. The make target
creates and chmods `./share` automatically and exports it:

```sh
make linux-3.19-boot
# guest:
ls /mnt/share
```

Put files in `./share` to see them in the guest. Override the host directory
with `LINUX_319_SHARE=/path` or pass an explicit `--9p` in
`RUST_BOOT_ARGS`.

Interactive boots are unlimited by default (`--max-steps 0`). The Linux idle
loop keeps retiring instructions while the shell sits still, so a fixed
instruction cap would eventually stop an otherwise healthy session. Pass
`RUST_BOOT_ARGS="--max-steps N"` or set `LINUX_319_MAX_STEPS=N` to impose one.

3.19's 9P client defaults to 9P2000.L. The emulated `ldlt-arm9p` server speaks
9P2000.u, so the build patches the initramfs mount line to
`trans=virtio,version=9p2000.u`. Without a share the DTB node still exists but
the machine provides a silent stub, which is why a shareless boot reports
`Wrong magic value 0x00000000` and `9pnet_virtio: no channels available`.

The DTB hands the initramfs over with `/chosen/linux,initrd-start` and
`linux,initrd-end`. The end address is generated from the actual gzip size by
the build script; do not hand-edit it.

## Config choices

Starting from `vexpress_defconfig`, the builder changes:

| Setting | Value | Why |
|---|---|---|
| `SMP`, `NR_CPUS` | off, 1 | single core; no SCU/TWD/PSCI |
| `VMSPLIT_2G` → `VMSPLIT_3G` | 3G | `arm-core` implements `TTBCR.N=0` only |
| `VFP`, `NEON` | on | VFPv3/vfp state in `ldlt-arm-core`; enables Alpine `armhf` hard-float userspace (NEON not advertised yet) |
| `OABI_COMPAT`, `FPE_NWFPE` | on | existing FPA/OABI userspace |
| `KUSER_HELPERS` | on | old userspace expects the vector page |
| `CPU_IDLE` | off | `WFI`/`WFE` are not decoded |
| `ARM_ARCH_TIMER` | built, no DT node | custom DTB uses SP804; the driver does not probe |
| `THUMB2_KERNEL`, `ARM_LPAE` | off | ARM state, short descriptors |
| `CC_STACKPROTECTOR` | off | deterministic boot |

## Required CPU-core fixes

These are in `ldlt-arm-core` (the published 0.1.3 plus VFPv3 work in this
workspace):

1. **VFPv3/NEON state.** The 3.19 kernel now boots with `CONFIG_VFP=y` and
   `CONFIG_NEON=y`; `ldlt-arm-core` implements VFPv3 data processing,
   load/store, conversions, CP10/CP11, CPACR/FPEXC gating and lazy-enable
   traps so Alpine `armhf` binaries run. NEON instructions still trap
   undefined and HWCAP_NEON is not advertised.

2. **CP15 identification registers.** 3.19 reads `ID_ISAR3` (and can read the
   rest of `ID_PFR1`, `ID_DFR0`, `ID_AFR0`, `ID_MMFR2/3`, `ID_ISAR1–5`).
   The core previously trapped them as undefined instructions.
3. **DSB/DMB/ISB option nibble.** 3.19 uses `dsb ishst` (`0xf57ff04a`), not
   only the option-`0xf` encoding the decoder accepted.
4. **CP14 debug probe.** `get_debug_arch()` reads the debug coprocessor.
   `rbrix` now treats CP14 as a zero-valued, write-ignoring debug unit
   instead of vectoring it as an undefined instruction.

## Loader additions

`rbrix --boot` accepts explicit boot blobs:

```text
--image FILE
--dtb FILE
--initramfs FILE
--initramfs-base ADDR
```

All boot blobs are explicit under `--root` or `--image/--dtb/--initramfs`.

## Console toolbox and RAM

The initramfs BusyBox is built with a console/editing toolbox (`vi`, `less`,
`clear`, `reset`, `top`, `sed`, `awk`, `find`, `tar`, …) plus the network
client utilities (`wget`, `nc`, `ping`, `telnet`, `ip`, `ifconfig`, …), even
though the machine has no NIC yet. The applet set lives in
`busybox-1.38.0.config`; edit it and rerun `make linux-3.19-build`.

Guest RAM defaults to **64 MiB** in the DTB's `memory@0` node, but the browser
wasm host (and `linux_set_ram_mb`) patches that node to 64, 128, 256, or 512
MiB. The `/memory` node has room for two banks: up to 256 MiB at physical zero
and any remainder at `0x20000000`, leaving the VExpress MMIO/GIC window free.
The DTB bootargs reserve `vmalloc=224M` so the 3.19 3G/1G kernel direct-maps
the full high bank. The native `rbrix` machine still backs a fixed 128 MiB.

## Notes

- The raw `Image` is 6.37 MB, loaded at `0x8000`. It ends below the initramfs
  at `0x0080_0000`.
- The DTB is compiled with the container's `dtc`, not `make dtbs`, so it can
  stay outside the kernel tree.
- The container is `linux/amd64` because Debian's armel cross packages are
  amd64-host packages.
