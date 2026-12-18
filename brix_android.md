# Lodolite Brix · Android 2.3.7 bring-up

Engineering handoff · December 16, 2026 · Proposed implementation, untested

**First release goal** — Boot Gingerbread’s own `/init` as PID 1, reach an interactive Android serial shell and run the same acceptance script under native `rbrix` and browser Wasm. Use the same kernel, device tree and ramdisk bytes on both hosts.

**Longer-term goal** — Launch an original test APK on a touch-capable virtual phone and measure whether Lodolite’s Rust GPU can reduce the cost of composing its screen.

## Design decision

Take Option B. Treat Brix as a new Android device. Keep the existing Versatile Express board and add a small Android product configuration for it. Preserve the five existing Linux demos. Do not begin by reproducing Goldfish, booting a stock phone image or building a general GLES driver.

Use one question to decide each extension. **What is the smallest missing behavior that prevents the next observable result?** Capture a reproducer, implement the behavior in the appropriate layer, then rerun both hosts. Keep an explicit list of omitted features and any substitutions.

| Decision | Starting point | What must be verified |
|---|---|---|
| Guest | AOSP `android-2.3.7_r1`, Gingerbread | Resolve the manifest and pin every project revision. The tag identifies the source release, not a Brix image. |
| Kernel | Existing Linux 3.19.8 Brix profile and matching DTB | Recover its build recipe and actual configuration. Check old Android userspace ABI compatibility. |
| CPU | Little-endian ARM EABI, A32, software floating point | Audit generated code, assembly and prebuilt libraries for Thumb, VFP, NEON and missing instructions. |
| Memory | Start with the known working profile. Target 256 MiB if needed. | Match the host allocation, DTB memory node, boot arguments and actual load ranges. |
| Storage | Small gzip-compressed newc initramfs with an embedded /system tree | Keep /data and /cache writable and ephemeral. Make 9P optional for development. |
| Display | Portrait 320 × 480, RGB565 scanout, 10 Hz presentation target | Negotiate formats and stride. Keep guest time independent of host presentation. |
| Runtime | Dalvik interpreter first | Verify the selected build disables JIT and avoids unsupported native code. |

### Why Linux 3.19.8 first

Brix already has a boot path for this board and kernel. Upstream Binder was available in 3.19, while vanilla 2.6.39 falls in a gap in upstream Binder support. Neither fact establishes that the shipped image has the driver enabled or that its ABI matches Gingerbread. Keep the working kernel unchanged through the first userspace probe if possible. Use a separate Android kernel config when required.

## What exists and what needs engineering

| Layer | Existing implementation | Android work |
|---|---|---|
| ldlt-arm-core | Rust no_std A32 CPU, MMU, CP15, Bus and Host interfaces | Trace unsupported instructions and faults. The core documents missing Thumb support. |
| ldlt-arm-devs | RAM, PL011 UART, timer, interrupts and optional virtio-9p | Add a display and input device only when their probes are ready. |
| ldlt-arm-linux | Shared machine runner and Linux boot profiles | Add an explicit guest asset manifest or profile without changing stock defaults. |
| rbrix / ldlt-arm-linux-wasm | Native Linux CLI and browser console | Drive the same serial checks, report matching guest markers and preserve diagnostics. |
| ldlt-gles / ldlt-gpu-device | Deterministic Rust renderer with textures, blending, clipping, blits and replay | Prove buffer import and composition for the guest’s actual formats. |
| ldlt-gpu-protocol | Frozen command stream for bare-metal submission | Design a Linux-accessible transport if composition earns its place. |

The renderer documents a **GLES 3.0-style capability profile** with additional features. Do not advertise GLES 3.2 conformance or assume EGL, legacy fixed-function operations or binary Android driver compatibility.

## Workstream A · First release

### M0 — Establish two reproducible baselines

1. Record the ARM and GPU repository commits, Cargo.lock files, toolchain versions and SHA-256 hashes of the known-good boot blobs. Locate the matching kernel sources, patches, DTB source and config. The crates alone do not supply the guest images.
2. Boot stock Linux 3.19.8 on both hosts and save serial transcripts. Record the RAM map, console name, initial instruction count to shell if exposed, and elapsed time. Run the existing Rust tests before changing the machine.
3. Resolve the AOSP tag into a pinned manifest. Use an isolated Linux x86-64 build environment with era-compatible host tools. Record the image digest, JDK, make, Python, compiler and 32-bit host dependencies actually used. On Apple Silicon, an x86-64 Linux builder is a practical fallback. Start with native modules so a Java build issue need not block M1.
4. Add the proposed product under `device/lodolite/brix/`. Start from the tag’s generic ARM product. Remove Goldfish-specific dependencies, partition assumptions and phone services. Save patches separately from upstream checkouts.
5. Provide scripted clean builds and a manifest of every output. Record any source mirror, host-tool patch or non-reproducible byte difference. Check licenses before redistributing guest images or toolchains.

Stock smoke test from the [rbrix instructions](https://github.com/jpeckenpaugh/ldlt-arm/tree/main/crates/rbrix), run from a checkout with the referenced assets available.

```sh
cargo test --workspace
cargo run --release -p rbrix -- --boot \
  --image build/linux-3.19/Image-3.19.8 \
  --dtb build/linux-3.19/vexpress-brix-3.19.dtb \
  --initramfs build/linux-3.19/initramfs-3.19.8.cpio.gz \
  --initramfs-base 0x00800000
```

The example address belongs to the stock image. Recalculate placement before loading a larger archive. Check kernel, DTB, compressed archive, reserved regions and peak unpacked memory. Confirm the runner accepts the new layout on both hosts.

### M1 — Prove Bionic under guest Linux

Build a static ARM executable against the pinned Gingerbread Bionic. Print a marker, PID and a computed value, then exit successfully. Add it to the known-good Linux ramdisk and launch it from the existing shell. This isolates the C library and CPU before changing PID 1.

```c
#include <stdio.h>
#include <unistd.h>
int main(void) {
    printf("BRIX_BIONIC_OK pid=%ld value=%d\n", (long)getpid(), 6 * 7);
    return 0;
}
```

- Use the tree’s ARM-mode module settings and soft-float toolchain options. Inspect the final linked ELF with readelf and objdump, including startup objects, veneers and handwritten assembly. A compiler flag on one file cannot guarantee an A32-only process.
- Confirm the static probe has no dynamic interpreter. Then build a dynamic probe using Gingerbread’s own `/system/bin/linker` and the exact shared library closure. Verify TLS, allocation and a simple thread or futex operation separately.
- On failure, save PC, instruction bytes, CPSR/T bit, registers, fault address, binary hash and symbolized location. Prefer a source rebuild when feasible. Add CPU functionality only with a small independent regression fixture.

**Pass** — Both probes execute under the Linux kernel on both hosts. The bare-metal ELF runner cannot establish this result.

### M2 — Make Android init own the boot

Package the real Gingerbread init binary as executable `/init`. Use a minimal board-specific rc file loaded by that revision. Check its parser, device-manager startup and console rules directly in the pinned source. Keep Android’s expected paths and shell environment.

| Guest path | Purpose |
|---|---|
| /init, /init.rc | Android PID 1 and minimal actions |
| /dev, /proc, /sys | Early device nodes and kernel interfaces. Verify who mounts each filesystem. |
| /dev/console, /dev/ttyAMA0 | Console and PL011 serial line. Verify access after init mounts /dev. |
| /system/bin | Linker, Android shell, toolbox, required applet links and test helpers |
| /system/lib | Only the resolved dependencies for this stage |
| /data, /cache | Writable scratch directories with suitable owners and permissions |

Remove stock NAND and YAFFS mount actions that would hide the packaged tree. Keep only the required early actions and one serial service. Verify that logging reaches the UART, since early init may redirect output to the kernel log. Use a one-shot helper launched by init to emit `BRIX_INIT_OK`. Verify PID 1 through procfs. Keep a separate rescue image for debugging.

**Pass** — The actual Android init remains alive, parses the intended rc file and starts the helper without a restart loop.

### M3 — Interactive Android serial shell

Start the AOSP shell as a console service attached to the PL011. Supply toolbox applet links or invoke toolbox explicitly. Ensure shell input, output and error are connected. Restrict the debug console to this isolated guest.

Drive a serial harness with a fresh challenge on each run. Example commands, subject to the installed applets.

```sh
/system/bin/toolbox cat /proc/1/status
/system/bin/toolbox cat /proc/version
echo brix-4711 > /data/brix-test
/system/bin/toolbox cat /data/brix-test
echo BRIX_SHELL_OK
```

**Release gate**

- Verify PID 1’s executable and the shell’s executable using procfs and the guest artifact manifest. Confirm the returned challenge on its own output line so terminal echo cannot pass the test.
- Run twice from cold boot per host. Match artifact hashes and normalized markers. Record any variation in timestamps, process IDs and scheduling. Do not infer complete machine determinism from equivalent shell output.
- Fail clearly on a panic, unsupported CPU trap, restart loop, missing marker or timeout. Save the last serial output and machine state. Calibrate timeouts from baseline measurements.
- Deliver a one-command native replay, browser instructions, both transcripts and the guest build manifest. Label this milestone **Gingerbread userspace shell**. Binder, Dalvik, graphics and the launcher remain separate demonstrations.

## Workstream B · Android services

| Stage | Smallest useful test | Evidence |
|---|---|---|
| M4 · IPC | Enable the appropriate Binder driver, start servicemanager and exchange a payload between two guest processes. | A registered name resolves and the client receives the expected reply. |
| M5 · Dalvik | Run a small DEX program through dalvikvm in interpreter mode. | Known output, clean exit and a second run after reboot. |
| M6 · Framework | Bring up Zygote and System Server with dependencies enabled incrementally. | Stable processes and selected services answering requests. Record any display dependency. |
| M7 · Display | Bring up gralloc, framebuffer presentation and SurfaceFlinger. | A captured frame attributable to a real guest surface. An animation is optional. |
| M8 · Interaction | Launch the home screen and inject touch down, move and up. | A repeatable visible state change, with coordinates and event timing recorded. |
| M9 · Application | Install and launch a small original APK built for this platform. | Exercise a control, verify the rendered result and repeat after reset. |

M5 can proceed independently of full framework bring-up. Start the display probe before M6 if a service waits on SurfaceFlinger. A boot animation does not prove that System Server or the launcher is healthy.

For each service, check the actual kernel config, device node, permissions and a real operation. Audit Binder protocol version and 32-bit structure layout, ashmem mappings, Android logger devices, alarm and power interfaces, shared memory, futexes and any driver-specific ioctls. Classify each as required now, deferred or intentionally omitted. If a kernel interface differs, compare the guest headers and driver before choosing a backport or a narrow compatibility patch. Document every stub and keep unsupported operations visible.

## Workstream C · Graphics without blocking the shell

The guest should see a display even if GPU acceleration is disabled. Keep the Rust GPU beside the emulated CPU so accelerated work executes directly in native Rust or Wasm. Separate the cost of producing a surface from the cost of displaying it.

### G0 — Establish a reference framebuffer

1. Choose a simple guest-visible linear framebuffer backed by a reserved region. Verify whether the pinned kernel can use its generic framebuffer support with the board DTB. Otherwise implement the smallest fbdev driver needed. Expose geometry, pixel format, stride and a safe presentation boundary.
2. Before Android integration, draw color bars and corner markers from Linux. Check channel order, orientation, padding, clipping and a second frame with a small update. Verify native and browser captures against a reference pixel buffer.
3. Wire the tag’s gralloc/framebuffer HAL to this device. Audit whether software EGL and SurfaceFlinger require additional formats, page flips or double buffering. Preserve a CPU-only presentation path.
4. Sample completed frames at a target 10 Hz. Do not throttle the guest clock to 10 Hz. Preserve single-step capture and configurable replay speed.

At 320 × 480, tightly packed RGB565 takes 307,200 bytes per frame, or 300 KiB. Double buffering takes 600 KiB. Ten full frames per second move 3.072 MB/s before conversion and extra copies. RGBA8888 doubles these figures. Keep alpha-bearing layers in a suitable format until final scanout.

### G1 — Test Lodolite composition independently

Create a fixture with a wallpaper, opaque application window, translucent status bar and sliding notification shade. Include a cropped layer and a padded source stride. Replay identical inputs through a reference CPU compositor and ldlt-gles. Compare canonical RGBA pixels before RGB565 quantization. Specify premultiplication, sampling, rounding and color conversion explicitly.

The current [protocol source](https://github.com/jpeckenpaugh/ldlt-gpu/blob/main/crates/ldlt-gpu-protocol/src/lib.rs) defines CLEAR, RECT, ALPHA_RECT, SPRITE and PRESENT. Verify sprite formats, dimensions, payload limits and device behavior before assuming that a full Android surface fits. If needed, add a separately versioned buffer-import interface and preserve the frozen stream and old fixtures.

**Critical boundary** — `SYS_GPU_SUBMIT = 400` is handled by the bare-metal runner. Under Linux, an application SVC enters the guest kernel. Do not issue syscall 400 from Android and assume it reaches the host. For a first integrated prototype, consider a small MMIO device with a Linux driver and a bounded submission buffer. Validate address ranges, stride, dimensions, lengths, arithmetic overflow, ownership and completion before reading guest memory. Start synchronously. Test invalid submissions and buffer reuse on both hosts.

### G2 — Offload selected layers

Inspect Gingerbread’s exact hardware headers and SurfaceFlinger call sites. Use its hardware composer interface if the selected build exposes a usable path. Otherwise evaluate the period-specific copybit or framebuffer integration point. Do not assume modern HWC2 interfaces. Start with an opaque full-screen layer, then add clipped premultiplied-alpha overlays. Route unsupported formats and transforms to the software path while preserving layer order.

Measure three paths separately. Displaying an already-composed texture saves no guest composition work by itself.

| Path | Measurement question |
|---|---|
| Guest software composition plus direct scanout | What does a complete reference frame cost? |
| Guest software composition plus GPU presentation | How much do upload, conversion and scaling cost? |
| Guest layer submission plus Rust composition | How much guest work is avoided after transport and synchronization? |

Use the same scripted gesture, image sizes, guest-time interval and host build. Capture guest instructions per frame where available, host median and p95 frame time, bytes copied, peak memory, dropped frames and image differences. Compare native and Wasm separately. Retain acceleration only where the measurements justify it.

### G3 — Optional GLES compatibility

Trace calls from a real workload before designing EGL or GLES libraries. Map only exercised legacy fixed-function operations to tested Rust pipelines. Treat context lifetime, buffer allocation, swap semantics, synchronization and API error behavior as independent requirements. Leave full API conformance outside this project.

## Ownership and deliverables

Proposed integration repository — `jpeckenpaugh/ldlt-android`. Keep guest-specific changes here. Contribute reusable CPU, device and runner changes to ldlt-arm and reusable renderer or protocol changes to ldlt-gpu. Pin dependencies and avoid long-lived emulator forks.

| Proposed path | Contents |
|---|---|
| aosp/ and device/lodolite/brix/ | Locked manifest, patch series, product makefiles, rc files and HAL sources |
| kernel/ | Config fragments, board description and narrowly scoped driver patches |
| build/ | Container recipe, toolchain lock, ramdisk packer and artifact checksums |
| fixtures/ and tests/ | Bionic probes, Binder pair, DEX, graphics fixtures and serial harness |
| web/ | Guest asset selection and browser acceptance harness using the shared runner |
| docs/ | Clean build instructions, evidence by milestone, compatibility matrix and known omissions |

Keep historical Android offline by default. Use synthetic data and disposable storage. Omit radio, networking, Google services, audio, sensors, camera, persistent user data, multicore support and production deployment from the first release. Do not expose host directories by default.

**First agent assignment** — Complete M0 and M1. Report the pinned revisions, exact build and run commands, boot asset layout, ELF audit and serial evidence. If the probe fails, supply the smallest failing binary and first actionable trace. Continue to M2 and M3 once both probes pass. No graphics dependency belongs on this critical path.

## Engineering references

- [ldlt-arm workspace](https://github.com/jpeckenpaugh/ldlt-arm) · [CPU limitations](https://github.com/jpeckenpaugh/ldlt-arm/tree/main/crates/ldlt-arm-core) · [shared Linux runner](https://github.com/jpeckenpaugh/ldlt-arm/tree/main/crates/ldlt-arm-linux) · [live Brix console](https://arm.lodolite.studio/)
- [ldlt-gpu workspace](https://github.com/jpeckenpaugh/ldlt-gpu) · [renderer capability profile](https://github.com/jpeckenpaugh/ldlt-gpu/tree/main/crates/ldlt-gles) · [GPU protocol](https://github.com/jpeckenpaugh/ldlt-gpu/tree/main/crates/ldlt-gpu-protocol)
- [AOSP release identifiers](https://source.android.com/docs/setup/reference/build-numbers) · [Gingerbread manifest](https://android.googlesource.com/platform/manifest/+/refs/tags/android-2.3.7_r1/default.xml) · [system/core](https://android.googlesource.com/platform/system/core/+/refs/tags/android-2.3.7_r1/) · [Bionic](https://android.googlesource.com/platform/bionic/+/refs/tags/android-2.3.7_r1/)
- [Gingerbread hardware headers](https://android.googlesource.com/platform/hardware/libhardware/+/refs/tags/android-2.3.7_r1/include/hardware/) · [frameworks/base](https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-2.3.7_r1/) · [Binder kernel version history](https://cateee.net/lkddb/web-lkddb/ANDROID_BINDER_IPC.html)

Use the checked-out Gingerbread sources as the authority for historical interfaces. These references are starting points for the build investigation. No Android boot or performance result is claimed.
