# Alpine Linux 3.19.9 armhf initramfs asset

This directory builds the Alpine Linux minirootfs initramfs used for guest-side
`apk` testing on the Linux 3.19.8 appliance:

```text
web/linux/initramfs-3.19.8-alpine.cpio.gz
```

It is an Alpine armhf (hard-float) minirootfs with a custom `/init` that lands
at an interactive Alpine shell (`~ #`). Unlike the Brix initramfs, it does not
auto-start `oc.sh` or the Lodolite System Manager.

## Pinned source

```text
alpine-minirootfs-3.19.9-armhf.tar.gz
  url    https://dl-cdn.alpinelinux.org/alpine/v3.19/releases/armhf/alpine-minirootfs-3.19.9-armhf.tar.gz
  sha256 3c3694263d7994a63bd1f2de4afd9fd653ed750b441e3b24607e8a2a8fdc4690
```

The build script downloads the tarball into `build/alpine-3.19/` (ignored by
git), verifies the SHA-256, extracts as root via `fakeroot`, modifies the
rootfs, and repacks it as deterministic `newc` cpio + `gzip -9 -n`.

## Rebuild

From the `ldlt-arm` repository root:

```sh
sh misc/alpine-3.19/build-initramfs.sh
```

The host needs `fakeroot`, `tar`, `cpio`, `gzip`, `sha256sum`, and `curl` or
`wget`. `fakeroot` preserves root ownership and device nodes without root
privileges. Optional overrides:

```text
ALPINE_MINIROOTFS_CACHE   download cache directory (default build/alpine-3.19)
ALPINE_MINIROOTFS_TARBALL pre-downloaded tarball (still hash-verified)
ALPINE_INITRAMFS_OUT      output archive path
ALPINE_PROXY_BASE         guest APK mirror base (default http://10.0.2.2:8765/alpine)
```

The output is deterministic for a fixed tarball and default `ALPINE_PROXY_BASE`:
entries are sorted with `LC_ALL=C`, inodes/device numbers are normalized by
`cpio --reproducible`, all mtimes are pinned to the Alpine release epoch
(`ALPINE_MTIME=1759901460`), and gzip omits the timestamp (`-n`).

## Rootfs layout and `/init`

- Alpine base from `alpine-minirootfs-3.19.9-armhf`: musl
  (`/lib/ld-musl-armhf.so.1`), BusyBox applets, `apk` (`/sbin/apk`), and
  `/etc/apk/keys` are preserved with original symlinks, modes, and ownership.
- `/etc/apk/repositories` is rewritten to the host relay gateway (no guest DNS
  or TLS needed):

  ```text
  http://10.0.2.2:8765/alpine/v3.19/main
  http://10.0.2.2:8765/alpine/v3.19/community
  ```

- `/init` is a POSIX `sh` script that:
  - mounts `/proc`, `/sys`, and `/dev` (`devtmpfs` when supported, otherwise
    tmpfs with fallback device nodes);
  - mounts the `share` tag at `/mnt/share` with
    `trans=virtio,version=9p2000.u` best-effort;
  - configures `eth0` as `10.0.2.15/24` with default route `10.0.2.2` when
    `/sys/class/net/eth0` exists (using `ifconfig`/`route` or `ip` fallback);
  - sets hostname `lodolite`, `HOME=/root`, `cd /root`, and `PS1='~ # '`;
  - turns off guest echo with `stty -echo` so the browser wasm runner's
    existing `stty echo` injection and `~ #` prompt detection keep working;
  - execs `/bin/sh -i` (via `setsid`/`cttyhack` only if that applet is
    present; the Alpine minirootfs BusyBox does not include `cttyhack`).
- Static `/dev` nodes (`console`, `null`, `zero`, `full`, `random`, `urandom`,
  `tty`, `tty0`, `ttyAMA0`, `kmsg`) are included as a fallback and for the
  kernel console before `/init` runs. `/tmp` is mode `1777`; `/root`, `/etc/apk`,
  and `/var/cache/apk` exist.

## Host relay proxy

The guest's APK URLs map directly to the host relay's `/alpine/*` proxy:

```text
guest http://10.0.2.2:8765/alpine/v3.19/main/armhf/APKINDEX.tar.gz
  -> ldlt-brix/scripts/opencode-relay.mjs /alpine/*
  -> https://dl-cdn.alpinelinux.org/alpine/v3.19/main/armhf/APKINDEX.tar.gz
```

`opencode-relay.mjs` handles `GET`/`HEAD` under `/alpine/*`, streaming binary
tarballs/indexes and preserving status, `Content-Type`, `Content-Length`,
`Cache-Control`, `Last-Modified`, and `ETag`. The upstream base is
configurable with `OPENCODE_ALPINE_MIRROR` (default
`https://dl-cdn.alpinelinux.org/alpine`). `opencode-wasm-serve.mjs` forwards
`/alpine/*` to the relay alongside `/relay/*`, `/oc.sh`, and `/health`.

Example guest test (with the relay and wasm dev server running; open
`http://localhost:8080/linux/?kernel=3.19&variant=alpine`):

```sh
apk update
apk add --no-cache nano
```

## Compatibility notes

- **VFP/NEON:** Alpine `armhf` is hard-float and requires VFP, but not NEON.
  The Linux 3.19.8 kernel is built with `CONFIG_VFP=y` and `CONFIG_NEON=y`,
  and `ldlt-arm-core` models VFPv3 (including CP10/CP11, CPACR/FPEXC lazy
  enable, loads/stores, arithmetic, compare and conversions). NEON is not
  modelled or advertised (`MVFR1=0`, no `HWCAP_NEON`); `armhf` binaries work,
  while packages explicitly using NEON instructions would trap undefined.
- **Kernel age:** musl 1.2.4 and Alpine 3.19 BusyBox/apk are built for
  reasonably old kernels, but newer packages pulled from `v3.19` may probe
  newer syscalls (e.g. `statx`, `getrandom`). Linux 3.19 provides fallbacks for
  libc crypto/random, but some optional packages may need newer kernels.
- **9P:** Linux 3.19's 9P client defaults to 9P2000.L while the emulated host
  server speaks 9P2000.u; `/init` pins `version=9p2000.u` to match.
- **fakeroot:** Build with `fakeroot` (automatic when non-root) so archive
  ownership stays `0:0` and device nodes remain in the cpio stream.
