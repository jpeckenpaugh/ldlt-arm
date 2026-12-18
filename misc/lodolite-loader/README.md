# Lodolite System Manager (`/mnt/share/lodolite-loader`)

The Lodolite System Manager is part of the **Brix on Linux** experiment, a
subset/build of [Lodolite Brix](https://brix.lodolite.studio/), not a
replacement for it. The full Lodolite Brix web appliance, including its 2p and
4p gaming scenarios, lives at <https://brix.lodolite.studio/>.

`lodolite-loader` is the serial terminal program launched by `/init` on
`ttyAMA0` in the bundled Brix-variant initramfs archives
(`initramfs-<kernel>.cpio.gz`). The `initramfs-<kernel>-generic.cpio.gz`
archives do not launch the manager and boot straight to BusyBox. The manager
runs as a child of `/init` (BusyBox shell is the fallback and becomes PID 1
when the manager exits). It replaces the original 4.3 KB Lodolite Loader menu
with a full-screen colour TUI in the same retro style: white title/footer bars,
blue backdrop, bordered double-line window boxes, black content panes, and a
cyan highlighted Quit row. The boxes show a live, BusyBox-style status panel
for the Brix-on-Linux framebuffer desktop:

- **Framebuffer Desktop App**: Brix PID/state/RSS/CPU%/threads, virtual GPU
  geometry and format, guest commit sequence, measured commit rate (host wall
  clock), and input ring depth.
- **System**: memory used/free/buffers/cache, load average, uptime, process
  count, and kernel release.
- **Status & Commands**: live countdown, key hints, and the Quit option.

It refreshes once per second for 15 seconds using the virtual GPU's `host_ms`
field (host wall time, not the accelerated guest clock), renders a final
`PAUSED` frame, and then stops updating until a key is pressed. Keys are
case-insensitive:

| Key | Action |
| --- | --- |
| `S` / `s` | Run an interactive `/bin/sh -i` child, then return to the manager |
| `G` / `g` | Run `/mnt/share/game-appliance`, then return to the manager |
| `P` / `p` | Pause auto-refresh immediately |
| `R` / `r` | Restart the 15-second live window |
| `Q` / `q` / `Esc` | Quit the manager; `/init` drops to the base `/bin/sh -i` prompt |

The manager queries the tty window size with `TIOCGWINSZ` so its boxes fill the
whole screen at every supported terminal size. It also absorbs the browser's
`stty cols C rows R\r` size command and applies it to the tty, so terminal
resizing does not trigger commands.

## Build

The manager is a static ARM EABI5 soft-float musl binary built directly with
`rustc` (no Cargo project or sysroot needed):

```sh
sh misc/lodolite-loader/build.sh
# default output: /tmp/opencode/lodolite-loader/lodolite-loader
```

`build.sh` uses the local Rust toolchain under `/tmp/opencode` when present
and can be overridden with `LOADER_TARGET`. The binary is 445,612 bytes
(~436 KiB) because it uses Rust `std`; execution from the 9P share only adds a
small fraction of a second on the A32 emulator.

## Install into `share.bin`

`share.bin` is an A9FS archive. Replace only the root `lodolite-loader` entry
(mode `0755`) while preserving every other file and directory:

```sh
python3 misc/lodolite-loader/update-share.py \
    web/linux/share.bin /tmp/opencode/lodolite-loader/lodolite-loader
```

The script validates the archive, writes atomically in place, and prints the
new archive/loader SHA-256. Bump `ASSET_VERSION` in `web/linux/linux.js` and
`web/linux/index.html` after changing `share.bin`.

The Brix-variant `initramfs-<kernel>.cpio.gz` `/init` launches
`/mnt/share/lodolite-loader` when it is executable and falls back to
`/bin/sh -i` otherwise. Generic `initramfs-<kernel>-generic.cpio.gz` archives
never include or launch it. Re-run `scripts/pack-brix-initramfs.sh` for each
Brix kernel initramfs after changing that launch wrapper.
