# Changelog

## Unreleased

- `Runner` now owns the `ldlt-arm-devs` Brix virtual GPU display window and
  exposes reset/borrow accessors for the wasm host ABI.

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
