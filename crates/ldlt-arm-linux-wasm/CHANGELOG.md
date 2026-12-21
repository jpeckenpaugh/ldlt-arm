# Changelog

## Unreleased

- Replace the static 192 MiB arena with a coalescing free-list allocator that
  grows wasm linear memory on demand for the selected guest RAM tier.
- Add `linux_set_ram_mb` support for 32–512 MiB; DTB memory banks and ATAGS are
  patched from the wasm boot layer, with the high bank above the device window.
- Use the shared DTB `/memory` and initrd patchers from `ldlt-arm-linux`.

## 0.1.0 — 2026-12-14

- Extracted the wasm32 Linux machine from `arm-rs-livive-net` commit `727229c`
  (`rust/arm-linux-wasm`) and relicensed it into `ldlt-arm`.
- Preserved the `linux_*`, `term_*`, and `scratch_*` C ABI and `ABI_VERSION = 1`.
- Moved the CPU/machine wiring, boot profile handling, ATAGS/DTB validation, and
  the Linux trap loop into `ldlt-arm-linux`; this crate keeps the static arena,
  terminal, framebuffer, 9P shares, and wasm glue.
- `lterm` is now a crates.io dependency (`lterm = "0.1.1"`) rather than a local
  path.
