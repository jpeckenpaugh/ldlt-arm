# ldlt-arm

A local monorepo for the **deterministic A32 stack**: a `no_std` ARMv7-A
(A32) CPU core, a Versatile Express board model, a 9P2000.u protocol engine, a
reusable Linux boot layer, its wasm32 build, and the native `rbrix` runner. The
crates are usable independently, but together they model a small deterministic
machine with explicit host seams instead of hidden globals, threads, or clocks.

## Layout

```text
ldlt-arm/
  crates/
    ldlt-arm-core/         A32 CPU core, Bus/Host seams, CP15, MMU
    ldlt-arm-devs/         Versatile Express machine and devices
    ldlt-arm9p/            9P2000.u protocol engine with a HostFs seam
    ldlt-arm-linux/        Linux profiles, ATAGS/DTB, shared CPU runner
    ldlt-arm-linux-wasm/   wasm32 cdylib: Linux machine + lterm console
    rbrix/                 native CLI, host 9P share, ELF and GPU runners
```

Dependency direction:

```text
ldlt-arm-linux
  ├── ldlt-arm-core
  ├── ldlt-arm-devs
  └── ldlt-arm9p

ldlt-arm-linux-wasm
  ├── ldlt-arm-linux
  └── lterm

rbrix
  ├── ldlt-arm-linux
  ├── ldlt-arm-core / ldlt-arm-devs / ldlt-arm9p
  └── ldlt-gpu-device / ldlt-gpu-protocol

ldlt-arm-core   (independent)
ldlt-arm9p      (independent)
```

`ldlt-arm-core` owns no memory or devices; everything external crosses the
`Bus` and `Host` traits. `ldlt-arm9p` is a pure request-frame-in /
reply-frame-out state machine over a synchronous `HostFs` seam.
`ldlt-arm-devs` wires those seams into a board model (RAM, PL011 UART, SP804
timer, GIC-400, system registers/controller, and an optional virtio-9p
transport). `ldlt-arm-linux` adds the kernel profiles, ATAGS/DTB setup, and the
deterministic CPU/machine runner shared by the wasm machine and `rbrix`.

## Crates

| Crate | Version | crates.io | Docs |
| --- | --- | --- | --- |
| `ldlt-arm-core` | 0.1.3 | [crates.io](https://crates.io/crates/ldlt-arm-core) | [docs.rs](https://docs.rs/ldlt-arm-core) |
| `ldlt-arm-devs` | 0.1.3 | [crates.io](https://crates.io/crates/ldlt-arm-devs) | [docs.rs](https://docs.rs/ldlt-arm-devs) |
| `ldlt-arm9p` | 0.1.3 | [crates.io](https://crates.io/crates/ldlt-arm9p) | [docs.rs](https://docs.rs/ldlt-arm9p) |
| `ldlt-arm-linux` | 0.1.0 | [crates.io](https://crates.io/crates/ldlt-arm-linux) | [docs.rs](https://docs.rs/ldlt-arm-linux) |
| `ldlt-arm-linux-wasm` | 0.1.0 | [crates.io](https://crates.io/crates/ldlt-arm-linux-wasm) | [docs.rs](https://docs.rs/ldlt-arm-linux-wasm) |
| `rbrix` | 0.1.1 | [crates.io](https://crates.io/crates/rbrix) | [docs.rs](https://docs.rs/rbrix) |

Library names are `ldlt_arm_core`, `ldlt_arm_devs`, `ldlt_arm9p`,
`ldlt_arm_linux`, and `ldlt_arm_linux_wasm`; `rbrix` is a binary.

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

The wasm machine requires an 8 MiB stack: `lterm`'s `Terminal::resize` builds a
full-size terminal grid on the stack, and the default ~1 MiB wasm stack traps in
`Terminal::write_bytes` during boot. This workspace sets the link flag in
[`.cargo/config.toml`](.cargo/config.toml):

```toml
[target.wasm32-unknown-unknown]
rustflags = ["-C", "link-arg=-zstack-size=8388608"]
```

Downstream consumers of `ldlt-arm-linux-wasm` must set the same flag in their own
`.cargo/config.toml`.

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

Verify what would be published for each crate, without publishing. The full
`cargo package` check resolves registry dependencies, so it has a pre-publish and
a post-publish form.

### Pre-publish (current state)

`ldlt-arm-linux-wasm` and `rbrix` depend on `ldlt-arm-linux 0.1.0`, which is not
on crates.io yet. Full packaging of those two crates fails with
`no matching package named ldlt-arm-linux`. The pre-publish target fully verifies
the four resolvable crates and uses `--list` for the two dependents:

```sh
make package-pre-publish
```

Or directly:

```sh
cargo package -p ldlt-arm-core
cargo package -p ldlt-arm-devs
cargo package -p ldlt-arm9p
cargo package -p ldlt-arm-linux
cargo package -p ldlt-arm-linux-wasm --list
cargo package -p rbrix --list
```

`make package-list` runs the `--list` form for all six crates.

### Post-publish

After `ldlt-arm-linux 0.1.0` is on crates.io, the dependent crates resolve and
the full target verifies everything:

```sh
make package
```

Or directly:

```sh
cargo package -p ldlt-arm-core
cargo package -p ldlt-arm-devs
cargo package -p ldlt-arm9p
cargo package -p ldlt-arm-linux
cargo package -p ldlt-arm-linux-wasm
cargo package -p rbrix
```

`ldlt-arm-devs`, `ldlt-arm-linux`, `ldlt-arm-linux-wasm`, and `rbrix` depend on
the other workspace crates by both version and path, so the workspace builds
locally while published manifests keep their crates.io semantics. Publish in
dependency order: `ldlt-arm-linux` first, then the wasm machine and `rbrix`.

## License

Each crate is dual-licensed under MIT OR GPL-2.0-only; see the per-crate
`LICENSE-MIT` and `LICENSE-GPL-2.0` files.
