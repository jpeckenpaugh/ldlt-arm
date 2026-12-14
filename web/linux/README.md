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
`./vexpress-*.dtb`, and (when present) `./share.bin` relative to that path.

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
| `share.bin` | Optional packed mutable 9P `/mnt/share` tree (see below); not committed |
| `binaries/` | Optional staged Debian static ARM binaries + `manifest.json`; not committed |
| `linux-machine.wasm` | Built by `build.sh`; not committed |

`linux.js` keeps an `ASSET_VERSION` cache-buster; bump it together with the
`<script>` query in `index.html` when a kernel/initramfs/DTB/share changes.

### share.bin (optional)

`share.bin` is a prebuilt 9P archive mounted at `/mnt/share`. It is
**optional and not committed**. Without it the module uses the built-in
demo files (`README` and `hello.txt`), so the demo still boots and CI needs no
guest rootfs build.

The file tree is mutable at runtime. The page's **📁 Upload** button and the
drag-and-drop zone on the terminal write each file to the selected destination
(`bin/` by default) with mode 0755 through the `share_add_file` wasm export.
The running machine shares the same `MemFs`, so files appear over the existing
virtio-9P device without networking, a kernel change, or a reboot. If the guest
does not list a new file immediately, remount `/mnt/share` or run
`echo 3 > /proc/sys/vm/drop_caches` to drop the 9P attribute cache.

To use a local share, pack a host directory into the archive (see
`misc/linux-3.19/README.md`) and copy it to `web/linux/share.bin`; the dev
server then serves it and `linux.js` loads it automatically. Repack it
whenever the guest share changes. Keep it out of git (it is ignored); the
Pages deploy carries only the committed kernel assets.

### Staged static binaries (optional)

`web/linux/binaries/` holds ten Debian 12 (bookworm) armel static executables
plus a `manifest.json` for the **Staged binaries** selector. Generate it from
Debian main with:

```sh
python3 scripts/stage-armel-binaries.py
# or: python3 scripts/stage-armel-binaries.py --refresh
```

The script resolves each package from `binary-armel/Packages.xz`, verifies the
`.deb` SHA256, extracts the executable with `ar` + Python's `tarfile`, checks
that it is a 32-bit little-endian ARM EABI static ELF without `PT_INTERP`, and
rejects anything over the 24 MiB `share_add_file` cap. It installs the binaries
with mode 0755 and rewrites the manifest.

The binaries and manifest are **not committed** (they are gitignored); the
deployed demo simply hides the staged bar when `./binaries/manifest.json` is
missing. With a local run, choose a binary and click **Inject**; the page
fetches the file and calls `share_add_file` for `bin/<name>`, the same byte path
as **📁 Upload**. The status line shows the injected path, size, and a suggested
test command such as `/mnt/share/bin/bash --version`.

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
node scripts/linux-upload-check.mjs --kernel 6.19
```

The first boots the selected kernel, waits for the BusyBox prompt, and runs a
few shell checks. The second uploads a text file before boot and checks
`cat /mnt/share/bin/upload.txt`; pass `--binary PATH --name NAME` to upload an
ARM static binary with mode 0755 and run it, and `--after-boot` to upload into
an already-mounted share instead of seeding before boot. Both scripts use a
local `share.bin` when present and the built-in demo files otherwise, so they
need no guest rootfs build.

## Deployment

`.github/workflows/pages.yml` builds the wasm, checks the JavaScript, runs the
headless gate, and publishes `web/` to GitHub Pages. The site root is the
landing page; the console is at `/linux/`.

## License

The demo HTML/JS moved here is `MIT OR GPL-2.0-only` (see [`LICENSE`](./LICENSE)).
The kernel, initramfs/BusyBox, and DTB assets are GPL-2.0-only third-party
works and are **not** MIT-licensed.
