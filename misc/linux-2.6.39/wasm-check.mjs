// Minimal Node harness for the arm-linux-wasm ATAGS ABI.
//
//   node misc/linux-2.6.39/wasm-check.mjs
//
// Instantiates rust/arm-linux-wasm (no imports), loads the 2.6.39.4 Image
// and initramfs through `linux_load_atags`, boots with `linux_boot_atags`
// (no DTB), and waits for the BusyBox prompt in the terminal text.  This is
// a self-check of the wasm ABI; the browser page is wired separately.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const wasmPath = path.join(
  root,
  "rust/arm-linux-wasm/target/wasm32-unknown-unknown/release/arm_linux_wasm.wasm",
);
const build = path.join(root, "build/linux-2.6.39");

const { instance } = await WebAssembly.instantiate(
  fs.readFileSync(wasmPath),
  {},
);
const ex = instance.exports;
const mem = ex.memory;

function bytes(ptr, len) {
  return new Uint8Array(mem.buffer, ptr, len);
}

function load(kind, file) {
  const data = fs.readFileSync(file);
  if (data.length > ex.linux_asset_cap()) throw new Error(`${file} too large`);
  bytes(ex.linux_asset_ptr(), data.length).set(data);
  const rc = ex.linux_load_atags(kind, data.length);
  if (rc !== 0) throw new Error(`linux_load_atags(${kind}) -> ${rc}`);
  return data.length;
}

function terminalText() {
  const cap = ex.scratch_cap();
  const n = ex.term_text(cap);
  return Buffer.from(bytes(ex.scratch_ptr(), n)).toString("utf8");
}

function type(text) {
  const data = Buffer.from(text, "utf8");
  bytes(ex.scratch_ptr(), data.length).set(data);
  ex.term_input(data.length);
}

const imageLen = load(1, path.join(build, "Image-2.6.39.4"));
if (ex.linux_set_initramfs_base(0x01000000) !== 0) throw new Error("initrd base");
const initrdLen = load(2, path.join(build, "initramfs-2.6.39.4.cpio.gz"));
console.log(`image ${imageLen} bytes, initramfs ${initrdLen} bytes`);

if (ex.linux_boot_atags() !== 0) throw new Error("linux_boot_atags failed");

let typed = false;
let text = "";
const deadline = 120_000_000;
for (let steps = 0; steps < deadline; ) {
  const status = ex.linux_run(5_000_000);
  steps += 5_000_000;
  if (status !== 0) {
    console.error("guest fault", ex.linux_fault(), "pc", ex.linux_pc().toString(16));
    console.error(terminalText());
    process.exit(1);
  }
  text = terminalText();
  if (!typed && text.includes("~ #")) {
    // The wasm console injects `stty echo` on the first prompt; wait one
    // chunk, then run the acceptance command.
    type("busybox 2>&1 | head -n 1\r");
    typed = true;
  }
  if (typed && text.includes("BusyBox v1.38.0")) break;
  if (typed && steps > 60_000_000) break;
}

if (!text.includes("~ #")) {
  console.error("FAIL: no ~ # prompt");
  console.error(text);
  process.exit(1);
}
if (!text.includes("BusyBox v1.38.0")) {
  console.error("FAIL: busybox did not run");
  console.error(text);
  process.exit(1);
}
console.log(`PASS: wasm ATAGS boot, steps=${ex.linux_steps()}`);
