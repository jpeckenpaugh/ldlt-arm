/*!
 * no_std 9P2000.u protocol engine (replacement for js/9p.js + Net9p).
 *
 * Copyright 2012, Ryota Ozaki (original arm-js)
 * Rust port: dual licensed under MIT or GPL-2.0-only, matching the original.
 *
 * Design
 * ------
 * This crate is deliberately a *pure state machine*:
 *
 * ```text
 * bytes in (one 9P request frame)  ->  bytes out (one 9P reply frame)
 * ```
 *
 * It has no knowledge of virtio, guest memory, JavaScript, timers, or async
 * callbacks. The emulator (JS today, Rust later) owns the vring descriptors
 * and copies the returned frame into the reply descriptor.
 *
 * Host filesystem access is behind [`HostFs`]. That trait is synchronous in
 * this first slice, which is enough for:
 *   - native/headless (Node fs),
 *   - a browser Worker using OPFS synchronous access handles,
 *   - unit/differential tests.
 *
 * If a genuinely async backend is required, the same engine can be lifted to
 * an event loop by turning each `HostFs` call into a suspendable step; all
 * per-request state already lives in `Machine` (fid table + parsed header),
 * so the handler bodies stay intact.
 *
 * Scope of this slice: full 9P2000.u message set used by Linux 3.10's v9fs
 * client, including Tflush and Tauth (which the JS implementation omits).
 */
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod fs;
pub mod machine;
pub mod proto;
pub mod wire;

pub use fs::{DirEntry, Entry, Errno, HostFs, Meta};
pub use machine::Machine;
pub use proto::Qid;
