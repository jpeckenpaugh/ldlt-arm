#!/usr/bin/env node
// Headless gate for browser→guest file uploads.
//
// Boots a kernel, seeds the share (share.bin if present, otherwise the demo
// files), calls the wasm `share_add_file` ABI, then checks that the guest
// can read/run the file through the virtio-9P mount at /mnt/share.
//
//   node scripts/linux-upload-check.mjs --kernel 6.19
//   node scripts/linux-upload-check.mjs --kernel 6.19 \
//     --binary /path/to/static/bash --name bash
//
// Text mode writes bin/<name> (default upload.txt) and runs
// `cat /mnt/share/bin/<name>`. Binary mode writes bin/<name> with mode 0755
// and runs `<path> --version` unless --command/--expect are provided.

import { existsSync, readFileSync } from "node:fs";
import { gunzipSync } from "node:zlib";
import { basename, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULTS = {
  dir: resolve(ROOT, "web/linux"),
  kernel: "6.19",
  chunks: 4000,
  chunk: 500_000,
  ram: null,
  mhz: 1,
  dest: "bin",
  name: null,
  text: "upload-marker-42\n",
  binary: null,
  command: null,
  expect: null,
  afterBoot: false,
};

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
      case "--dest":
        opts.dest = argv[++i];
        break;
      case "--name":
        opts.name = argv[++i];
        break;
      case "--text":
        opts.text = `${argv[++i]}\n`;
        break;
      case "--binary":
        opts.binary = resolve(argv[++i]);
        break;
      case "--command":
        opts.command = argv[++i];
        break;
      case "--expect":
        opts.expect = argv[++i];
        break;
      case "--after-boot":
        opts.afterBoot = true;
        break;
      case "-h":
      case "--help":
        console.log(
          "usage: node scripts/linux-upload-check.mjs [--kernel 2.6|3.19|4.19|5.15|6.19] " +
            "[--dir DIR] [--name NAME] [--text TEXT] [--dest DIR] [--after-boot] " +
            "[--binary PATH [--command CMD] [--expect REGEX]]",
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
  if (opts.dest.startsWith("/") || opts.dest.split("/").includes("..")) {
    console.error("--dest must be a relative path without ..");
    process.exit(2);
  }
  if (opts.binary && !existsSync(opts.binary)) {
    console.error(`--binary not found: ${opts.binary}`);
    process.exit(2);
  }
  if (!opts.binary && !opts.name) opts.name = "upload.txt";
  if (opts.binary && !opts.name) opts.name = basename(opts.binary);
  return opts;
}

function patchDtbRam(bytes, mb) {
  const prefix = [0x6d, 0x65, 0x6d, 0x3d];
  for (let i = 0; i + 8 <= bytes.length; i += 1) {
    if (prefix.some((b, j) => bytes[i + j] !== b)) continue;
    if (bytes[i + 4] < 0x30 || bytes[i + 4] > 0x39) continue;
    if (bytes[i + 5] < 0x30 || bytes[i + 5] > 0x39) continue;
    if (bytes[i + 6] < 0x30 || bytes[i + 6] > 0x39) continue;
    if (bytes[i + 7] !== 0x4d) continue;
    const digits = String(mb).padStart(3, "0");
    bytes[i + 4] = digits.charCodeAt(0);
    bytes[i + 5] = digits.charCodeAt(1);
    bytes[i + 6] = digits.charCodeAt(2);
    return bytes;
  }
  throw new Error("DTB bootargs have no mem=NNNM tier");
}

const decoder = new TextDecoder("utf-8", { fatal: false });
const encoder = new TextEncoder();

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const kernel = KERNELS[opts.kernel];
  const off = (name) => resolve(opts.dir, name);

  const dest =
    !opts.dest || opts.dest === "." ? "" : opts.dest.replace(/\/+$/, "") + "/";
  const uploadPath = `${dest}${opts.name}`;
  const uploadBytes = opts.binary
    ? new Uint8Array(readFileSync(opts.binary))
    : encoder.encode(opts.text);
  const command = opts.command
    ? opts.command
    : opts.binary
      ? `/mnt/share/${uploadPath} --version`
      : `cat /mnt/share/${uploadPath}`;
  const expected = opts.expect
    ? new RegExp(opts.expect)
    : opts.binary
      ? /GNU bash, version \d/
      : new RegExp(opts.text.trim().replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));

  console.log(
    `kernel: Linux ${kernel.label} · upload /mnt/share/${uploadPath} (${uploadBytes.length} bytes, mode 0755)`,
  );

  const wasmBytes = readFileSync(off("linux-machine.wasm"));
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  const w = instance.exports;

  if (typeof w.share_add_file !== "function") {
    throw new Error("wasm module has no share_add_file export; rebuild with sh web/linux/build.sh");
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

  if (kernel.mode === "atags" && opts.ram) {
    if (typeof w.linux_set_ram_mb !== "function") throw new Error("wasm has no linux_set_ram_mb");
    const rc = w.linux_set_ram_mb(opts.ram);
    if (rc !== 0) throw new Error(`linux_set_ram_mb(${opts.ram}) returned ${rc}`);
  }

  const mem = () => new Uint8Array(w.memory.buffer);
  const screen = () => {
    const n = w.term_text(w.scratch_cap());
    return decoder.decode(new Uint8Array(w.memory.buffer, w.scratch_ptr(), n));
  };
  const send = (text) => {
    const bytes = encoder.encode(text);
    if (bytes.length > w.scratch_cap()) throw new Error("input too long");
    new Uint8Array(w.memory.buffer, w.scratch_ptr(), bytes.length).set(bytes);
    w.term_input(bytes.length);
  };

  for (const asset of kernel.assets) {
    let bytes = readFileSync(off(asset.file));
    if (asset.gunzip) bytes = gunzipSync(bytes);
    if (asset.kind === 0 && opts.ram) bytes = patchDtbRam(bytes, opts.ram);
    if (bytes.length > w.linux_asset_cap()) {
      throw new Error(`${asset.label} does not fit the staging buffer`);
    }
    mem().set(bytes, w.linux_asset_ptr());
    const load = kernel.mode === "atags" ? w.linux_load_atags : w.linux_load;
    if (typeof load !== "function") throw new Error("wasm has no ATAGS boot ABI");
    const rc = load(asset.kind, bytes.length);
    if (rc !== 0) throw new Error(`${asset.label}: linux_load returned ${rc}`);
  }

  const sharePath = off("share.bin");
  if (existsSync(sharePath) && typeof w.linux_share_cap === "function") {
    const bytes = readFileSync(sharePath);
    if (bytes.length > w.linux_share_cap()) {
      throw new Error(`share.bin is ${bytes.length} bytes (cap ${w.linux_share_cap()})`);
    }
    mem().set(bytes, w.linux_share_ptr());
    const rc = w.linux_share_load(bytes.length);
    if (rc !== 0) throw new Error(`linux_share_load returned ${rc}`);
    console.log(`share: seeded ${bytes.length} bytes from ${sharePath}`);
  }

  // Upload to the live MemFs. By default this happens before boot, which also
  // proves the tree survives linux_boot; --after-boot exercises live mutation.
  const upload = () => {
    if (uploadBytes.length > w.linux_asset_cap()) {
      throw new Error(`upload is ${uploadBytes.length} bytes (cap ${w.linux_asset_cap()})`);
    }
    const pathBytes = encoder.encode(uploadPath);
    if (pathBytes.length > w.scratch_cap()) throw new Error("upload path too long");
    mem().set(pathBytes, w.scratch_ptr());
    mem().set(uploadBytes, w.linux_asset_ptr());
    const addRc = w.share_add_file(pathBytes.length, 0o755, uploadBytes.length);
    if (addRc !== 0) throw new Error(`share_add_file returned ${addRc}`);
    const count = typeof w.share_count === "function" ? w.share_count() : null;
    console.log(
      `upload: added /mnt/share/${uploadPath} ${opts.afterBoot ? "after boot" : "before boot"}` +
        (count === null ? "" : ` (share now has ${count} file(s))`),
    );
  };

  if (!opts.afterBoot) upload();

  const bootRc = kernel.mode === "atags" ? w.linux_boot_atags() : w.linux_boot();
  if (bootRc !== 0) throw new Error("linux boot failed");

  const started = Date.now();
  let text = "";
  let chunks = 0;
  let sawPrompt = false;
  for (; chunks < opts.chunks; chunks += 1) {
    const status = w.linux_run(opts.chunk);
    if (status === 3) {
      throw new Error(`guest fault ${w.linux_fault()} at pc 0x${w.linux_pc().toString(16)}`);
    }
    if (chunks % 2 === 0) {
      text = screen();
      if (text.includes("~ #")) {
        sawPrompt = true;
        break;
      }
    }
  }
  w.linux_run(opts.chunk);
  text = screen();

  const bootMs = Date.now() - started;
  if (!sawPrompt) {
    console.error("did not reach the shell prompt. last screen:\n" + text);
    process.exit(1);
  }
  console.log(
    `reached shell in ${(bootMs / 1000).toFixed(1)}s (${(w.linux_steps() / 1e6).toFixed(1)}M steps)`,
  );

  if (opts.afterBoot) upload();

  send(`${command}\r`);
  let found = false;
  for (let i = 0; i < 60; i += 1) {
    w.linux_run(opts.chunk);
    text = screen();
    if (expected.test(text)) {
      found = true;
      break;
    }
  }

  if (!found) {
    console.error(`missing ${expected} after ${JSON.stringify(command)}\n` + text);
    process.exit(1);
  }

  console.log(`ok: ${expected}`);
  console.log("--- screen ---");
  console.log(text.trimEnd());
}

main().catch((error) => {
  console.error(error.stack || String(error));
  process.exit(1);
});
