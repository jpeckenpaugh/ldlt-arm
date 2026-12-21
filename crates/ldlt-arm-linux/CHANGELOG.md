# Changelog

## Unreleased

- `Runner` now owns the `ldlt-arm-devs` Brix virtual GPU display window and
  exposes reset/borrow accessors for the wasm host ABI.
- Support 32–512 MiB guest RAM tiers. Tiers above 256 MiB use a second bank at
  `0x20000000` above the fixed MMIO/GIC window, with DTB `/memory` reg and
  ATAG_MEM patching plus `vmalloc` bootargs for the existing 3G/1G kernels.
- Replace the fixed-width DTB `mem=NNNM` patcher with a `/memory` bank patcher
  and share the initrd patcher with the wasm host.

## 0.1.0 — 2026-12-14

- Extracted the reusable Linux boot layer from `arm-rs-livive-net` commit
  `727229c` (`rust/rbrix/src/boot.rs` and `rust/arm-linux-wasm/src/lib.rs`) and
  relicensed it into `ldlt-arm`.
- Added the kernel boot profile table (Linux 2.6.39.4 through 6.19.14),
  including ATAGS/DTB protocol, initramfs bases, RAM tiers, and default RAM.
- Added the ATAGS builder with Linux 2.6 tag numbering and fixed-width
  `mem=NNNM` command lines.
- Added DTB magic validation and the `mem=NNNM` boot-argument patcher.
- Added the shared deterministic `Runner` with the existing trap policy,
  64-instruction poll stride, and host-clock hook.
