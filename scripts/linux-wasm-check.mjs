#!/usr/bin/env node
// Headless gate for the wasm32 Linux boot: load the selected kernel's blobs
// (--kernel 2.6|3.19|4.19|5.15|6.19) for the `brix` build (Brix Desktop +
// Lodolite System Manager), the `generic` build (BusyBox shell only, no
// Brix/Manager auto-start), or (on 3.19 only) the `alpine` build (Alpine rootfs
// with apk). Drive to the expected console, switch to the shell with lowercase
// `s` when needed, then run a couple of commands. If DIR/share.bin exists it is
// loaded as the read-only /mnt/share tree; otherwise the built-in DemoFs
// (README + hello.txt) is used.
//   node scripts/linux-wasm-check.mjs [--dir DIR] [--variant brix|generic|alpine]
//        [--kernel 2.6|3.19|4.19|5.15|6.19]
//
// Exits 0 only if the expected console appears, the guest answers the
// variant's shell smoke checks correctly, and (for brix) the manager stats are
// shown.

import { existsSync, readFileSync } from "node:fs";
import { gunzipSync } from "node:zlib";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULTS = {
  dir: resolve(ROOT, "web/linux"),
  variant: "brix",
  kernel: "3.19",
  chunks: 2400,
  chunk: 500_000,
  ram: null,
  mhz: 1,
};

// Kernel asset sets. `base` is the initramfs load address (hex) the wasm
// module must be told about before `linux_load`.
const KERNELS = {
  "2.6": {
    label: "2.6.39.4",
    base: "0x01000000",
    mode: "atags",
    assets: [
      { file: "Image-2.6.39.4.gz", kind: 1, label: "kernel", gunzip: true },
      { file: "initramfs-2.6.39.4.cpio.gz", kind: 2, label: "initramfs" },
    ],
  },
  "3.19": {
    label: "3.19.8",
    base: "0x00800000",
    alpineInitramfs: "initramfs-3.19.8-alpine.cpio.gz",
    assets: [
      { file: "vexpress-brix-3.19.dtb", kind: 0, label: "dtb" },
      { file: "Image-3.19.8.gz", kind: 1, label: "kernel", gunzip: true },
      { file: "initramfs-3.19.8.cpio.gz", kind: 2, label: "initramfs" },
    ],
  },
  "4.19": {
    label: "4.19.325",
    base: "0x01000000",
    assets: [
      { file: "vexpress-brix-4.19.dtb", kind: 0, label: "dtb" },
      { file: "Image-4.19.325.gz", kind: 1, label: "kernel", gunzip: true },
      { file: "initramfs-4.19.325.cpio.gz", kind: 2, label: "initramfs" },
    ],
  },
  "5.15": {
    label: "5.15.227",
    base: "0x01000000",
    assets: [
      { file: "vexpress-brix-5.15.dtb", kind: 0, label: "dtb" },
      { file: "Image-5.15.227.gz", kind: 1, label: "kernel", gunzip: true },
      { file: "initramfs-5.15.227.cpio.gz", kind: 2, label: "initramfs" },
    ],
  },
  "6.19": {
    label: "6.19.14",
    base: "0x01000000",
    assets: [
      { file: "vexpress-brix-6.19.dtb", kind: 0, label: "dtb" },
      { file: "Image-6.19.14.gz", kind: 1, label: "kernel", gunzip: true },
      { file: "initramfs-6.19.14.cpio.gz", kind: 2, label: "initramfs" },
    ],
  },
};

function parseArgs(argv) {
  const opts = { ...DEFAULTS };
  for (let i = 0; i < argv.length; i += 1) {
    switch (argv[i]) {
      case "--dir":
        opts.dir = resolve(argv[++i]);
        break;
      case "--variant":
        opts.variant = argv[++i];
        break;
      case "--kernel":
        opts.kernel = argv[++i];
        break;
      case "--chunks":
        opts.chunks = Number(argv[++i]);
        break;
      case "--chunk":
        opts.chunk = Number(argv[++i]);
        break;
      case "--ram":
        opts.ram = Number(argv[++i]);
        break;
      case "--mhz":
        opts.mhz = Number(argv[++i]);
        break;
      case "-h":
      case "--help":
        console.log(
          "usage: node scripts/linux-wasm-check.mjs [--dir DIR] [--variant brix|generic|alpine] [--kernel 2.6|3.19|4.19|5.15|6.19] [--ram MB] [--mhz N]",
        );
        process.exit(0);
        break;
      default:
        console.error(`unknown argument: ${argv[i]}`);
        process.exit(2);
    }
  }
  if (!KERNELS[opts.kernel]) {
    console.error(`unknown kernel: ${opts.kernel} (expected 2.6, 3.19, 4.19, 5.15, or 6.19)`);
    process.exit(2);
  }
  if (opts.variant !== "brix" && opts.variant !== "generic" && opts.variant !== "alpine") {
    console.error(`unknown variant: ${opts.variant} (expected brix, generic, or alpine)`);
    process.exit(2);
  }
  if (opts.variant === "alpine" && !KERNELS[opts.kernel].alpineInitramfs) {
    console.error(
      `variant alpine is only supported for kernel 3.19 (requested kernel ${opts.kernel})`,
    );
    process.exit(2);
  }
  return opts;
}

const decoder = new TextDecoder("utf-8", { fatal: false });

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const kernel = KERNELS[opts.kernel];
  const off = (name) => resolve(opts.dir, name);

  console.log(
    `kernel: Linux ${kernel.label} (${opts.variant} initramfs, base ${kernel.base})` +
      (opts.ram ? ` ram=${opts.ram}M` : "") +
      ` clock=${opts.mhz}MHz`,
  );

  const wasmBytes = readFileSync(off("linux-machine.wasm"));
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  const w = instance.exports;

  // Set RAM before any other export that lazily constructs the wasm Runner so
  // the dynamic allocator grows memory for the requested tier.
  if (opts.ram) {
    if (typeof w.linux_set_ram_mb !== "function") throw new Error("wasm has no linux_set_ram_mb");
    const rc = w.linux_set_ram_mb(opts.ram);
    if (rc !== 0) throw new Error(`linux_set_ram_mb(${opts.ram}) returned ${rc}`);
  }

  if (typeof w.linux_set_initramfs_base === "function") {
    const rc = w.linux_set_initramfs_base(Number(kernel.base));
    if (rc !== 0) throw new Error(`linux_set_initramfs_base(${kernel.base}) returned ${rc}`);
  } else if (kernel.base !== "0x00800000") {
    throw new Error("wasm module has no linux_set_initramfs_base export");
  }

  const ns = Math.round(1000 / opts.mhz);
  if (typeof w.linux_set_time_scale !== "function") {
    throw new Error("wasm module has no linux_set_time_scale export");
  }
  const clockRc = w.linux_set_time_scale(ns);
  if (clockRc !== 0) throw new Error(`linux_set_time_scale(${ns}) returned ${clockRc}`);

  const mem = () => new Uint8Array(w.memory.buffer);
  const screen = () => {
    const n = w.term_text(w.scratch_cap());
    return decoder.decode(new Uint8Array(w.memory.buffer, w.scratch_ptr(), n));
  };
  const send = (text) => {
    const bytes = new TextEncoder().encode(text);
    if (bytes.length > w.scratch_cap()) throw new Error("input too long");
    new Uint8Array(w.memory.buffer, w.scratch_ptr(), bytes.length).set(bytes);
    w.term_input(bytes.length);
  };

  for (const asset of kernel.assets) {
    let file = asset.file;
    if (asset.kind === 2 && opts.variant === "generic") {
      file = asset.file.replace(/\.cpio\.gz$/, "-generic.cpio.gz");
    } else if (asset.kind === 2 && opts.variant === "alpine") {
      file = kernel.alpineInitramfs;
    }
    let bytes = readFileSync(off(file));
    if (asset.gunzip) bytes = gunzipSync(bytes);
    if (bytes.length > w.linux_asset_cap()) {
      throw new Error(`${asset.label} does not fit the staging buffer`);
    }
    mem().set(bytes, w.linux_asset_ptr());
    const load = kernel.mode === "atags" ? w.linux_load_atags : w.linux_load;
    if (typeof load !== "function") throw new Error("wasm has no ATAGS boot ABI");
    const rc = load(asset.kind, bytes.length);
    if (rc !== 0) throw new Error(`${asset.label}: linux_load returned ${rc}`);
  }

  let shareLoaded = false;
  const sharePath = off("share.bin");
  if (existsSync(sharePath) && typeof w.linux_share_cap === "function") {
    const bytes = readFileSync(sharePath);
    if (bytes.length > w.linux_share_cap()) {
      throw new Error(`share.bin is ${bytes.length} bytes (cap ${w.linux_share_cap()})`);
    }
    mem().set(bytes, w.linux_share_ptr());
    const rc = w.linux_share_load(bytes.length);
    if (rc !== 0) throw new Error(`linux_share_load returned ${rc}`);
    shareLoaded = true;
    console.log(`share: loaded ${bytes.length} bytes from ${sharePath}`);
  }

  const bootRc = kernel.mode === "atags" ? w.linux_boot_atags() : w.linux_boot();
  if (bootRc !== 0) throw new Error("linux boot failed");

  const runSlice = () => {
    if (typeof w.linux_brix_host_time_ms === "function") {
      w.linux_brix_host_time_ms(Math.floor(performance.now()) >>> 0);
    }
    return w.linux_run(opts.chunk);
  };
  const sawManager = (screenText) => screenText.includes("Lodolite System Manager");
  const sawPrompt = (screenText) => screenText.includes("~ #");

  const started = Date.now();
  let text = "";
  let chunks = 0;
  let sawReady = false;
  for (; chunks < opts.chunks; chunks += 1) {
    const status = runSlice();
    if (status === 3) {
      throw new Error(`guest fault ${w.linux_fault()} at pc 0x${w.linux_pc().toString(16)}`);
    }
    if (chunks % 2 === 0) {
      text = screen();
      if (sawManager(text) || sawPrompt(text)) {
        sawReady = true;
        break;
      }
    }
  }
  // One more slice so the auto-`stty echo` injection lands.
  runSlice();
  text = screen();

  const bootMs = Date.now() - started;
  const steps = w.linux_steps();
  const mips = steps / 1e6 / (bootMs / 1000);

  if (!sawReady) {
    console.error("did not reach the guest console. last screen:\n" + text);
    process.exit(1);
  }
  if (opts.variant === "brix" && !sawManager(text)) {
    console.error("brix variant did not show the Lodolite System Manager:\n" + text);
    process.exit(1);
  }
  if (opts.variant === "generic" && (sawManager(text) || !sawPrompt(text))) {
    console.error("generic variant should boot straight to the BusyBox shell:\n" + text);
    process.exit(1);
  }
  if (opts.variant === "alpine" && (sawManager(text) || !sawPrompt(text))) {
    console.error("alpine variant should boot straight to the Alpine shell (~ #):\n" + text);
    process.exit(1);
  }
  console.log(
    `reached ${sawManager(text) ? "system manager" : "shell"}: ` +
      `${(steps / 1e6).toFixed(1)}M steps in ${(bootMs / 1000).toFixed(1)}s ` +
      `(${mips.toFixed(1)}M steps/s)`,
  );

  if (opts.variant === "brix") {
    for (const want of [/Lodolite System Manager/, /Framebuffer Desktop App/, /FB\s+800x600 RGBA8888/]) {
      if (!want.test(text)) {
        console.error(`missing ${want} on the system manager screen:\n` + text);
        process.exit(1);
      }
    }
    console.log("ok: Lodolite System Manager stats");
    // Direct keys are case-insensitive; use lowercase to cover that path too.
    send("s");
    let shellReady = false;
    for (let i = 0; i < 400; i += 1) {
      const status = runSlice();
      if (status === 3) {
        throw new Error(`guest fault ${w.linux_fault()} at pc 0x${w.linux_pc().toString(16)}`);
      }
      if (i % 2 === 0) {
        text = screen();
        if (sawPrompt(text)) {
          shellReady = true;
          break;
        }
      }
    }
    if (!shellReady) {
      console.error("did not reach the shell prompt after pressing S:\n" + text);
      process.exit(1);
    }
  }

  const expectations =
    opts.variant === "alpine"
      ? [
          {
            input: "printf 'ALPINE_RELEASE='; cat /etc/alpine-release\r",
            want: /ALPINE_RELEASE=\d+\.\d+/,
          },
          { input: "apk --version\r", want: /apk-tools \d/ },
          { input: "echo ALPINE_WASM_OK\r", want: /ALPINE_WASM_OK/ },
        ]
      : kernel.mode === "atags"
        ? [
            { input: "busybox 2>&1 | head -n 1\r", want: /BusyBox v1\.38\.0/ },
            { input: "echo MATH=$((2+3*4))\r", want: /MATH=14/ },
            { input: "busybox --list | wc -l\r", want: /133/ },
            ...(shareLoaded
              ? [
                  { input: "ls /mnt/share\r", want: /mcroot/ },
                  { input: "ls /mnt/share/mcroot/usr/bin/mc\r", want: /usr\/bin\/mc/ },
                  { input: "mount | grep /mnt/share\r", want: /type 9p/ },
                ]
              : []),
            ...(opts.variant === "generic"
              ? [
                  {
                    input: "test -x /usr/bin/brix && echo HAS_BRIX || echo NO_BRIX\r",
                    want: /NO_BRIX/,
                  },
                ]
              : []),
            { input: "echo 2.6-shell-ok\r", want: /2\.6-shell-ok/ },
            { input: "uname -a\r", want: /2\.6\.39\.4/ },
          ]
        : [
            { input: "busybox 2>&1 | head -n 1\r", want: /BusyBox v1\.38\.0/ },
            { input: "echo MATH=$((2+3*4))\r", want: /MATH=14/ },
            ...(shareLoaded
              ? [
                  { input: "ls /mnt/share\r", want: /mcroot/ },
                  { input: "ls /mnt/share/mcroot/usr/bin/mc\r", want: /usr\/bin\/mc/ },
                ]
              : [
                  { input: "ls /mnt/share\r", want: /hello\.txt/ },
                  {
                    input: "cat /mnt/share/hello.txt\r",
                    want: /Hello from the wasm32 host share!/,
                  },
                ]),
            ...(opts.variant === "generic"
              ? [
                  {
                    input: "test -x /usr/bin/brix && echo HAS_BRIX || echo NO_BRIX\r",
                    want: /NO_BRIX/,
                  },
                ]
              : []),
            { input: "echo RUST_WASM_OK\r", want: /RUST_WASM_OK/ },
          ];

  for (const check of expectations) {
    // Alpine's dynamically linked shell/apk need many more steps than the
    // static BusyBox rootfs to echo and run a command.
    const maxSlices = opts.variant === "alpine" ? 128 : 8;
    send(check.input);
    let matched = false;
    for (let i = 0; i < maxSlices; i += 1) {
      runSlice();
      text = screen();
      if (check.want.test(text)) {
        matched = true;
        break;
      }
    }
    if (!matched) {
      console.error(`missing ${check.want} after ${JSON.stringify(check.input)}\n` + text);
      process.exit(1);
    }
    console.log(`ok: ${check.want}`);
  }

  // With guest echo back on, the typed line should be visible too.
  if (opts.variant === "alpine") {
    if (!/echo ALPINE_WASM_OK/.test(text)) {
      console.error("guest echo did not come back:\n" + text);
      process.exit(1);
    }
  } else if (kernel.mode !== "atags" && !/echo RUST_WASM_OK/.test(text)) {
    console.error("guest echo did not come back:\n" + text);
    process.exit(1);
  }

  console.log("--- screen ---");
  console.log(text.trimEnd());
}

main().catch((error) => {
  console.error(error.stack || String(error));
  process.exit(1);
});
