# ldlt-arm-linux-wasm

A **wasm32 `no_std` VExpress machine that boots Linux to a BusyBox shell** in
the browser.

The crate is the wasm32 sibling of `rbrix --boot`. It owns a static arena and
bump allocator, the terminal grid, the framebuffer, the read-only 9P shares, and
a C ABI (`linux_*`, `term_*`, `scratch_*`). The CPU, machine, kernel profiles,
ATAGS/DTB setup, and the Linux trap loop come from
[`ldlt-arm-linux`](https://crates.io/crates/ldlt-arm-linux); the character
terminal comes from [`lterm`](https://crates.io/crates/lterm).

Kernel Images, initramfs archives, BusyBox, DTBs, and `share.bin` are demo
assets and are **not** part of this crate.

## Building

```sh
rustup target add wasm32-unknown-unknown
cargo build -p ldlt-arm-linux-wasm --release --target wasm32-unknown-unknown
```

The crate is `crate-type = ["cdylib"]`: it defines its own `#[panic_handler]`
and `#[global_allocator]`, so it is not also built as an `rlib`.

## Build requirements

The wasm module needs an 8 MiB stack. `lterm::Terminal::resize` builds a
full-size (up to 132x50) scratch grid on the stack, and the default wasm stack
(~1 MiB) is too small for that plus the boot frames. Without this link flag the
module traps with an out-of-bounds memory access in `Terminal::write_bytes`
during boot.

Add this to the consuming workspace's `.cargo/config.toml`:

```toml
[target.wasm32-unknown-unknown]
rustflags = ["-C", "link-arg=-zstack-size=8388608"]
```

This workspace ships the same setting in `.cargo/config.toml`; the flag is
mandatory for downstream builds that depend on this crate from crates.io.

## Packaging

This crate is a wasm-only `no_std` cdylib with its own panic handler and global
allocator. The host `cargo package` verifier cannot link it, so package/publish
with `--no-verify`:

```sh
cargo package -p ldlt-arm-linux-wasm --no-verify
cargo publish --no-verify -p ldlt-arm-linux-wasm
```

The wasm32 build plus the browser/headless boot gates are the authoritative
verification.

## ABI

The exported names and `ABI_VERSION = 1` are unchanged from the original
`arm-linux-wasm` module:

```text
linux_abi_version()                    -> 1
linux_asset_ptr()/linux_asset_cap()    staging buffer for one boot blob
linux_load(kind, len)                  kind 0=dtb 1=image 2=initramfs
linux_load_atags(kind, len)            image/initramfs only (no DTB)
linux_set_initramfs_base(addr)
linux_set_ram_mb(mb)
linux_set_time_scale(ns)
linux_boot() / linux_boot_atags()
linux_run(max_steps) -> 0 budget, 3 fault
linux_steps()/linux_pc()/linux_fault()/linux_output_seq()
scratch_ptr()/scratch_cap()
term_input(len)/term_paste(len)
term_render()/term_blink(on)/term_text(cap)
term_take_bel()/term_resize(cols, rows)
term_fb_ptr()/term_fb_width()/term_fb_height()
```

## Provenance

Extracted from `arm-rs-livive-net` at commit `727229c`
(`rust/arm-linux-wasm`) and relicensed by the author into `ldlt-arm`.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
