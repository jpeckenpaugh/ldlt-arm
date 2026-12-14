# ldlt-arm9p

A deterministic `no_std` (+ `alloc`) **9P2000.u protocol engine** with a
synchronous `HostFs` seam.

The library name is `ldlt_arm9p`.

```toml
[dependencies]
ldlt-arm9p = "0.1"
```

It is a **pure state machine**: one complete request frame in, one complete
reply frame out.

```text
emulator/virtio                    ldlt-arm9p
-------------                      ----------
read request bytes  ───────────►   Machine::handle(&frame)
                                       │
                                       ├─ fid table
                                       ├─ 9P codec
                                       └─ HostFs (root/lookup/read/write/...)
write reply bytes   ◄───────────   Vec<u8>
```

The engine knows nothing about virtio rings, guest memory, JavaScript, async
callbacks, or timers. That boundary is what makes it portable and testable.

## Why this shape

`js/9p.js` is an object with callbacks: handlers mutate `net9p.fs` and later
call `net9p.send_reply(...)`. The Rust version keeps the *state* (fids, msize,
per-fid names/parents/atime) explicit and makes each request a pure function
over it.

Current fidelity notes:

- `Tflush` and `Tauth` are implemented (JS crashes / omits them).
- Bad fids and malformed frames produce `Rerror`, never `abort()`/panic.
- `Tread`/`Twrite` offsets are parsed as real `u64` (JS reads only the low
  word and ignores the high word).
- Directory reads honor `offset` and `count`.
- `Rstat` sets the message-level stat length (Linux ignores it, but it is
  correct).
- QID `path` is the host `Entry` handle (u32) instead of a hash of the full
  browser path. The guest treats QID paths as opaque.
- Timestamps are milliseconds, matching `js/utils.js::getCurrentTime`.
- `Twstat` supports rename only, matching the JS implementation.

## Host filesystem

`HostFs` is synchronous in this slice:

```rust
pub trait HostFs {
    fn root(&mut self) -> Result<Entry, Errno>;
    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno>;
    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno>;
    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno>;
    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno>;
    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno>;
    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno>;
    fn remove(&mut self, entry: Entry) -> Result<(), Errno>;
    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno>;
    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno>;
    fn now_ms(&self) -> u32;
}
```

That is sufficient for native/headless and for a browser **Worker** using OPFS
synchronous access handles. If a main-thread async backend is required, the
next step is an event-driven wrapper:

```rust
enum Step {
    Reply(Vec<u8>),
    Call { token: u32, op: HostCall }, // host performs op, then Machine::resume
}
```

All per-request state already lives in `Machine`, so the handlers themselves do
not need to change shape.

## Build / test

```sh
cargo test
cargo build --release
cargo build --release --target wasm32-unknown-unknown
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

The integration tests in `tests/protocol.rs` exercise version negotiation,
attach/walk/open/read/write/create/remove/stat/rename, directory streams,
`O_TRUNC`, `Tflush`, and error paths against an in-memory `HostFs`.

## Scope / next steps

This crate is the protocol engine, not the virtio transport. To replace
`Net9p` end-to-end in the running emulator you still need:

1. A `HostFs` implementation for the target host (Node `fs`, OPFS, or an
   in-memory test tree).
2. A thin virtio adapter: copy `desc` bytes into a `Vec`, call
   `Machine::handle`, copy the reply into the next descriptor, and consume the
   chain. Since the engine is synchronous, no `send_reply` callback is needed.
3. Decide the async story for the browser (Worker + sync OPFS is the simplest
   v1; otherwise add the `Step::Call`/`resume` wrapper).
4. Differential tests: feed identical request frames to JS `Net9p` and
   `ldlt-arm9p` and compare reply frames (normalizing QID paths if needed),
   then boot the real guest with the Rust engine and verify
   `mount -t 9p ... armjs /v9fs` succeeds.

## Lineage

Extracted from the Rust 9P engine in
[`jpeckenpaugh/arm-rs-livive-net`](https://github.com/jpeckenpaugh/arm-rs-livive-net),
which ports `js/9p.js` and the original arm-js `Net9p` object.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
