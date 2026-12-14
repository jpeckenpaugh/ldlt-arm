# Linux 3.19.8 for Lodolite Brix (Rust Brix)

3.19.8 is the last 3.x kernel. It is a low-risk step between the stock
Brix Linux image and a 4.x kernel:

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

The same image boots in the browser: `crates/ldlt-arm-linux-wasm` compiles the
`ldlt-arm-core` CPU, the `ldlt-arm-devs` VExpress machine, and `lterm` (the
Lodolite terminal) into one wasm32 module. The guest's PL011 is wired straight
into the terminal parser, and a 9P share backs `/mnt/share`.

`make linux-wasm` packs the host `./share` directory into
`web/linux/share.bin`; `linux.js` copies it into the module's mutable `MemFs`
before boot. The bundle is committed for the Pages deploy, so the browser sees
the same files as the native boot. Without a bundle (or when
`LINUX_WASM_SHARE=/nonexistent` skips it), the page falls back to the built-in
demo files (`README`, `hello.txt`). Use `LINUX_WASM_SHARE=DIR` to pack a
different directory.

The browser page can also add files at runtime: **📁 Upload** or drag-and-drop
onto the terminal writes to `/mnt/share/bin/<name>` (mode 0755) through the
`share_add_file` wasm ABI. The guest sees the new files over the existing
virtio-9P device without a reboot; if its attribute cache still shows the old
directory, remount the share (`umount /mnt/share && mount -t 9p -o
trans=virtio,version=9p2000.u share /mnt/share`) or drop caches. Uploaded ARM
static binaries are immediately runnable.

```sh
make linux-wasm          # build the module + refresh web/linux/ artifacts + share.bin
make linux-wasm-check    # headless Node gate (loads share.bin when present)
make linux-upload-check  # headless upload/binary gate on Linux 6.19
make linux-wasm-serve    # http://localhost:8080/linux/ (LINUX_WASM_PORT overrides)
```

The deployable artifacts live in `web/linux/` (the kernel is shipped as
`Image-3.19.8.gz` and unpacked in the browser). The game appliance links to the
console from its app bar.

The wasm build uses the published `ldlt-arm-core` 0.1.3, which includes the
ARMv7 ID-register and barrier fixes 3.19 needs.

## BusyBox 1.38.0

The initramfs carries a fresh BusyBox 1.38.0 (the current upstream stable
release), replacing the stock 1.20.2 binary from 2012. It is:

- built with the musl `arm-linux-musleabi` cross toolchain (GCC 11.2.1),
- static, EABI soft-float, large-file support, non-PIE,
- compiled with BusyBox's size-optimized `-Oz` path and stripped,
- built with the console/network toolbox (133 applets: `vi`, `less`, `clear`,
  `top`, `sed`, `awk`, `find`, `tar`, `wget`, `nc`, …), with a usable ash:
  job control, aliases, tab completion, history, and POSIX `$((...))` math.

The resulting binary is **636,264 bytes (~621 KiB)**; the gzip initramfs is
**359,282 bytes**. The stock `/init`, device nodes, and
directory layout are preserved. `make install` recreates the applet links, and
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
| `VFP`, `NEON` | off | no VFP/NEON hardware |
| `OABI_COMPAT`, `FPE_NWFPE` | on | existing FPA/OABI userspace |
| `KUSER_HELPERS` | on | old userspace expects the vector page |
| `CPU_IDLE` | off | `WFI`/`WFE` are not decoded |
| `ARM_ARCH_TIMER` | built, no DT node | custom DTB uses SP804; the driver does not probe |
| `THUMB2_KERNEL`, `ARM_LPAE` | off | ARM state, short descriptors |
| `CC_STACKPROTECTOR` | off | deterministic boot |

## Required CPU-core fixes

These are in the published `ldlt-arm-core` 0.1.3 (and in the sibling
checkout used for development):

1. **CP15 identification registers.** 3.19 reads `ID_ISAR3` (and can read the
   rest of `ID_PFR1`, `ID_DFR0`, `ID_AFR0`, `ID_MMFR2/3`, `ID_ISAR1–5`).
   The core previously trapped them as undefined instructions.
2. **DSB/DMB/ISB option nibble.** 3.19 uses `dsb ishst` (`0xf57ff04a`), not
   only the option-`0xf` encoding the decoder accepted.
3. **CP14 debug probe.** `get_debug_arch()` reads the debug coprocessor.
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

Guest RAM is **64 MiB**: `memory@0` in the DTB, `RAM_SIZE` in
`crates/rbrix/src/boot.rs`, and `RAM_SIZE`/`ARENA_SIZE` in
`crates/ldlt-arm-linux-wasm/src/lib.rs` must agree.

## Notes

- The raw `Image` is 6.34 MB, loaded at `0x8000`. It ends below the initramfs
  at `0x0080_0000`.
- The DTB is compiled with the container's `dtc`, not `make dtbs`, so it can
  stay outside the kernel tree.
- The container is `linux/amd64` because Debian's armel cross packages are
  amd64-host packages.
