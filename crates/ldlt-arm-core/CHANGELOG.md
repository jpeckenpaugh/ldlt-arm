# Changelog

## Unreleased

- Added VFPv3 hard-float support: D0-D31/S0-S31 state, FPSCR/FPEXC,
  CP10/CP11 and CPACR/FPEXC gating with lazy-enable traps, VFP load/store,
  moves, arithmetic, compare, conversions (including fixed-point/half), and
  system-register access. NEON remains unimplemented and traps undefined;
  HWCAP_NEON is not advertised.
- Added the ARMv6 signed most-significant-word multiply family
  (`SMMUL`/`SMMULR`, `SMMLA`/`SMMLAR`, `SMMLS`/`SMMLSR`). Rust's ARMv6 float
  formatting emits `smmul` for constant division, which previously trapped as
  undefined in the Linux guest.

## 0.1.3 — 2026-12-14

- Repository moved to https://github.com/jpeckenpaugh/ldlt-arm.
- No API or behavior changes; this release updates crates.io metadata.

## 0.1.2 — 2026-12-12

- Exposed the ARMv7 identification registers Linux 3.19 reads during
  `setup_arch` (`ID_PFR1`, `ID_ISAR1`–`ID_ISAR5`, `ID_MMFR2/3`, `ID_DFR0`,
  `ID_AFR0`) instead of trapping.
- Accepted every DSB/DMB/ISB option nibble, including the `dsb ishst`
  (`0xf57ff04a`) form the 3.19 kernel emits.

## 0.1.1 — 2026-12-12

- Fixed test-only clippy findings under newer toolchains. No library API or
  behavior changes.

## 0.1.0 — 2026-12-12

- Extracted the A32 CPU core from `arm-rs-livive-net` as a standalone `no_std`
  crate.
- Preserved the `Bus`/`Host` seams, CPU decode/execute, exceptions, CP15, MMU,
  and trap model.
- Added the upstream unit and MMU integration suites, packaging, CI, and docs.
