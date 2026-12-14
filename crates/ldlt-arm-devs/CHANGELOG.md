# Changelog

## 0.1.3 — 2026-12-14

- Repository moved to https://github.com/jpeckenpaugh/ldlt-arm.
- No API or behavior changes; this release updates crates.io metadata.

## 0.1.0 — 2026-12-12

- Extracted the Versatile Express machine and device models from
  `arm-rs-livive-net` as a standalone `no_std` + `alloc` crate.
- Preserved RAM, PL011 UART, SP804 timer, GIC-400, sysregs, sysctl, and
  virtio-9p behavior.
- Added the upstream device tests, packaging, CI, and documentation.
