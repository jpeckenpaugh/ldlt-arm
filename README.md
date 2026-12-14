# ldlt-arm

A local monorepo for the **deterministic A32 stack**: a `no_std` ARMv7-A
(A32) CPU core, a Versatile Express board model, and a 9P2000.u protocol
engine. The crates are usable independently, but together they model a small
deterministic machine with explicit host seams instead of hidden globals,
threads, or clocks.

## Layout

```text
ldlt-arm/
  crates/
    ldlt-arm-core/   A32 CPU core, Bus/Host seams, CP15, MMU
    ldlt-arm-devs/   Versatile Express machine and devices
    ldlt-arm9p/      9P2000.u protocol engine with a HostFs seam
```

Dependency direction:

```text
ldlt-arm-devs
  ├── ldlt-arm-core
  └── ldlt-arm9p

ldlt-arm-core   (independent)
ldlt-arm9p      (independent)
```

`ldlt-arm-core` owns no memory or devices; everything external crosses the
`Bus` and `Host` traits. `ldlt-arm9p` is a pure request-frame-in /
reply-frame-out state machine over a synchronous `HostFs` seam.
`ldlt-arm-devs` wires those seams into a board model (RAM, PL011 UART, SP804
timer, GIC-400, system registers/controller, and an optional virtio-9p
transport).

## Crates

| Crate | Version | crates.io | Docs |
| --- | --- | --- | --- |
| `ldlt-arm-core` | 0.1.2 | [crates.io](https://crates.io/crates/ldlt-arm-core) | [docs.rs](https://docs.rs/ldlt-arm-core) |
| `ldlt-arm-devs` | 0.1.0 | [crates.io](https://crates.io/crates/ldlt-arm-devs) | [docs.rs](https://docs.rs/ldlt-arm-devs) |
| `ldlt-arm9p` | 0.1.0 | [crates.io](https://crates.io/crates/ldlt-arm9p) | [docs.rs](https://docs.rs/ldlt-arm9p) |

Library names are `ldlt_arm_core`, `ldlt_arm_devs`, and `ldlt_arm9p`.

## Build and test

All commands are workspace-wide and can be run from the repository root.
CI runs the same set (see `.github/workflows/ci.yml`).

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --target wasm32-unknown-unknown
```

Install the wasm target if needed:

```sh
rustup target add wasm32-unknown-unknown
```

Thin `make` wrappers:

```sh
make fmt          # cargo fmt --all
make fmt-check    # cargo fmt --all --check
make clippy
make test
make build-wasm
make check        # fmt-check + clippy + test
```

## Packaging

Verify what would be published for each crate, without publishing:

```sh
make package-list
make package
```

Or directly:

```sh
cargo package -p ldlt-arm-core --list && cargo package -p ldlt-arm-core
cargo package -p ldlt-arm-devs --list && cargo package -p ldlt-arm-devs
cargo package -p ldlt-arm9p --list && cargo package -p ldlt-arm9p
```

`ldlt-arm-devs` depends on the other two crates by both version and path, so
the workspace builds locally while published manifests keep their crates.io
semantics.

## License

Each crate is dual-licensed under MIT OR GPL-2.0-only; see the per-crate
`LICENSE-MIT` and `LICENSE-GPL-2.0` files.
