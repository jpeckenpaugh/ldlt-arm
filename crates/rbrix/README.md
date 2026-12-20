# rbrix

**Brix on Linux** is an experiment and subset/build of
[Lodolite Brix](https://brix.lodolite.studio/), not a replacement for it. The
full Lodolite Brix web appliance, including its 2p and 4p gaming scenarios,
lives at <https://brix.lodolite.studio/>.

Brix on Linux runs Linux on an ARMv7-A Versatile Express state machine with a
native runner and a wasm32 browser console. **Rust Brix** (`rbrix`) is the Rust
implementation of this subset, built on the `ldlt-arm` crates.

```sh
cargo install rbrix
```

The Linux layer lives in
[`ldlt-arm-linux`](https://crates.io/crates/ldlt-arm-linux); `rbrix` keeps the
CLI, host 9P share, bare-metal ELF runner, and GPU self-test.

## Linux boot

The runner expects Linux boot blobs supplied by the caller:

```sh
rbrix --boot \
  --image build/linux-3.19/Image-3.19.8 \
  --dtb build/linux-3.19/vexpress-brix-3.19.dtb \
  --initramfs build/linux-3.19/initramfs-3.19.8.cpio.gz \
  --initramfs-base 0x00800000 \
  --9p ./share --9p-tag share \
  --net user
```

`--net user` attaches a virtio-net NIC backed by a rootless user-mode TCP/ARP
proxy: the guest NIC has MAC `52:54:00:12:34:56`, the virtual host/gateway is
`10.0.2.2` (`10.0.2.3` also accepted), and connections to `10.0.2.2:<port>`
are forwarded to host `127.0.0.1:<port>`. Without `--net` the NIC is absent and
boot behavior is unchanged. Guest setup:

```sh
ifconfig eth0 10.0.2.15 netmask 255.255.255.0 up
route add default gw 10.0.2.2
wget -O /tmp/hello.txt http://10.0.2.2:8123/hello.txt
cat /tmp/hello.txt
```

When a blob flag is omitted, `--root` (default `.`) is searched for the
profile's conventional file name (`Image-3.19.8`, `vexpress-brix-3.19.dtb`,
`initramfs-3.19.8.cpio.gz`).

2.6 uses `--atags --cmdline "console=ttyAMA0 mem=128M rdinit=/init"` and no
DTB. The guest mounts the host share at `/mnt/share` with 9P tag `share`.

## Other modes

- `rbrix [--root DIR] [--check]` validates the three stock blobs.
- `rbrix --baremetal FILE [--input FILE]` runs a flat-RAM ELF32 `ET_EXEC`
  image with the small Linux syscall subset (`read`, `write`, `exit_group`)
  plus the GPU hypercall.
- `rbrix --gpu-selftest | --gpu-selftest-negative` runs the host-only GPU
  reference scene.

Kernel and userspace assets are built by the parent project; they are not
embedded in this crate.

## Provenance

Extracted from `arm-rs-livive-net` at commit `727229c` (`rust/rbrix`) and
relicensed by the author into `ldlt-arm`.

## License

MIT OR GPL-2.0-only — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-GPL-2.0](LICENSE-GPL-2.0).
