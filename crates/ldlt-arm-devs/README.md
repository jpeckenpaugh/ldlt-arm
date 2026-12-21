# ldlt-arm-devs

A deterministic, `no_std` **Versatile Express machine** for an A32 CPU core.

The crate models the board around [`ldlt-arm-core`](https://crates.io/crates/ldlt-arm-core):
RAM, PL011 UART, SP804 timer, GIC-400, system registers, system controller, an
optional virtio-9p transport backed by [`ldlt-arm9p`](https://crates.io/crates/ldlt-arm9p),
and the memory-mapped Brix-on-Linux virtual GPU display/input window at `0x10020000`.

## Install

```toml
[dependencies]
ldlt-arm-devs = "0.1"
```

The library name is `ldlt_arm_devs`.

## Quick start

```rust
use ldlt_arm_core::Cpu;
use ldlt_arm_devs::Machine;

let mut machine = Machine::with_defaults();
let mut cpu = Cpu::new();

// Load a guest at its entry address, then step the CPU against the board.
let _ = machine.load(0x8000, &program);
let _ = cpu.step(&mut machine);
```

`Machine` implements `ldlt_arm_core::Bus`, so device reads and writes are total:
unknown offsets read as zero and writes are ignored rather than panicking.

## Surface

- RAM with load helpers, including a compact guest layout that places RAM above
  256 MiB in a high bank at `0x20000000` to leave the MMIO/GIC window free.
- PL011 UART with RX/TX queues and IRQ wiring.
- SP804 timer; time is supplied by the caller through `Machine::poll`.
- GIC-400 interrupt controller.
- Versatile Express system registers and system controller.
- Optional virtio-9p device backed by a caller-provided `ldlt_arm9p::HostFs`.
- Brix-on-Linux virtual GPU display window: an 800x600 RGBA8888 VRAM region, guest
  commit sequence, and bounded host-to-guest input ring owned by the machine
  and exposed to the JS hypervisor.
- `Machine` board model combining the above.

The crate is `no_std` + `alloc`, has no external crate dependencies outside the
two `ldlt-*` machine crates, and is `#![forbid(unsafe_code)]`.

## Testing

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build --target wasm32-unknown-unknown
```

Unit tests cover RAM (including the split guest layout), UART, timer, GIC,
sysregs, sysctl, virtio-9p, the Brix-on-Linux virtual GPU display window, and
the machine dispatch path.

## Lineage

Extracted from the Rust Versatile Express device models in
[`jpeckenpaugh/arm-rs-livive-net`](https://github.com/jpeckenpaugh/arm-rs-livive-net),
which port the device behavior of the original arm-js emulator.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
