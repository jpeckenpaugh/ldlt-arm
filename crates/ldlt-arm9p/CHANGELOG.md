# Changelog

## 0.1.0 — 2026-12-12

- Extracted the 9P2000.u engine from `arm-rs-livive-net` as a standalone
  `no_std` + `alloc` crate.
- Preserved the wire codec, fid table, request machine, `HostFs` seam, and
  protocol/fuzz tests.
- Added packaging, CI, and documentation.
