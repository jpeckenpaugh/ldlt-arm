# Linux on Lodolite Brix (wasm32)

The browser console that boots Linux on the `ldlt-arm` A32 core: the
`ldlt-arm-linux-wasm` cdylib owns the whole machine (128 MiB RAM, PL011,
SP804, GIC-400, 9P share) and the Lodolite terminal; `linux.js` only loads
assets, schedules `linux_run` slices, maps keys, and blits the framebuffer.

Five kernel generations are bundled:

| `?kernel=` | Kernel | Initramfs base | Boot method |
| --- | --- | --- | --- |
| `2.6` | 2.6.39.4 | `0x01000000` | ATAGS |
| `3.19` (default) | 3.19.8 | `0x00800000` | DTB |
| `4.19` | 4.19.325 | `0x01000000` | DTB |
| `5.15` | 5.15.227 | `0x01000000` | DTB |
| `6.19` | 6.19.14 | `0x01000000` | DTB |

## Build the wasm module

```sh
sh web/linux/build.sh
```

This runs `cargo build -p ldlt-arm-linux-wasm --release --target
wasm32-unknown-unknown` from the repository root and installs
`target/wasm32-unknown-unknown/release/ldlt_arm_linux_wasm.wasm` as
`web/linux/linux-machine.wasm`.

`linux-machine.wasm` is **not committed** (see `.gitignore`); it is rebuilt
from the workspace on every Pages deploy. Do not commit a stale prebuilt copy.

## Serve locally

```sh
sh web/linux/serve.sh          # http://localhost:8000/linux/
sh web/linux/serve.sh 9000     # custom port
```

Serve `web/` as the document root so the demo stays at `/linux/`;
`linux.js` fetches `./linux-machine.wasm`, `./Image-*`, `./initramfs-*`,
`./vexpress-*.dtb`, and `./share.bin` relative to that path.

Equivalently, by hand:

```sh
python3 -m http.server 8000 --directory web
```

## Bundled assets

| File | Notes |
| --- | --- |
| `index.html`, `linux.js`, `snapshot.js` | Demo UI, boot loop, IndexedDB snapshots |
| `Image-*.gz` | gzip-compressed kernel `Image` files |
| `initramfs-*.cpio.gz` | BusyBox 1.38.0 initramfs (gzip; 3.19 rejects LZO) |
| `vexpress-brix-*.dtb` | Compiled board DTBs |
| `share.bin` | Packed read-only 9P `/mnt/share` tree (see below) |
| `linux-machine.wasm` | Built by `build.sh`; not committed |

`linux.js` keeps an `ASSET_VERSION` cache-buster; bump it together with the
`<script>` query in `index.html` when a kernel/initramfs/DTB/share changes.

### share.bin

`share.bin` is the prebuilt 9P archive mounted at `/mnt/share`. It is
committed for parity with the previous `arm-rs.livive.net` demo and so the
Pages build serves the same files. It includes `game-appliance`,
`lodolite-loader`, `mc`, `mcroot/`, `umpire-guest`, and `umpire-play`. If it
is absent, the module falls back to the built-in `DemoFs` (`README` and
`hello.txt`), so the demo still boots. Repack it from a host directory when
the guest share changes (see `misc/linux-3.19/README.md`).

## Brix framebuffer appliance (starter 9P bridge)

Linux 5.15 can also run the Brix userspace runner from the initramfs. The
committed 5.15 kernel has no display or input driver stack yet, so this starter
reuses the existing virtio-9P mount at `/mnt/share` as a small host bridge:

- `/mnt/share/.brix-fb` — fixed 800×600 RGBA8888 framebuffer (1,920,000
  bytes, stride 3200). The guest writes it (offset writes are supported;
  opening with `O_TRUNC` is a no-op). It is write-only from the guest.
- `/mnt/share/.brix-input` — fixed 16-byte readable pseudo-file. Each read at
  offset 0 pops one queued input record; an empty queue returns 16 zero bytes.
  Continuation reads at offsets 1..15 return the rest of that same record.

Both names are root dotfiles: normal `ls /mnt/share` still lists the existing
share entries, while `ls -a /mnt/share` shows `.brix-fb` and `.brix-input`.
The wasm module's `BrixFs` host-filesystem layer wraps `ArchiveFs`/`DemoFs`
and adds those two entries; writes to `.brix-fb` advance a sequence counter
and input events come from a bounded 64-entry queue that drops the oldest
record when full.

### Host ABI

When present, `linux.js` blits the static framebuffer directly from wasm
memory and forwards input:

| Export | Meaning |
| --- | --- |
| `linux_brix_fb_ptr() -> *const u8` | Stable pointer into wasm linear memory for 800×600 RGBA8888 bytes |
| `linux_brix_fb_width() -> u32` | 800 |
| `linux_brix_fb_height() -> u32` | 600 |
| `linux_brix_fb_stride() -> u32` | 3200 bytes per row |
| `linux_brix_fb_seq() -> u32` | Wrapping counter incremented after framebuffer writes |
| `linux_brix_input_push(kind, mods, code, x, y) -> i32` | Enqueue one input record (always returns 0) |

Input records are 16 bytes little-endian: byte 0 kind (`1` key, `2` pointer
move, `3` pointer click, `4` pointer leave), byte 1 modifier bitmask
(Shift=1, Ctrl=2, Alt=4, Meta=8), bytes 2..3 `i16` key/button code, bytes
4..7 `i32` x in framebuffer pixels, bytes 8..11 `i32` y, bytes 12..15 zero.

### Build and pack

The wasm side builds with the normal command:

```sh
sh web/linux/build.sh
```

To put a static ARM Brix runner into the 5.15 initramfs (the default base is
`web/linux/initramfs-5.15.227.cpio.gz`):

```sh
sh scripts/pack-brix-initramfs.sh /path/to/brix
# or: BRIX_BIN=/path/to/brix sh scripts/pack-brix-initramfs.sh
```

`pack-brix-initramfs.sh [BRIX_BIN] [BASE_INITRAMFS]` installs
`/usr/bin/brix`, changes the `/mnt/share` 9P mount to include `cache=none`,
inserts `/usr/bin/brix >/dev/console 2>&1 &` after the mount and before the
BusyBox shell, and repacks the gzip cpio archive. It is idempotent, defaults
to the 5.15 archive only, and leaves the other kernels' initramfs files
untouched. On a non-root host it re-executes under `fakeroot` so device nodes
(e.g. `dev/null`, `dev/ttyAMA0`) and root ownership survive the repack.
`BRIX_INITRAMFS_BASE` and `BRIX_INITRAMFS_OUT` can point at a copied base or a
separate output path for local experiments.

The committed `vexpress-brix-*.dtb` files bake `linux,initrd-start`/`end` for
the original initramfs byte count. The wasm `linux_load` path updates
`linux,initrd-end` in the loaded DTB to match the actual loaded initramfs
length, so a larger repacked 5.15 initramfs boots without rebuilding the DTB.
When the packed initramfs replaces the committed asset served by the page,
bump `ASSET_VERSION` together with its `<script>` query so browsers fetch it.

### Starter limits

- The transport is a 9P pseudo-file bridge, not a real `simplefb`/virtio-input
  device; the 5.15 kernel and DTB have no display/input drivers yet.
- Framebuffer geometry is fixed at 800×600 RGBA8888; the guest writes the full
  frame to `.brix-fb` when its framebuffer hash changes and polls
  `.brix-input` roughly every 16 ms.
- Input is polled and non-blocking: an empty read is 16 zero bytes, and at
  most 64 pending records are kept (oldest dropped). There is no persistence
  of Brix state, no disk, and no network in the guest.

## Kernel/DTB/initramfs provenance

The kernel assets are third-party GPL-2.0-only binaries; see
[`THIRD_PARTY.md`](./THIRD_PARTY.md). Reproducible build scripts, container
recipes, patch files, and `.dts.in` sources live in the repository's
`misc/` directory:

- [`misc/linux-2.6.39/`](../../misc/linux-2.6.39/README.md)
- [`misc/linux-3.19/`](../../misc/linux-3.19/README.md)
- [`misc/linux-4.19/`](../../misc/linux-4.19/README.md)
- [`misc/linux-5.15/`](../../misc/linux-5.15/README.md)
- [`misc/linux-6.19/`](../../misc/linux-6.19/README.md)

Each `misc/linux-*/build.sh` builds in a pinned container and writes to
`build/linux-*/`; copy the resulting `Image-*.gz`,
`initramfs-*.cpio.gz`, and `vexpress-brix-*.dtb` here under the exact names
`linux.js` expects.

## Headless check

```sh
node scripts/linux-wasm-check.mjs --dir web/linux --kernel 3.19
```

Loads the built wasm, boots the selected kernel, waits for the BusyBox prompt,
and runs a few shell checks. It uses `share.bin` when present and the built-in
`DemoFs` otherwise, so it needs no guest rootfs build.

## Deployment

`.github/workflows/pages.yml` builds the wasm, checks the JavaScript, runs the
headless gate, and publishes `web/` to GitHub Pages. The site root is the
landing page; the console is at `/linux/`.

## License

The demo HTML/JS moved here is `MIT OR GPL-2.0-only` (see [`LICENSE`](./LICENSE)).
The kernel, initramfs/BusyBox, and DTB assets are GPL-2.0-only third-party
works and are **not** MIT-licensed.
