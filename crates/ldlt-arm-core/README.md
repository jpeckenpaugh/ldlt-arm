# ldlt-arm-core

A deterministic, `no_std`, dependency-free **A32 CPU core** with explicit bus
and host seams, CP15, and MMU support.

The core does not own memory or devices. Everything it needs from the outside
world crosses one of two traits:

```rust
pub trait Bus {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap>;
    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap>;
    // ... u16/u32 helpers
}

pub trait Host {
    fn now_ns(&self) -> u64;
    fn trace(&mut self, _pc: u32, _op: &Op) {}
}
```

That keeps the CPU reusable with a flat test memory, a full board model, or a
host-driven emulator.

## Install

```toml
[dependencies]
ldlt-arm-core = "0.1"
```

The library name is `ldlt_arm_core`.

## Quick start

```rust
use ldlt_arm_core::{Bus, Cpu, Memory, Trap};

let mut bus = Memory::<4096>::new();
let mut cpu = Cpu::new();

// Load a program into the bus, then execute one instruction.
let _ = bus.write_u32(0, 0xE1A0_0000); // MOV r0, r0
let info = cpu.step(&mut bus);
```

`step` returns `Result<StepInfo, Trap>`. Guest-visible failures are values, not
panics.

## Surface

- A32 data processing, shifts, multiplies (including signed dual multiplies
  and the `SMMUL`/`SMMLA`/`SMMLS` family), bitfield/extend operations, loads
  and stores, block transfers, branches, and `SVC`.
- CPSR/SPSR, mode switching, IRQ/FIQ/exception delivery.
- `Bus` and `Host` seams; `Memory<N>` for tests and small harnesses.
- CP15 register file and section/page translation through `MmuFault`.
- VFPv3 hard-float state and instructions (D0-D31/S0-S31, FPSCR/FPEXC,
  CP10/CP11 access gating, lazy-enable traps, load/store, arithmetic,
  compare, conversions). NEON opcodes currently trap undefined and HWCAP_NEON
  is not advertised.
- `Op`, `StepInfo`, `Cpsr`, and `Trap` for tracing and diagnostics.

This is not a complete ARMv7 system: Thumb, a full exception/vector model, and
device integration live outside this crate. It targets the A32 subset exercised
by the arm-rs Linux/UMPIRE guests.

The crate is `#![no_std]` and `#![forbid(unsafe_code)]`.

## Testing

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build --target wasm32-unknown-unknown
```

68 unit tests cover decode/execute, flags, modes, exceptions, the step loop,
and VFPv3. 19 integration tests cover MMU translation and faults.

## Lineage

Extracted from the Rust A32 core in
[`jpeckenpaugh/arm-rs-livive-net`](https://github.com/jpeckenpaugh/arm-rs-livive-net),
which ports the A32/CP15 behavior of the original arm-js emulator.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
