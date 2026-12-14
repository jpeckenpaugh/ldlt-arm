# Third-party assets

`web/linux/` ships prebuilt guest assets that are **not** part of the
`ldlt-arm` MIT/GPL-2.0-only licensed source. They remain under their upstream
licenses.

| Asset | Upstream | License |
| --- | --- | --- |
| `Image-2.6.39.4.gz` | Linux 2.6.39.4 (ARM vexpress) | GPL-2.0-only |
| `Image-3.19.8.gz` | Linux 3.19.8 (ARM vexpress) | GPL-2.0-only |
| `Image-4.19.325.gz` | Linux 4.19.325 (ARM vexpress) | GPL-2.0-only |
| `Image-5.15.227.gz` | Linux 5.15.227 (ARM vexpress) | GPL-2.0-only |
| `Image-6.19.14.gz` | Linux 6.19.14 (ARM vexpress) | GPL-2.0-only |
| `initramfs-*.cpio.gz` | BusyBox 1.38.0 + stock vexpress rootfs | GPL-2.0-only (BusyBox; other rootfs files retain their own licenses) |
| `vexpress-brix-*.dtb` | Generated from `misc/linux-*/*.dts.in` | GPL-2.0-only (kernel-derived) |
| `share.bin` (optional, not committed) | Locally packed guest `/mnt/share` (may include Midnight Commander binaries) | Mixed; GPL-2.0-only for the GPL components |

`share.bin` is **not distributed with this repository**: it is optional, ignored
by git, and generated locally when a guest share is wanted. It is listed here
only to record the provenance of that local archive.

## Provenance

The kernel `Image` files, initramfs archives, and DTBs were built for the
Lodolite Brix / Rust Brix Versatile Express model. The reproducible build
scripts, pinned container recipes, kernel patches, BusyBox config, and DT
sources (`.dts.in`) are kept under:

- `misc/linux-2.6.39/`
- `misc/linux-3.19/`
- `misc/linux-4.19/`
- `misc/linux-5.15/`
- `misc/linux-6.19/`

Rebuild with each directory's `build.sh` (Docker, pinned Debian toolchain),
then copy the outputs into `web/linux/` under the exact filenames `linux.js`
expects. Kernel source trees and object/build output are not committed.

### Source

The corresponding upstream source is available from:

- Linux kernels: <https://cdn.kernel.org/pub/linux/kernel/> (2.6.39.4, 3.19.8,
  4.19.325, 5.15.227, 6.19.14)
- BusyBox 1.38.0: <https://busybox.net/downloads/busybox-1.38.0.tar.bz2>
- Board DT sources and kernel patches: `misc/linux-*/*.dts.in` and
  `misc/linux-*/*.patch`

The binaries here are build outputs of those sources using the recipes in this
repository. If you redistribute them, keep this notice and the corresponding
source/build recipe available.

## Not MIT

The repository root `LICENSE` / crates' `MIT OR GPL-2.0-only` terms cover the
`ldlt-arm` Rust code and the demo HTML/JS. They do **not** relicense the
kernel, BusyBox, DTB, or `share.bin` contents: those are third-party
GPL-2.0-only (or mixed, for the packed share) assets distributed here as
convenience build outputs. Full GPL-2.0 text:
`crates/ldlt-arm-core/LICENSE-GPL-2.0`.
