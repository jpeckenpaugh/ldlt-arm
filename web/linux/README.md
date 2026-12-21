# Brix on Linux (wasm32)

**Brix on Linux** is an experiment and subset/build of
[Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
full Lodolite Brix web appliance — including its 2p and 4p gaming scenarios
and multi-display missions — lives at <https://brix.lodolite.studio/>.

This browser console boots Linux on the `ldlt-arm` A32 core: the
`ldlt-arm-linux-wasm` cdylib owns the whole machine (selectable 64–512 MiB
guest RAM, plus 32 MiB on 2.6; PL011, SP804, GIC-400, 9P share, Brix virtual
GPU window) and the Lodolite terminal;
`linux.js` selects the kernel and build variant, schedules `linux_run` slices,
maps keys and the Brix canvas, publishes host time, and keeps snapshot metadata
variant-aware.

Five kernel generations and three build variants are bundled:

| `?kernel=` | Kernel | Initramfs base | Boot method |
| --- | --- | --- | --- |
| `2.6` | 2.6.39.4 | `0x01000000` | ATAGS |
| `3.19` (default) | 3.19.8 | `0x00800000` | DTB |
| `4.19` | 4.19.325 | `0x01000000` | DTB |
| `5.15` | 5.15.227 | `0x01000000` | DTB |
| `6.19` | 6.19.14 | `0x01000000` | DTB |

| `?variant=` | Initramfs | Console |
| --- | --- | --- |
| `brix` (default) | `initramfs-<kernel>.cpio.gz` | Brix Desktop (800×600) + Lodolite System Manager on `ttyAMA0` |
| `generic` | `initramfs-<kernel>-generic.cpio.gz` | Original BusyBox-only rootfs; boots straight to `~ #`, with no Brix Desktop or System Manager auto-starting |
| `alpine` (3.19 only) | `initramfs-3.19.8-alpine.cpio.gz` | Alpine Linux 3.19.9 `armhf` rootfs with `apk`; boots to an Alpine `~ #` shell |

The Alpine variant is hard-float/VFP and uses the 3.19 kernel built with
`CONFIG_VFP=y`/`CONFIG_NEON=y`; the `ldlt-arm-core` CPU models VFPv3 (`armhf`
does not require NEON, which is not advertised yet). It is selectable in the
Build selector for kernel 3.19 only. Its `/etc/apk/repositories` points at the
host relay's plain-HTTP `/alpine/*` mirror (`http://10.0.2.2:8765/alpine/...`),
so guest `apk` needs no DNS or TLS; run it with the same relay/dev server as
`?opencode=1`:

```sh
# in the sibling ldlt-brix checkout, with make opencode-relay running:
make opencode-wasm-serve
# then open http://localhost:8080/linux/?kernel=3.19&variant=alpine
apk update
apk add --no-cache nano
```

`/alpine/*` is proxied by `opencode-relay.mjs` to the Alpine CDN (override with
`OPENCODE_ALPINE_MIRROR`). A plain `serve.sh`/Python static server serves the
Alpine rootfs but does not proxy package downloads.

The header RAM selector offers 64, 128, 256, and 512 MiB (plus 32 MiB on 2.6).
Tiers above 256 MiB keep the fixed VExpress device window free by moving the
extra RAM into a second bank at `0x20000000`, patched into the DTB/ATAGS by the
wasm boot layer. The header Speed selector changes host emulation slice budget
per animation frame only; guest time is fixed at 1 µs per retired instruction,
and there is no Clock control. Snapshots are disabled above 128 MiB, in
`?opencode=1` mode, and in the Alpine variant.

The `/` landing page links the Brix and generic variants (and the header offers
a Build selector that rewrites `?variant=` while keeping the chosen kernel;
Alpine is offered when kernel 3.19 is selected). Bare `/linux/` links remain the
Brix variant; add `?variant=generic` for the original shell-only build or
`?kernel=3.19&variant=alpine` for Alpine. Snapshot metadata includes the
variant so snapshots are never restored across variants.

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
`linux.js` fetches `./linux-machine.wasm`, `./Image-*`, the selected
variant's `./initramfs-*` archive, `./vexpress-*.dtb`, and `./share.bin`
relative to that path. Rebuild the Alpine asset with:

```sh
sh misc/alpine-3.19/build-initramfs.sh
```

Equivalently, by hand:

```sh
python3 -m http.server 8000 --directory web
```

In the `brix` variant, the browser page stacks the Brix-around-Linux display
above a full-width serial terminal so 80x24 glyphs stay readable. **Hide
terminal / Show terminal** in the header collapses the terminal when you want
the Brix surface alone; the preference is stored in `localStorage`
(`brix-linux-terminal`). The `generic` variant hides the Brix pane, view tabs,
and terminal toggle, leaving the full-width serial terminal.

The page header includes a **Build** selector that rewrites `?variant=` while
keeping the selected kernel. The backing data and controls are otherwise the
same in both variants.

## Bundled assets

| File | Notes |
| --- | --- |
| `index.html`, `linux.js`, `snapshot.js` | Demo UI, boot loop, IndexedDB snapshots |
| `net.js` | Fetch-backed user-mode network for the browser oc.sh test mode |
| `Image-*.gz` | gzip-compressed kernel `Image` files |
| `initramfs-*.cpio.gz` | Brix build: BusyBox 1.38.0 + `/usr/bin/brix` + System Manager initramfs (gzip; 3.19 rejects LZO) |
| `initramfs-*-generic.cpio.gz` | Generic build: original BusyBox 1.38.0 initramfs (gzip); shell only, no Brix/Manager auto-start |
| `initramfs-3.19.8-alpine.cpio.gz` | Alpine Linux 3.19.9 `armhf` minirootfs + custom `/init` (built by `misc/alpine-3.19/build-initramfs.sh`) |
| `vexpress-brix-*.dtb` | Compiled board DTBs |
| `share.bin` | Packed read-only 9P `/mnt/share` tree (see below) |
| `linux-machine.wasm` | Built by `build.sh`; not committed |

`linux.js` keeps an `ASSET_VERSION` cache-buster; bump it together with the
`<script>` query in `index.html` when a kernel/initramfs/DTB/share changes.

### share.bin

`share.bin` is the prebuilt 9P archive mounted at `/mnt/share`. It is
committed for parity with the previous `arm-rs.livive.net` demo and so the
Pages build serves the same files. It includes `game-appliance`,
`lodolite-loader` (the Lodolite System Manager), `mc`, `mcroot/`,
`umpire-guest`, and `umpire-play`. If it is absent, the module falls back to
the built-in `DemoFs` (`README` and `hello.txt`); the Brix `/init` falls back
to the BusyBox shell and the generic build is always a plain shell, so the demo
still boots. Repack it from a host directory when the guest share changes (see
`misc/linux-3.19/README.md`); the current system manager binary can be replaced
in place with `misc/lodolite-loader/update-share.py`.

### Serial terminal: Lodolite System Manager

On every bundled kernel in the default `brix` variant, `/init` starts Brix in
the background, then runs `/mnt/share/lodolite-loader` on `ttyAMA0` as a child
of `/init`, with `/bin/sh -i` falling back into place when the loader is
unavailable or quits. The `generic` variant uses the original unmodified
BusyBox initramfs instead: it mounts `/mnt/share` and execs `/bin/sh -i`
directly, with no Brix runtime or System Manager present.
The manager uses a full-screen colour TUI in the spirit of the earlier
Lodolite Loader: a white title bar (`Lodolite System Manager` plus kernel
version), a blue backdrop with bordered window boxes, black terminal-style
content panes, a cyan highlighted Quit row, and a white key-hint footer.
Its three boxes are:

- **Framebuffer Desktop App** — Brix PID/state/RSS/CPU%/threads, the virtual
  GPU's 800×600 RGBA8888 geometry, commit sequence, measured commit rate, and
  input-ring depth;
- **System** — memory used/free/buffers/cache, load average, uptime, and
  process count;
- **Status & Commands** — the live/paused refresh state, direct key hints, and
  the Quit option.

It samples immediately, refreshes once per host-wall second for 15 seconds,
draws one final `PAUSED` frame, and then stops updating. While paused it only
waits for a keypress (it does not loop the stats forever). Keys are
case-insensitive: `S`/`s` runs an interactive BusyBox shell child, `G`/`g`
runs `/mnt/share/game-appliance`, `P`/`p` pauses immediately, `R`/`r` restarts
the 15-second live window, and `Q`/`q` or `Esc` quits the manager so `/init`
drops to the base BusyBox shell prompt. The screen layout follows the terminal
size reported by `stty` (80×24 by default, 100×30, 132×43, or the portrait
sizes). The browser's `stty cols ... rows ...` terminal-size helper is
absorbed by the manager so resizing the terminal does not trigger commands or
shell startup.

The manager source lives in `misc/lodolite-loader/`; build and install it with:

```sh
sh misc/lodolite-loader/build.sh /tmp/opencode/lodolite-loader/lodolite-loader
python3 misc/lodolite-loader/update-share.py \
    web/linux/share.bin /tmp/opencode/lodolite-loader/lodolite-loader
```

Bump `ASSET_VERSION` after replacing `share.bin` so browsers reload it.

### Browser oc.sh test mode

`?opencode=1` on the wasm console boots the generic 3.19 BusyBox initramfs,
installs the virtio-net NIC, and turns on the JS user-mode network in
`net.js` (ARP/ICMP plus a browser-`fetch`-backed TCP proxy for guest HTTP
requests). After the `~ #` prompt appears, the page configures `eth0` as
`10.0.2.15/24` with gateway `10.0.2.2`, downloads `/tmp/oc.sh` from the host
relay, and runs it in the serial terminal. Use `&ocui=plain` for linear output.
`?opencode=1` defaults to the generic BusyBox rootfs; combine it with
`?variant=alpine` to run `oc.sh` on the Alpine rootfs (for example
`http://localhost:8080/linux/?kernel=3.19&variant=alpine&opencode=1`).

The relay is reached through a same-origin dev server:

```sh
# in the sibling ldlt-brix checkout, with make opencode-relay running:
make opencode-wasm-serve   # http://localhost:8080/linux/?opencode=1
```

Snapshots are disabled in this mode since the host network state is not part
of the emulated machine snapshot.

## Brix virtual GPU display appliance

In the `brix` variant, all five bundled kernels (2.6, 3.19, 4.19, 5.15, and
6.19) carry the Brix-on-Linux subset runner in `initramfs-<kernel>.cpio.gz`
and launch `/usr/bin/brix` from `/init`. The corresponding
`initramfs-<kernel>-generic.cpio.gz` archives do not carry `/usr/bin/brix` or
launch the System Manager. The guest display is a **memory-mapped virtual GPU
window** at physical
`0x10020000` (2 MiB); the JS hypervisor is the presentation bridge from that
window to the `<canvas>`. Presentation follows the `ldlt-gpu` panel contract:
a host-side **10 fps** target with dirty/sequence gating, so changed frames are
blitted once and unchanged frames are skipped. The 9P mount at `/mnt/share`
remains only the artifact/files share; it is not a framebuffer or input bus.

### Device window

Brix runs as root in the initramfs, creates `/dev/mem` with `mknod` if needed,
maps the window, validates the header and renders its 800×600 RGBA8888
frames directly into VRAM. Little-endian layout:

| Offset | Size | Meaning |
| --- | --- | --- |
| `0x0000` | 4 | magic `0x58495242` (`"BRIX"`) |
| `0x0004` | 4 | version `1` |
| `0x0008` | 4 | width `800` |
| `0x000c` | 4 | height `600` |
| `0x0010` | 4 | stride `3200` |
| `0x0014` | 4 | format `1` (RGBA8888) |
| `0x0018` | 4 | framebuffer offset `0x2000` |
| `0x001c` | 4 | framebuffer size `1,920,000` |
| `0x0020` | 4 | guest `commit_seq`; incremented after a complete frame |
| `0x0024` | 4 | host wall-clock milliseconds (wrapping `u32`, written by JS) |
| `0x0100` | 4 | input ring `head` (guest consumer index) |
| `0x0104` | 4 | input ring `tail` (host producer index) |
| `0x0200` | 1024 | 64 × 16-byte input records |
| `0x2000` | 1,920,000 | 800×600 RGBA8888 VRAM |

Guest code is the only writer of VRAM and `commit_seq`; the JS hypervisor is
the only host-side writer of the input ring tail. Both run single-threaded in
the wasm machine, so the shared ring indices do not require atomics.

### Host ABI

The wasm machine exposes the device to `linux.js` under the same Brix export
names; `linux_brix_fb_ptr()` now points into the device VRAM and the sequence
is the guest's commit counter:

| Export | Meaning |
| --- | --- |
| `linux_brix_fb_ptr() -> *const u8` | Stable pointer into wasm linear memory for the device's 800×600 RGBA8888 VRAM |
| `linux_brix_fb_width() -> u32` | 800 |
| `linux_brix_fb_height() -> u32` | 600 |
| `linux_brix_fb_stride() -> u32` | 3200 bytes per row |
| `linux_brix_fb_seq() -> u32` | Guest `commit_seq`; changes only after a complete frame |
| `linux_brix_host_time_ms(ms) -> i32` | Publish host wall-clock milliseconds into the device window (returns 0) |
| `linux_brix_input_push(kind, mods, code, x, y) -> i32` | Write one 16-byte record into the device input ring (always returns 0) |

Input records are 16 bytes little-endian: byte 0 kind (`1` key, `2` pointer
move, `3` pointer click, `4` pointer leave), byte 1 modifier bitmask
(Shift=1, Ctrl=2, Alt=4, Meta=8), bytes 2..3 `i16` key/button code, bytes
4..7 `i32` x in framebuffer pixels, bytes 8..11 `i32` y, bytes 12..15 zero.
The ring holds up to 64 records; when full the oldest record is dropped.

### JS hypervisor presentation

`linux.js` targets **10 fps** for Brix (`BRIX_TARGET_FPS = 10`,
`BRIX_FRAME_MS = 100`):

- it checks `linux_brix_fb_seq()` on each animation frame, but only copies the
  VRAM into the reusable `ImageData` and calls `putImageData` when the sequence
  changed **and** the next 100 ms presentation slot has arrived;
- if several guest commits occur before that slot, `brixLastSeq` stays at the
  previous blitted value, so the next slot presents only the latest frame;
- pointer moves are coalesced to at most one per display frame (latest point
  wins) and flushed before a click; keys and clicks are forwarded immediately;
- each animation frame publishes `performance.now()` into the device window's
  `host_ms` field so the guest can pace visual delays (such as the AI reply
  pause) against wall time instead of the fast emulated guest clock;
- no full-frame copy or canvas upload happens on every 9P chunk or animation
  frame.

### Build and pack

The wasm side builds with the normal command:

```sh
sh web/linux/build.sh
```

The committed `initramfs-*.cpio.gz` files are the Brix variant; the
`initramfs-*-generic.cpio.gz` files are the original BusyBox-only builds from
the stock base initramfs. To put a static ARM Brix runner into the 5.15
(default) or any other kernel initramfs:

```sh
sh scripts/pack-brix-initramfs.sh /path/to/brix
# another kernel -> explicit output path:
BRIX_INITRAMFS_OUT=web/linux/initramfs-3.19.8.cpio.gz \
  sh scripts/pack-brix-initramfs.sh /path/to/brix /path/to/initramfs-base.cpio.gz
```

`pack-brix-initramfs.sh [BRIX_BIN] [BASE_INITRAMFS]` installs
`/usr/bin/brix`, inserts `/usr/bin/brix >/dev/console 2>&1 &` after the 9P
mount, adds the `/mnt/share/lodolite-loader` launch as a child before the
`/bin/sh -i` fallback (`exec` remains only on the shell), removes any stale
`cache=none` option from the 9P mount, and repacks the gzip cpio archive. It
is idempotent, defaults to the 5.15 archive, accepts both `mount` and
`/bin/mount` 9P mount lines used by the 2.6/3.19/4.19/5.15/6.19 archives, and
leaves the other kernels' initramfs files untouched unless selected.
On a non-root host it re-executes under `fakeroot` so device nodes (e.g.
`dev/null`, `dev/ttyAMA0`) and root ownership survive the repack.
`BRIX_INITRAMFS_BASE` and `BRIX_INITRAMFS_OUT` can point at a copied base or a
separate output path for local experiments.

The committed `vexpress-brix-*.dtb` files bake `linux,initrd-start`/`end` for
the original initramfs byte count. The wasm `linux_load` path updates
`linux,initrd-end` in the loaded DTB to match the actual loaded initramfs
length, so a larger repacked 5.15 initramfs boots without rebuilding the DTB.
When the packed initramfs replaces the committed asset served by the page,
bump `ASSET_VERSION` together with its `<script>` query so browsers fetch it.

### Starter limits

- The transport is a `/dev/mem`-mapped virtual GPU device window, not a Linux
  DRM/simplefb or evdev driver; the committed 5.15 kernel and DTB still have no
  display/input driver stack.
- Framebuffer geometry is fixed at 800×600 RGBA8888 (stride 3200 bytes). Brix
  renders directly into VRAM and bumps the commit sequence only when a desktop
  input reports a changed frame.
- Input is polled from the device ring roughly every 16 ms and is non-blocking;
  up to 64 pending records are kept (oldest dropped).
- The 10 fps value is the host JS presentation target. Brix application state
  is not persisted and there is no disk or network in the guest; browser
  snapshots persist the whole machine memory separately.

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
`linux.js` expects. The stock initramfs produced by those scripts is the
`generic` variant; `initramfs-<kernel>-generic.cpio.gz` stores it beside the
Brix-packed `initramfs-<kernel>.cpio.gz` default used by `pack-brix-initramfs.sh`.

## Headless check

```sh
node scripts/linux-wasm-check.mjs --dir web/linux --kernel 3.19
node scripts/linux-wasm-check.mjs --dir web/linux --variant generic --kernel 3.19
```

Loads the built wasm, boots the selected kernel in the chosen variant, waits
for the expected console (Lodolite System Manager for `brix`, straight `~ #`
for `generic`), checks the manager stats in the Brix variant, presses lowercase
`s` to enter the shell there, and runs a few shell checks. The generic gate also
verifies `/usr/bin/brix` is absent and reaches the shell directly. It uses
`share.bin` when present and the built-in `DemoFs` otherwise, so it needs no
guest rootfs build. The Pages workflow runs all five kernels for both variants.

## Deployment

`.github/workflows/pages.yml` builds the wasm, checks the JavaScript, runs the
headless gate for all five kernels in both variants, and publishes `web/` to
GitHub Pages. The site root is the
landing page; the console is at `/linux/`.

## License

The demo HTML/JS moved here is `MIT OR GPL-2.0-only` (see [`LICENSE`](./LICENSE)).
The kernel, initramfs/BusyBox, and DTB assets are GPL-2.0-only third-party
works and are **not** MIT-licensed.
