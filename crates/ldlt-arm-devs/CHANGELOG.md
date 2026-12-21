# Changelog

## Unreleased

- Add a guest RAM layout with a high bank at `0x2000_0000` above the fixed
  MMIO/GIC window, exposed through `RAM_LOW_MAX`/`RAM_HIGH_BASE`,
  `Ram::with_guest_layout`, and `Machine::new_guest`/`with_9p_guest`. The
  backing store stays compact (no allocation for the physical hole).
- Add the memory-mapped Brix virtual GPU display window (`0x10020000`): a
  static 800x600 RGBA8888 VRAM surface, guest commit sequence, and bounded
  host-to-guest input ring for the JS hypervisor canvas bridge.

## 0.1.3 — 2026-12-14

- Repository moved to https://github.com/jpeckenpaugh/ldlt-arm.
- No API or behavior changes; this release updates crates.io metadata.

## 0.1.0 — 2026-12-12

- Extracted the Versatile Express machine and device models from
  `arm-rs-livive-net` as a standalone `no_std` + `alloc` crate.
- Preserved RAM, PL011 UART, SP804 timer, GIC-400, sysregs, sysctl, and
  virtio-9p behavior.
- Added the upstream device tests, packaging, CI, and documentation.
