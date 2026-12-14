# Changelog

## 0.1.1 — 2026-12-14

- Moved into the `ldlt-arm` workspace from `arm-rs-livive-net` commit `727229c`
  and relicensed by the author into `ldlt-arm`.
- Replaced the local Linux boot/run implementation with calls into
  `ldlt-arm-linux` while keeping `BootOptions`, CLI parsing, file loading,
  marker/stop reporting, the host 9P share, the bare-metal ELF runner, and the
  GPU self-test.
- Refreshed the boot documentation: CP15/MMU is implemented in the 0.1.x core,
  so the boot path no longer stops at the first CP15 access.
- `--root` now resolves the profile's conventional blob names when an explicit
  `--image`/`--dtb`/`--initramfs` is not supplied.
