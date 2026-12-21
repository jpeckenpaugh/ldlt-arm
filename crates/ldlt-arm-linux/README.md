# ldlt-arm-linux

A reusable, deterministic **`no_std` Linux boot layer** for the
[`ldlt-arm`](https://github.com/jpeckenpaugh/ldlt-arm) A32 stack.

It is used by the **Brix on Linux** experiment (a subset/build of
[Lodolite Brix](https://brix.lodolite.studio/), not a replacement) and its
generic BusyBox-only builds. The crate packages the Linux-specific glue shared
by the native `rbrix` runner and the wasm32 browser machine:

- kernel boot profiles for Linux 2.6.39.4, 3.19.8, 4.19.325, 5.15.227, and
  6.19.14;
- the pre-device-tree ATAGS builder, including split memory banks for tiers
  above 256 MiB;
- device-tree magic validation plus `/memory` bank and `/chosen` initrd
  patchers;
- a deterministic [`Runner`] that owns an A32 CPU and a Versatile Express
  machine and implements the Linux trap policy.

Kernel Images, initramfs archives, BusyBox, DTBs, and `share.bin` are demo
assets and are **not** part of this crate.

## Install

```toml
[dependencies]
ldlt-arm-linux = "0.1"
```

The library name is `ldlt_arm_linux`.

## Usage

```rust
use ldlt_arm_linux::{BlobKind, BootProfile, Runner, PROFILES};

let mut runner = Runner::new(PROFILES[1], 128 * 1024 * 1024);
runner.load(BlobKind::Image, &image)?;
runner.load(BlobKind::Initramfs, &initramfs)?;
runner.load(BlobKind::Dtb, &dtb)?;
runner.boot()?;
runner.run(1_000_000);
```

`Runner` exposes `pc`, `steps`, `fault`, trap counts, UART input/output, and the
validated `set_ram_mb` (32–512 MiB, with the high bank above the device window),
`set_initramfs_base`, and `set_time_scale` knobs. It also
owns the `ldlt-arm-devs` Brix-on-Linux virtual GPU display/input window and
exposes reset/borrow accessors for the wasm host ABI. It does not define a panic
handler or a global allocator; hosts provide those.

## Provenance

Extracted from `arm-rs-livive-net` at commit `727229c` (`rust/rbrix` and
`rust/arm-linux-wasm`) and relicensed by the author into `ldlt-arm`.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
