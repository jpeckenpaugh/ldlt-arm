// Linux (2.6.39.4, 3.19.8, 4.19.325, 5.15.227, or 6.19.14) on Lodolite Brix
// (Rust Brix / rbrix), the Rust A32 core compiled to wasm32.
//
// The wasm module owns the whole machine (128 MiB machine, PL011, SP804, GIC) and
// the Lodolite terminal. This file only:
//   1. selects a kernel asset set from ?kernel= and the header selector,
//   2. copies the three boot blobs into the module's staging buffer,
//   3. schedules bounded `linux_run` slices,
//   4. maps browser keys to bytes and blits the framebuffer,
//   5. resizes the terminal grid (with guest stty sync) and fits the canvas.

import {
  snapshotSupported,
  tryRestoreSnapshot,
  captureSnapshot,
  clearSnapshots,
} from "./snapshot.js";

const KERNELS = {
  "2.6": {
    label: "2.6.39.4",
    image: "Image-2.6.39.4.gz",
    initramfs: "initramfs-2.6.39.4.cpio.gz",
    initramfsBase: 0x01000000,
    mode: "atags",
  },
  "3.19": {
    label: "3.19.8",
    image: "Image-3.19.8.gz",
    dtb: "vexpress-brix-3.19.dtb",
    initramfs: "initramfs-3.19.8.cpio.gz",
    initramfsBase: 0x00800000,
  },
  "4.19": {
    label: "4.19.325",
    image: "Image-4.19.325.gz",
    dtb: "vexpress-brix-4.19.dtb",
    initramfs: "initramfs-4.19.325.cpio.gz",
    initramfsBase: 0x01000000,
  },
  "5.15": {
    label: "5.15.227",
    image: "Image-5.15.227.gz",
    dtb: "vexpress-brix-5.15.dtb",
    initramfs: "initramfs-5.15.227.cpio.gz",
    initramfsBase: 0x01000000,
  },
  "6.19": {
    label: "6.19.14",
    image: "Image-6.19.14.gz",
    dtb: "vexpress-brix-6.19.dtb",
    initramfs: "initramfs-6.19.14.cpio.gz",
    initramfsBase: 0x01000000,
  },
};

const DEFAULT_KERNEL = "3.19";
const hasKernel = (key) => Object.prototype.hasOwnProperty.call(KERNELS, key);
const requestedKernel = new URLSearchParams(location.search).get("kernel");
const KERNEL_KEY = hasKernel(requestedKernel) ? requestedKernel : DEFAULT_KERNEL;
const KERNEL = KERNELS[KERNEL_KEY];

const ASSETS =
  KERNEL.mode === "atags"
    ? [
        { file: KERNEL.image, kind: 1, label: "kernel", gunzip: true },
        { file: KERNEL.initramfs, kind: 2, label: "initramfs" },
      ]
    : [
        { file: KERNEL.dtb, kind: 0, label: "DTB" },
        { file: KERNEL.image, kind: 1, label: "kernel", gunzip: true },
        { file: KERNEL.initramfs, kind: 2, label: "initramfs" },
      ];

// Cache-buster for every Linux asset. Bump with the index.html script tag when
// a kernel/initramfs/DTB/share changes; GitHub Pages serves the old copy for
// hours.
const ASSET_VERSION = "20261214b";

// Terminal viewport choices. The wasm terminal is compiled for 132x50 max.
const SIZES = {
  "80x24": { cols: 80, rows: 24, label: "80×24" },
  "100x30": { cols: 100, rows: 30, label: "100×30" },
  "132x43": { cols: 132, rows: 43, label: "132×43" },
  "60x40": { cols: 60, rows: 40, label: "60×40 portrait" },
  "80x50": { cols: 80, rows: 50, label: "80×50 portrait" },
};
const DEFAULT_SIZE = "80x24";

// Guest RAM tiers. The machine always backs 128 MiB; these cap what the guest
// kernel is told to use. 3.19/4.19 start at 64 MiB to preserve their original
// behavior; 2.6 and 5.15/6.19 start at 128 MiB.
const RAM_TIERS = {
  "2.6": [32, 64, 128],
  "3.19": [64, 128],
  "4.19": [64, 128],
  "5.15": [64, 128],
  "6.19": [64, 128],
};
const DEFAULT_RAM = { "2.6": 128, "3.19": 64, "4.19": 64, "5.15": 128, "6.19": 128 };

// Host-side execution budget. This changes wall-clock speed and UI
// responsiveness, never guest time or the guest-visible clock.
const SPEEDS = {
  responsive: { label: "Responsive", frameMs: 8, sliceMs: 5, maxSlices: 200 },
  balanced: { label: "Balanced", frameMs: 11, sliceMs: 8, maxSlices: 400 },
  turbo: { label: "Turbo", frameMs: 30, sliceMs: 16, maxSlices: 600 },
};
const DEFAULT_SPEED = "balanced";

// While the guest is still booting, ignore the Speed selector and burn a much
// larger frame budget. Once the shell prompt appears the selected Speed takes
// over again; guest time and the Clock setting are untouched.
const BOOT_TURBO = { label: "Turbo boot", frameMs: 30, sliceMs: 16, maxSlices: 1200 };
const BOOT_BLIT_MS = 250;
const BOOT_STATUS_MS = 500;
const BOOT_PROMPT_POLL_MS = 250;

// Guest time per retired instruction. 1000 ns is the historical 1 MHz
// instruction rate; this is an emulated time scale, not a CPU hardware clock.
const CLOCKS = {
  "1": { ns: 1000, label: "1 MHz" },
  "2": { ns: 500, label: "2 MHz" },
  "5": { ns: 200, label: "5 MHz" },
  "10": { ns: 100, label: "10 MHz" },
};
const DEFAULT_CLOCK = "1";

// Browser settings use `brix-linux-*`. Writes go only to the new key.
const STORAGE_PREFIX = "brix-linux-";

function storedMigrated(name, fallback) {
  try {
    const value = localStorage.getItem(`${STORAGE_PREFIX}${name}`);
    if (value !== null) return value;
  } catch {
    // Private mode / storage disabled: fall through to the default.
  }
  return fallback;
}

function storePref(name, value) {
  try {
    localStorage.setItem(`${STORAGE_PREFIX}${name}`, value);
  } catch {
    // Private mode / storage disabled: the view still works for this session.
  }
}

function stored(name, fallback) {
  try {
    const value = localStorage.getItem(`${STORAGE_PREFIX}${name}`);
    return value === null ? fallback : value;
  } catch {
    return fallback;
  }
}

const query = new URLSearchParams(location.search);
const requestedSize = query.get("size");
const savedSize = storedMigrated("size", DEFAULT_SIZE);
let sizeKey = SIZES[requestedSize]
  ? requestedSize
  : SIZES[savedSize]
    ? savedSize
    : DEFAULT_SIZE;
let fit = query.get("fit") === "1" || (query.get("fit") === null && storedMigrated("fit", "0") === "1");

const ramTiers = RAM_TIERS[KERNEL_KEY] || RAM_TIERS[DEFAULT_KERNEL];
const requestedRam = Number(query.get("ram"));
const savedRam = Number(storedMigrated("ram", "0"));
let ramMb = ramTiers.includes(requestedRam)
  ? requestedRam
  : ramTiers.includes(savedRam)
    ? savedRam
    : DEFAULT_RAM[KERNEL_KEY];

const requestedSpeed = query.get("speed");
const savedSpeed = storedMigrated("speed", DEFAULT_SPEED);
let speedKey = SPEEDS[requestedSpeed]
  ? requestedSpeed
  : SPEEDS[savedSpeed]
    ? savedSpeed
    : DEFAULT_SPEED;

// Turbo boot is on unless the user turned it off. It is a host scheduler
// preference only.
let bootTurbo = stored("boot-turbo", "1") !== "0";

const requestedClock = query.get("clock");
const savedClock = storedMigrated("clock", DEFAULT_CLOCK);
let clockKey = CLOCKS[requestedClock]
  ? requestedClock
  : CLOCKS[savedClock]
    ? savedClock
    : DEFAULT_CLOCK;

const STATUS_BUDGET = 0;
const STATUS_FAULT = 3;

const canvas = document.getElementById("screen");
const ctx = canvas.getContext("2d");
const statusEl = document.getElementById("status");
const faultEl = document.getElementById("fault");
const perfEl = document.getElementById("perf");
const hintEl = document.getElementById("hint");
const reloadButton = document.getElementById("reload");
const kernelSelect = document.getElementById("kernel");
const versionEl = document.getElementById("version");
const stage = document.getElementById("stage");
const sizeSelect = document.getElementById("size");
const ramSelect = document.getElementById("ram");
const speedSelect = document.getElementById("speed");
const clockSelect = document.getElementById("clock");
const fitToggle = document.getElementById("fit");
const terminalInput = document.getElementById("terminal-input");
const keyBar = document.getElementById("keybar");
const keysButton = document.getElementById("keys");
const bootTurboToggle = document.getElementById("boot-turbo");
const sleepButton = document.getElementById("sleep");
const snapshotButton = document.getElementById("snapshot");
const clearSnapshotButton = document.getElementById("clear-snapshot");
const uploadButton = document.getElementById("upload");
const uploadInput = document.getElementById("upload-input");
const uploadDest = document.getElementById("upload-dest");
const stagedBar = document.getElementById("staged-bar");
const stagedSelect = document.getElementById("staged-select");
const stagedInject = document.getElementById("staged-inject");
const stagedInfo = document.getElementById("staged-info");

// Reflect the selected kernel in the title, heading, and selector.
document.title = `Linux ${KERNEL.label} on Lodolite Brix (wasm32)`;
if (versionEl) versionEl.textContent = KERNEL.label;
if (kernelSelect) {
  kernelSelect.value = KERNEL_KEY;
  kernelSelect.addEventListener("change", () => {
    const key = hasKernel(kernelSelect.value) ? kernelSelect.value : DEFAULT_KERNEL;
    const url = new URL(location.href);
    if (key === DEFAULT_KERNEL) url.searchParams.delete("kernel");
    else url.searchParams.set("kernel", key);
    location.assign(url);
  });
}

if (sizeSelect) {
  sizeSelect.value = sizeKey;
  sizeSelect.addEventListener("change", () => {
    const key = SIZES[sizeSelect.value] ? sizeSelect.value : DEFAULT_SIZE;
    sizeKey = key;
    setTerminalSize(key);
    storePref("size", key);
    updateQuery();
    focusTerminal();
  });
}

if (ramSelect) {
  ramSelect.innerHTML = ramTiers
    .map((mb) => `<option value="${mb}">${mb} MiB</option>`)
    .join("");
  ramSelect.value = String(ramMb);
  ramSelect.addEventListener("change", () => {
    const next = Number(ramSelect.value);
    if (!ramTiers.includes(next)) return;
    ramMb = next;
    storePref("ram", String(ramMb));
    updateQuery();
    location.reload();
  });
}

if (speedSelect) {
  speedSelect.value = speedKey;
  speedSelect.addEventListener("change", () => {
    speedKey = SPEEDS[speedSelect.value] ? speedSelect.value : DEFAULT_SPEED;
    storePref("speed", speedKey);
    updateQuery();
    focusTerminal();
  });
}

if (clockSelect) {
  clockSelect.value = clockKey;
  clockSelect.addEventListener("change", () => {
    clockKey = CLOCKS[clockSelect.value] ? clockSelect.value : DEFAULT_CLOCK;
    storePref("clock", clockKey);
    updateQuery();
    location.reload();
  });
}

if (bootTurboToggle) {
  bootTurboToggle.checked = bootTurbo;
  bootTurboToggle.addEventListener("change", () => {
    bootTurbo = bootTurboToggle.checked;
    storePref("boot-turbo", bootTurbo ? "1" : "0");
    focusTerminal();
  });
}

if (fitToggle) {
  fitToggle.checked = fit;
  fitToggle.addEventListener("change", () => {
    fit = fitToggle.checked;
    storePref("fit", fit ? "1" : "0");
    updateQuery();
    applyFit();
    focusTerminal();
  });
}

window.addEventListener("resize", () => applyFit());

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: false });

let wasm = null;
let mem = null;
let fbW = 0;
let fbH = 0;
let image = null;

let running = false;
let booted = false;
let asleep = false;
let booting = false;
let uploading = false;
let injectingStaged = false;
let chunk = 250_000;
let lastPerfAt = 0;
let lastPerfSteps = 0;
let focused = false;

let rafPending = false;
let rafId = 0;
let idleTimer = 0;
let lastOutputAt = 0;
let lastInputAt = 0;
let lastOutputSeq = 0;
let lastBlitAt = 0;
let lastBootStatusAt = 0;
let lastPromptPollAt = 0;
let capturingSnapshot = false;
let statusHoldUntil = 0;

// When the shell is idle the guest spins in its kernel idle loop. Keep guest
// time roughly real-time (~1M steps/s) instead of pinning a core at 30M/s.
const IDLE_AFTER_MS = 2000;
const IDLE_STEP = 250_000;
const IDLE_DELAY_MS = 250;

reloadButton.addEventListener("click", () => location.reload());
if (sleepButton) sleepButton.addEventListener("click", toggleSleep);
if (snapshotButton) snapshotButton.addEventListener("click", saveSnapshot);
if (clearSnapshotButton) clearSnapshotButton.addEventListener("click", clearSavedSnapshots);

// Sleeping in a hidden tab keeps a backgrounded page from burning CPU. Coming
// back does not auto-wake: the status text asks for a click or keypress so the
// guest never resumes without a user gesture.
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden" && running && !asleep) {
    sleepNow();
  }
});

// --- Terminal focus and mobile keyboard input ------------------------------
// A canvas cannot summon a soft keyboard, so keyboard focus lives in the
// invisible #terminal-input while the canvas stays the visible terminal.
// Physical keyboards keep working because the input forwards every byte to the
// same send() path as the window fallback handler.
const mods = { ctrl: false, alt: false };
let composing = false;
let pendingComposition = null;
let lastBarPressAt = 0;

function focusTerminal() {
  wakeFromSleep();
  if (!terminalInput) {
    canvas.focus();
    return;
  }
  try {
    terminalInput.focus({ preventScroll: true });
  } catch {
    terminalInput.focus();
  }
}

function syncFocusUI() {
  focused =
    document.activeElement === terminalInput || document.activeElement === canvas;
  hintEl.classList.toggle("hidden", focused);
}

canvas.addEventListener("focus", syncFocusUI);
canvas.addEventListener("blur", syncFocusUI);
// Focus synchronously inside the gesture so iOS opens the soft keyboard.
canvas.addEventListener("pointerdown", () => focusTerminal());
canvas.addEventListener("click", () => focusTerminal());

function renderModifiers() {
  if (!keyBar) return;
  for (const name of ["ctrl", "alt"]) {
    const button = keyBar.querySelector(`button[data-sticky="${name}"]`);
    if (button) button.setAttribute("aria-pressed", String(mods[name]));
  }
}

function clearModifiers() {
  if (!mods.ctrl && !mods.alt) return;
  mods.ctrl = false;
  mods.alt = false;
  renderModifiers();
}

function prefixEsc(bytes) {
  const out = new Uint8Array(bytes.length + 1);
  out[0] = 0x1b;
  out.set(bytes, 1);
  return out;
}

function encodeKeyWithModifiers(bytes) {
  let out = bytes;
  if (mods.ctrl && out.length === 1 && out[0] >= 0x20 && out[0] <= 0x7e) {
    const code = String.fromCharCode(out[0]).toUpperCase().charCodeAt(0);
    if (code >= 0x40 && code <= 0x5f) {
      out = Uint8Array.of(code === 0x40 ? 0x00 : code - 0x40);
    }
  }
  if (mods.alt) out = prefixEsc(out);
  clearModifiers();
  return out;
}

function encodeTextWithModifiers(text) {
  let bytes = encoder.encode(text);
  if (mods.ctrl && text.length === 1) {
    const code = text.toUpperCase().charCodeAt(0);
    if (code >= 0x40 && code <= 0x5f) {
      bytes = Uint8Array.of(code === 0x40 ? 0x00 : code - 0x40);
    } else if (text === " ") {
      bytes = Uint8Array.of(0x00);
    }
  }
  if (mods.alt) bytes = prefixEsc(bytes);
  clearModifiers();
  return bytes;
}

const KEYBAR_BYTES = {
  esc: Uint8Array.of(0x1b),
  tab: Uint8Array.of(0x09),
  left: encoder.encode("\x1b[D"),
  up: encoder.encode("\x1b[A"),
  down: encoder.encode("\x1b[B"),
  right: encoder.encode("\x1b[C"),
  "ctrl-c": Uint8Array.of(0x03),
  "ctrl-d": Uint8Array.of(0x04),
  "ctrl-z": Uint8Array.of(0x1a),
};

function pasteText(text) {
  if (!running || !wasm || !text) return;
  const bytes = encoder.encode(text);
  const cap = wasm.scratch_cap();
  const trimmed = bytes.length > cap ? bytes.subarray(0, cap) : bytes;
  bytesView(wasm.scratch_ptr(), trimmed.length).set(trimmed);
  wasm.term_paste(trimmed.length);
  lastInputAt = performance.now();
  wake();
}

async function pasteFromClipboard() {
  if (!running) return;
  try {
    const text = await navigator.clipboard.readText();
    pasteText(text);
  } catch {
    // No clipboard permission: leave the field focused so the OS paste
    // affordance can be used instead.
    focusTerminal();
  }
}

function pressBarButton(button) {
  if (!running) return;
  const sticky = button.dataset.sticky;
  if (sticky) {
    mods[sticky] = !mods[sticky];
    renderModifiers();
    return;
  }
  if (button.dataset.action === "paste") {
    pasteFromClipboard();
    return;
  }
  const bytes = KEYBAR_BYTES[button.dataset.key];
  if (bytes) send(encodeKeyWithModifiers(bytes));
}

function onTerminalKeydown(event) {
  if (!running) return;
  wakeFromSleep();
  if (composing || event.isComposing) return;
  // Printable text goes through the `input` event, which also covers IME and
  // soft keyboards that report `Unidentified` in keydown.
  if (event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey) {
    return;
  }
  const bytes = keyToBytes(event);
  if (!bytes) return;
  event.preventDefault();
  send(encodeKeyWithModifiers(bytes));
}

function onTerminalBeforeInput(event) {
  if (!running) return;
  wakeFromSleep();
  if (composing || event.isComposing) return;
  if (event.inputType === "deleteContentBackward") {
    event.preventDefault();
    send(Uint8Array.of(0x7f));
    clearModifiers();
  } else if (
    event.inputType === "insertLineBreak" ||
    event.inputType === "insertParagraph"
  ) {
    event.preventDefault();
    send(encodeKeyWithModifiers(Uint8Array.of(0x0d)));
  }
}

function onTerminalInput(event) {
  if (!running) return;
  wakeFromSleep();
  if (composing || event.isComposing) return;
  if (!terminalInput) return;
  const text = event.data ?? terminalInput.value;
  terminalInput.value = "";
  if (!text) return;
  if (pendingComposition) {
    const match =
      pendingComposition.text === text &&
      performance.now() - pendingComposition.at < 500;
    pendingComposition = null;
    if (match) return; // already sent from compositionend
  }
  send(encodeTextWithModifiers(text));
}

function onCompositionStart() {
  composing = true;
}

function onCompositionEnd(event) {
  composing = false;
  if (!running) return;
  wakeFromSleep();
  if (!terminalInput) return;
  const text = event.data || terminalInput.value;
  terminalInput.value = "";
  if (!text) return;
  // Browsers differ on whether a final `input` event follows compositionend;
  // remember what we sent and swallow an identical follow-up.
  pendingComposition = { text, at: performance.now() };
  send(encodeTextWithModifiers(text));
}

if (terminalInput) {
  terminalInput.addEventListener("focus", () => {
    wakeFromSleep();
    syncFocusUI();
    try {
      stage.scrollIntoView({ block: "nearest" });
    } catch {
      // older browsers: not fatal
    }
  });
  terminalInput.addEventListener("blur", syncFocusUI);
  terminalInput.addEventListener("keydown", onTerminalKeydown);
  terminalInput.addEventListener("beforeinput", onTerminalBeforeInput);
  terminalInput.addEventListener("input", onTerminalInput);
  terminalInput.addEventListener("compositionstart", onCompositionStart);
  terminalInput.addEventListener("compositionend", onCompositionEnd);
}

// The key bar must never take focus from the hidden input: act on pointerdown
// with preventDefault, and keep a click handler for keyboard activation.
if (keyBar) {
  keyBar.addEventListener("mousedown", (event) => {
    if (event.target.closest("button")) event.preventDefault();
  });
  keyBar.addEventListener("pointerdown", (event) => {
    const button = event.target.closest("button");
    if (!button) return;
    event.preventDefault();
    wakeFromSleep();
    lastBarPressAt = performance.now();
    pressBarButton(button);
    if (document.activeElement !== terminalInput) focusTerminal();
  });
  keyBar.addEventListener("click", (event) => {
    const button = event.target.closest("button");
    if (!button) return;
    // detail === 0 means keyboard activation (Enter/Space on the button).
    if (event.detail === 0 && performance.now() - lastBarPressAt > 500) {
      pressBarButton(button);
    }
  });
  renderModifiers();
}

// Show the compact key bar on touch devices by default; desktop users can
// reveal it with the Keys button and the choice is remembered.
const coarsePointer =
  (typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches) ||
  navigator.maxTouchPoints > 0;
const savedKeys = storedMigrated("keys", null);
let keysVisible = savedKeys === null ? coarsePointer : savedKeys === "1";

function applyKeysVisibility() {
  if (keyBar) keyBar.hidden = !keysVisible;
  if (keysButton) keysButton.setAttribute("aria-pressed", String(keysVisible));
}

function toggleKeys() {
  keysVisible = !keysVisible;
  storePref("keys", keysVisible ? "1" : "0");
  applyKeysVisibility();
}

if (keysButton) {
  keysButton.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    toggleKeys();
  });
  keysButton.addEventListener("click", (event) => {
    if (event.detail === 0) toggleKeys();
  });
}
applyKeysVisibility();

function updateQuery() {
  const url = new URL(location.href);
  if (sizeKey === DEFAULT_SIZE) url.searchParams.delete("size");
  else url.searchParams.set("size", sizeKey);
  if (fit) url.searchParams.set("fit", "1");
  else url.searchParams.delete("fit");
  if (ramMb === DEFAULT_RAM[KERNEL_KEY]) url.searchParams.delete("ram");
  else url.searchParams.set("ram", String(ramMb));
  if (speedKey === DEFAULT_SPEED) url.searchParams.delete("speed");
  else url.searchParams.set("speed", speedKey);
  if (clockKey === DEFAULT_CLOCK) url.searchParams.delete("clock");
  else url.searchParams.set("clock", clockKey);
  history.replaceState(null, "", url);
}

function applyFit() {
  if (!wasm || !fbW || !fbH) return;
  if (!fit) {
    canvas.style.width = "";
    canvas.style.height = "";
    stage.style.width = "";
    return;
  }
  const top = stage.getBoundingClientRect().top;
  const maxW = Math.max(200, Math.min(window.innerWidth - 32, 1040));
  const maxH = Math.max(120, window.innerHeight - top - 32);
  const scale = Math.max(0.05, Math.min(maxW / fbW, maxH / fbH));
  const width = Math.max(1, Math.floor(fbW * scale));
  const height = Math.max(1, Math.floor(fbH * scale));
  canvas.style.width = `${width}px`;
  canvas.style.height = `${height}px`;
  stage.style.width = `${width}px`;
}

function syncCanvas() {
  fbW = wasm.term_fb_width();
  fbH = wasm.term_fb_height();
  canvas.width = fbW;
  canvas.height = fbH;
  image = ctx.createImageData(fbW, fbH);
  ctx.fillStyle = "#101216";
  ctx.fillRect(0, 0, fbW, fbH);
  applyFit();
  if (running) blit();
}

function setTerminalSize(key, { announce = true, boot = false } = {}) {
  if (!wasm) return;
  const spec = SIZES[key] || SIZES[DEFAULT_SIZE];
  if (typeof wasm.term_resize === "function") {
    wasm.term_resize(spec.cols, spec.rows);
  }
  syncCanvas();
  const cols = fbW / 12;
  const rows = fbH / 20;
  if (running && announce && !(boot && cols === 80 && rows === 24)) {
    send(encoder.encode(`stty cols ${cols} rows ${rows}\r`));
  }
}

async function fetchBytes(url, label, onProgress) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${label}: HTTP ${response.status}`);

  // GitHub Pages gzips application/wasm, so `content-length` is the encoded
  // size while the browser hands back the decoded body. Never size the output
  // from that header; accumulate the chunks the stream actually yields.
  const total = response.headers.has("content-encoding")
    ? 0
    : Number(response.headers.get("content-length") || 0);

  if (!response.body) {
    const buf = new Uint8Array(await response.arrayBuffer());
    onProgress?.(buf.length, buf.length);
    return buf;
  }

  const reader = response.body.getReader();
  const chunks = [];
  let received = 0;
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    chunks.push(value);
    received += value.length;
    onProgress?.(received, total);
  }

  const out = new Uint8Array(received);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

// GitHub Pages serves the 3.19 Image as a static .gz (6.3 MB -> 3.2 MB),
// but a proxy that adds Content-Encoding may already have decoded it.
async function gunzip(bytes) {
  if (bytes.length < 2 || bytes[0] !== 0x1f || bytes[1] !== 0x8b) {
    return bytes; // already a raw kernel image
  }
  if (typeof DecompressionStream === "undefined") {
    throw new Error(
      "this browser cannot decompress the kernel; use Chrome 80+, Firefox 113+, or Safari 16.4+",
    );
  }
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function setStatus(text, ready = false) {
  statusEl.textContent = text;
  statusEl.classList.toggle("ready", ready);
}

function bytesView(ptr, len) {
  return new Uint8Array(mem.buffer, ptr, len);
}

function hasFileDrag(event) {
  const types = event.dataTransfer?.types;
  return Boolean(types && Array.from(types).includes("Files"));
}

// Shared byte path for both the file picker and the staged-binary injector:
// copy the path and file bytes into the wasm staging buffers, then let the
// mutable 9P share take ownership. Returns nothing; throws on any failure.
async function addShareFile(path, bytes, mode = 0o755) {
  if (!wasm || typeof wasm.share_add_file !== "function") {
    throw new Error("upload needs the latest wasm module; reload the page");
  }
  const pathBytes = encoder.encode(path);
  const pathCap = wasm.scratch_cap();
  const dataCap = wasm.linux_asset_cap();
  if (!pathBytes.length || pathBytes.length > pathCap) {
    throw new Error(`path is ${pathBytes.length} bytes (cap ${pathCap})`);
  }
  if (bytes.length > dataCap) {
    throw new Error(`file is ${formatBytes(bytes.length)} (cap ${formatBytes(dataCap)})`);
  }
  bytesView(wasm.scratch_ptr(), pathBytes.length).set(pathBytes);
  bytesView(wasm.linux_asset_ptr(), bytes.length).set(bytes);
  const rc = wasm.share_add_file(pathBytes.length, mode, bytes.length);
  if (rc !== 0) throw new Error(`share_add_file returned ${rc}`);
}

// Upload one or more browser files into the live 9P share. Files land under
// the selected destination (bin/ by default) with mode 0755 so executables are
// runnable in the guest.
async function uploadFiles(fileList) {
  const files = Array.from(fileList || []);
  if (!files.length) return;
  if (!wasm || typeof wasm.share_add_file !== "function") {
    setStatus("upload needs the latest wasm module; reload the page");
    return;
  }
  if (booting) {
    setStatus("wait for the boot to finish before uploading");
    return;
  }
  if (uploading) return;
  uploading = true;

  const dest = uploadDest?.value ? uploadDest.value : "bin";
  const folder = dest === "." ? "" : `${dest}/`;
  let added = 0;
  try {
    for (const file of files) {
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        const path = `${folder}${file.name}`;
        await addShareFile(path, bytes);
        added += 1;
        setStatus(`added /mnt/share/${path} (${formatBytes(bytes.length)})`, true);
      } catch (error) {
        setStatus(`upload failed for ${file.name}: ${error.message || error}`);
      }
    }
  } finally {
    uploading = false;
  }

  if (!added) return;
  if (booted) {
    setStatus(
      `added ${added} file(s) to /mnt/share/${folder} · if the guest does not see them, remount: ` +
        `umount /mnt/share && mount -t 9p -o trans=virtio,version=9p2000.u share /mnt/share`,
      true,
    );
    statusHoldUntil = performance.now() + 12000;
  }
}

if (uploadButton && uploadInput) {
  uploadButton.addEventListener("click", () => uploadInput.click());
  uploadInput.addEventListener("change", () => {
    const files = uploadInput.files;
    uploadInput.value = "";
    uploadFiles(files);
  });
}

// --- Staged binaries --------------------------------------------------------
// web/linux/binaries/manifest.json is generated by
// scripts/stage-armel-binaries.py and is intentionally not committed. When the
// deployed tree has no manifest the whole bar stays hidden and the normal
// upload control is unaffected.
let stagedEntries = [];

function stagedEntry() {
  if (!stagedSelect || stagedSelect.value === "") return null;
  const index = Number(stagedSelect.value);
  return Number.isInteger(index) ? stagedEntries[index] || null : null;
}

function stagedSharePath(entry) {
  const fallback = `bin/${entry.name}`;
  const path = typeof entry.path === "string" ? entry.path : fallback;
  const parts = path.split("/");
  if (!path.startsWith("bin/") || parts.some((part) => !part || part === "." || part === "..")) {
    return fallback;
  }
  return path;
}

function updateStagedInfo() {
  const entry = stagedEntry();
  if (!entry) {
    if (stagedInfo) stagedInfo.textContent = "";
    if (stagedInject) stagedInject.disabled = true;
    return;
  }
  if (stagedInject) stagedInject.disabled = false;
  if (!stagedInfo) return;
  const packageInfo = entry.package
    ? ` · ${entry.package}${entry.version ? ` ${entry.version}` : ""}`
    : "";
  stagedInfo.textContent = `${formatBytes(entry.size)}${packageInfo}`;
}

async function loadStagedManifest() {
  if (!stagedBar || !stagedSelect) return;
  try {
    const response = await fetch(`./binaries/manifest.json?v=${ASSET_VERSION}`);
    if (!response.ok) {
      stagedBar.hidden = true;
      return;
    }
    const manifest = await response.json();
    const entries = Array.isArray(manifest)
      ? manifest.filter(
          (entry) =>
            entry &&
            typeof entry.name === "string" &&
            typeof entry.file === "string" &&
            Number.isFinite(entry.size),
        )
      : [];
    if (!entries.length) {
      stagedBar.hidden = true;
      return;
    }
    stagedEntries = entries;
    stagedSelect.replaceChildren();
    entries.forEach((entry, index) => {
      const option = document.createElement("option");
      option.value = String(index);
      option.textContent = `${entry.name} · ${formatBytes(entry.size)}`;
      stagedSelect.append(option);
    });
    stagedBar.hidden = false;
    updateStagedInfo();
  } catch (error) {
    console.info(`staged binaries unavailable: ${error.message || error}`);
    stagedBar.hidden = true;
  }
}

async function injectStaged() {
  const entry = stagedEntry();
  if (!entry) return;
  if (!wasm || typeof wasm.share_add_file !== "function") {
    setStatus("inject needs the latest wasm module; reload the page");
    return;
  }
  if (!booted) {
    setStatus("wait for the guest shell prompt before injecting a staged binary");
    return;
  }
  if (injectingStaged) return;
  injectingStaged = true;
  if (stagedInject) stagedInject.disabled = true;

  const path = stagedSharePath(entry);
  try {
    const bytes = await fetchBytes(
      `./binaries/${encodeURIComponent(entry.file)}?v=${ASSET_VERSION}`,
      entry.name,
      (done, total) => {
        setStatus(
          total
            ? `loading ${entry.name}… ${Math.floor((done / total) * 100)}%`
            : `loading ${entry.name}… ${formatBytes(done)}`,
        );
      },
    );
    await addShareFile(path, bytes);
    const test = entry.test ? ` · test: /mnt/share/${path} ${entry.test}` : "";
    setStatus(`injected ${path} (${bytes.length} bytes)${test}`, true);
    if (stagedInfo) stagedInfo.textContent = `test: /mnt/share/${path}${entry.test ? ` ${entry.test}` : ""}`;
    statusHoldUntil = performance.now() + 15000;
  } catch (error) {
    setStatus(`inject failed for ${entry.name}: ${error.message || error}`);
  } finally {
    injectingStaged = false;
    if (stagedInject) stagedInject.disabled = !stagedEntry();
  }
}

if (stagedSelect) {
  stagedSelect.addEventListener("change", updateStagedInfo);
}
if (stagedInject) {
  stagedInject.addEventListener("click", injectStaged);
}

if (stage) {
  stage.addEventListener("dragenter", (event) => {
    if (!hasFileDrag(event)) return;
    event.preventDefault();
    stage.classList.add("dragover");
  });
  stage.addEventListener("dragover", (event) => {
    if (!hasFileDrag(event)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
    stage.classList.add("dragover");
  });
  stage.addEventListener("dragleave", (event) => {
    if (event.relatedTarget && stage.contains(event.relatedTarget)) return;
    stage.classList.remove("dragover");
  });
  stage.addEventListener("drop", (event) => {
    if (!hasFileDrag(event)) return;
    event.preventDefault();
    stage.classList.remove("dragover");
    uploadFiles(event.dataTransfer.files);
  });
}

// Never let a stray drop navigate the page away from the console.
window.addEventListener("dragover", (event) => {
  if (hasFileDrag(event)) event.preventDefault();
});
window.addEventListener("drop", (event) => {
  if (hasFileDrag(event) && !stage?.contains(event.target)) event.preventDefault();
});

// The DTB carries a fixed-width `mem=NNNM` bootarg. Replace its three digits
// in place so the guest uses the selected RAM tier without rebuilding the DTB.
function patchDtbRam(bytes, mb) {
  const prefix = [0x6d, 0x65, 0x6d, 0x3d]; // "mem="
  for (let i = 0; i + 8 <= bytes.length; i += 1) {
    let match = true;
    for (let j = 0; j < 4; j += 1) {
      if (bytes[i + j] !== prefix[j]) { match = false; break; }
    }
    if (!match) continue;
    if (bytes[i + 4] < 0x30 || bytes[i + 4] > 0x39) continue;
    if (bytes[i + 5] < 0x30 || bytes[i + 5] > 0x39) continue;
    if (bytes[i + 6] < 0x30 || bytes[i + 6] > 0x39) continue;
    if (bytes[i + 7] !== 0x4d) continue; // 'M'
    const digits = String(mb).padStart(3, "0");
    bytes[i + 4] = digits.charCodeAt(0);
    bytes[i + 5] = digits.charCodeAt(1);
    bytes[i + 6] = digits.charCodeAt(2);
    return bytes;
  }
  throw new Error("DTB bootargs have no mem=NNNM tier");
}

async function boot() {
  booting = true;
  setStatus("loading machine…");
  const wasmBytes = await fetchBytes(`./linux-machine.wasm?v=${ASSET_VERSION}`, "wasm");
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  wasm = instance.exports;
  mem = wasm.memory;
  if (!mem) throw new Error("wasm module did not export memory");

  booted = false;
  asleep = false;
  updateSleepUI();

  if (typeof wasm.linux_set_time_scale !== "function") {
    throw new Error("wasm module has no linux_set_time_scale export");
  }
  const clockRc = wasm.linux_set_time_scale(CLOCKS[clockKey].ns);
  if (clockRc !== 0) throw new Error(`linux_set_time_scale returned ${clockRc}`);

  if (KERNEL.mode === "atags") {
    if (typeof wasm.linux_set_ram_mb !== "function") {
      throw new Error("wasm module has no linux_set_ram_mb export");
    }
    const ramRc = wasm.linux_set_ram_mb(ramMb);
    if (ramRc !== 0) throw new Error(`linux_set_ram_mb(${ramMb}) returned ${ramRc}`);
  }

  // The 3.19 initramfs sits at 8 MiB; 4.19 and 5.15 need 16 MiB for a larger Image.
  // Tell the module before any blob is loaded.
  if (typeof wasm.linux_set_initramfs_base === "function") {
    const rc = wasm.linux_set_initramfs_base(KERNEL.initramfsBase);
    if (rc !== 0) {
      throw new Error(`linux_set_initramfs_base(0x${KERNEL.initramfsBase.toString(16)}) returned ${rc}`);
    }
  } else if (KERNEL.initramfsBase !== KERNELS[DEFAULT_KERNEL].initramfsBase) {
    throw new Error("wasm module has no linux_set_initramfs_base export");
  }

  const snapshots = snapshotIsSupported();
  if (snapshotButton) snapshotButton.disabled = !snapshots;
  if (clearSnapshotButton) clearSnapshotButton.disabled = !snapshots;
  if (!snapshots) console.info("snapshots are not supported in this browser");

  // A restored snapshot already owns the guest terminal, CPU, and RAM. Try it
  // before touching the kernel/DTB/initramfs/share staging buffers, and never
  // call linux_load/linux_boot/term_resize on this path.
  if (snapshots) {
    try {
      setStatus("checking saved snapshot…");
      if (await tryRestoreSnapshot(wasm, snapshotMeta())) {
        mem = wasm.memory;
        running = true;
        booted = true;
        asleep = false;
        updateSleepUI();
        // A restored terminal may arrive with its dirty flag clear; toggle the
        // cursor once so term_render repaints the whole visible screen.
        if (typeof wasm.term_blink === "function") wasm.term_blink(1);
        syncCanvas();
        blit();
        lastOutputAt = lastInputAt = performance.now();
        lastOutputSeq = wasm.linux_output_seq?.() ?? 0;
        setStatus("restored snapshot · click the terminal and type", true);
        statusHoldUntil = performance.now() + 6000;
        startCursorBlink();
        schedule();
        booting = false;
        return;
      }
    } catch (error) {
      console.info(`snapshot restore skipped: ${error.message || error}`);
      setStatus("snapshot restore failed; cold booting…");
    }
  }

  const assetPtr = wasm.linux_asset_ptr();
  const assetCap = wasm.linux_asset_cap();

  for (const asset of ASSETS) {
    let bytes = await fetchBytes(`${asset.file}?v=${ASSET_VERSION}`, asset.label, (done, total) => {
      setStatus(
        total
          ? `loading ${asset.label}… ${Math.floor((done / total) * 100)}%`
          : `loading ${asset.label}… ${(done / 1048576).toFixed(1)} MB`,
      );
    });
    if (asset.gunzip) {
      setStatus(`unpacking ${asset.label}…`);
      bytes = await gunzip(bytes);
    }
    if (asset.kind === 0) {
      bytes = patchDtbRam(bytes, ramMb);
    }
    if (bytes.length > assetCap) {
      throw new Error(`${asset.label} is ${bytes.length} bytes (cap ${assetCap})`);
    }
    bytesView(assetPtr, bytes.length).set(bytes);
    const load = KERNEL.mode === "atags" ? wasm.linux_load_atags : wasm.linux_load;
    if (typeof load !== "function") {
      throw new Error("wasm module does not support this boot mode");
    }
    const rc = load(asset.kind, bytes.length);
    if (rc !== 0) throw new Error(`${asset.label}: linux_load returned ${rc}`);
  }

  // Optional: a packed copy of the host share/ directory, mounted in the guest
  // at /mnt/share over the 9P tag `share`. The local `make linux-wasm` writes
  // web/linux/share.bin; a deployed build without it keeps the built-in demo
  // files (README + hello.txt). Uploads mutate the same MemFs afterwards.
  if (typeof wasm.linux_share_cap === "function") {
    try {
      setStatus("loading /mnt/share…");
      const bytes = await fetchBytes(`./share.bin?v=${ASSET_VERSION}`, "share");
      const cap = wasm.linux_share_cap();
      if (bytes.length > cap) {
        throw new Error(`share bundle is ${bytes.length} bytes (cap ${cap})`);
      }
      bytesView(wasm.linux_share_ptr(), bytes.length).set(bytes);
      const loaded = wasm.linux_share_load(bytes.length);
      if (loaded !== 0) throw new Error(`linux_share_load returned ${loaded}`);
    } catch (err) {
      console.info(`share bundle not loaded: ${err.message}`);
    }
  }

  const rc = KERNEL.mode === "atags" ? wasm.linux_boot_atags() : wasm.linux_boot();
  if (rc !== 0) throw new Error(`linux_boot returned ${rc}`);

  canvas.focus();
  running = true;
  booted = false;
  asleep = false;
  updateSleepUI();
  setTerminalSize(sizeKey, { announce: true, boot: true });
  lastOutputAt = lastInputAt = performance.now();
  lastOutputSeq = 0;
  lastBlitAt = 0;
  lastBootStatusAt = 0;
  lastPromptPollAt = 0;
  setStatus(`booting Linux ${KERNEL.label}…`);
  startCursorBlink();
  schedule();
  booting = false;
}

function startCursorBlink() {
  // Cursor blink, independent of guest output.
  let phase = false;
  setInterval(() => {
    if (!running || asleep || capturingSnapshot) return;
    phase = !phase;
    wasm.term_blink(phase ? 1 : 0);
    blit();
  }, 530);
}

function snapshotMeta() {
  return {
    kernel: KERNEL_KEY,
    ram: ramMb,
    clock: clockKey,
    size: sizeKey,
    assetVersion: ASSET_VERSION,
  };
}

function snapshotIsSupported() {
  try {
    return snapshotSupported();
  } catch (error) {
    console.info(`snapshot support check failed: ${error.message || error}`);
    return false;
  }
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return "unknown size";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1048576) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / 1048576).toFixed(1)} MiB`;
}

async function saveSnapshot() {
  if (!running || !wasm) return;
  if (!snapshotIsSupported()) {
    setStatus("snapshots are not supported in this browser");
    return;
  }
  if (!booted) {
    setStatus("wait for the shell prompt before taking a snapshot");
    return;
  }
  cancelScheduled();
  capturingSnapshot = true;
  if (snapshotButton) snapshotButton.disabled = true;
  setStatus("saving snapshot…");
  try {
    const result = await captureSnapshot(wasm, snapshotMeta());
    const saved = result?.savedAt ? ` · ${new Date(result.savedAt).toLocaleTimeString()}` : "";
    const sleeping = asleep ? " · sleeping" : "";
    setStatus(`snapshot saved · ${formatBytes(result?.bytes)}${saved}${sleeping}`, true);
    statusHoldUntil = performance.now() + 6000;
  } catch (error) {
    console.error(error);
    setStatus("snapshot failed; the guest is still running");
    statusHoldUntil = performance.now() + 4000;
  } finally {
    capturingSnapshot = false;
    if (snapshotButton) snapshotButton.disabled = false;
    if (running && !asleep) schedule();
  }
}

async function clearSavedSnapshots() {
  if (!snapshotIsSupported()) {
    setStatus("snapshots are not supported in this browser");
    return;
  }
  if (clearSnapshotButton) clearSnapshotButton.disabled = true;
  try {
    await clearSnapshots();
    setStatus("snapshot cleared · Reboot cold-boots");
    statusHoldUntil = performance.now() + 6000;
  } catch (error) {
    console.error(error);
    setStatus("could not clear the saved snapshot");
    statusHoldUntil = performance.now() + 4000;
  } finally {
    if (clearSnapshotButton) clearSnapshotButton.disabled = false;
  }
}

function updateSleepUI() {
  if (!sleepButton) return;
  sleepButton.textContent = asleep ? "Wake" : "Sleep";
  sleepButton.setAttribute("aria-pressed", String(asleep));
}

function sleepNow() {
  if (!running || asleep) return;
  asleep = true;
  cancelScheduled();
  updateSleepUI();
  setStatus("sleeping · click the terminal or press a key to wake");
}

function wakeFromSleep() {
  if (!asleep) return;
  asleep = false;
  updateSleepUI();
  if (booted) setStatus("awake · click the terminal and type", true);
  else setStatus(`booting Linux ${KERNEL.label}…`);
  schedule();
}

function toggleSleep() {
  if (!running) return;
  if (asleep) wakeFromSleep();
  else sleepNow();
}

function blit() {
  if (!wasm || !running) return;
  if (!wasm.term_render()) return;
  const pixels = new Uint8ClampedArray(mem.buffer, wasm.term_fb_ptr(), fbW * fbH * 4);
  image.data.set(pixels);
  ctx.putImageData(image, 0, 0);
}

function schedule() {
  if (!running || asleep || rafPending) return;
  rafPending = true;
  rafId = requestAnimationFrame(() => {
    rafPending = false;
    rafId = 0;
    pump();
  });
}

function cancelScheduled() {
  if (rafId) {
    cancelAnimationFrame(rafId);
    rafId = 0;
  }
  rafPending = false;
  if (idleTimer) {
    clearTimeout(idleTimer);
    idleTimer = 0;
  }
}

function wake() {
  if (asleep) {
    wakeFromSleep();
    return;
  }
  if (idleTimer) {
    clearTimeout(idleTimer);
    idleTimer = 0;
  }
  schedule();
}

// Read the visible terminal grid through the wasm scratch buffer. This is the
// same mechanism the paste path uses for JS <-> wasm bytes, so it never needs a
// second view of the guest's terminal state.
function visibleTermText() {
  if (!wasm || typeof wasm.term_text !== "function") return "";
  const cap = Math.min(wasm.scratch_cap(), 16 * 1024);
  const len = wasm.term_text(cap);
  if (!len) return "";
  return decoder.decode(bytesView(wasm.scratch_ptr(), len));
}

function sawShellPrompt() {
  const text = visibleTermText();
  if (!text) return false;
  const lines = text.split("\n").map((line) => line.trimEnd());
  while (lines.length && lines[lines.length - 1].trim() === "") lines.pop();
  const last = lines.length ? lines[lines.length - 1].trim() : "";
  if (last === "~ #") return true;
  return /(^|\n)\s*~\s*#\s*$/.test(text);
}

function pollBootPrompt(now) {
  if (booted) return;
  if (now - lastPromptPollAt < BOOT_PROMPT_POLL_MS) return;
  lastPromptPollAt = now;
  if (!sawShellPrompt()) return;
  booted = true;
  lastBlitAt = now;
  blit();
  setStatus(
    `running · ${SPEEDS[speedKey].label} speed · click the terminal and type`,
    true,
  );
}

function pump() {
  if (!running || asleep) return;
  const frameStart = performance.now();

  const seq = wasm.linux_output_seq();
  if (seq !== lastOutputSeq) {
    lastOutputSeq = seq;
    lastOutputAt = frameStart;
  }

  if (!booted) pollBootPrompt(frameStart);

  // Idle throttling only applies once the shell prompt is up: do not slow a
  // boot that happens to pause for more than two seconds between messages.
  if (
    booted &&
    frameStart - lastOutputAt > IDLE_AFTER_MS &&
    frameStart - lastInputAt > IDLE_AFTER_MS
  ) {
    wasm.linux_run(IDLE_STEP);
    blit();
    report(STATUS_BUDGET);
    idleTimer = setTimeout(() => {
      idleTimer = 0;
      schedule();
    }, IDLE_DELAY_MS);
    return;
  }

  let slices = 0;
  let status = STATUS_BUDGET;
  const turboBooting = !booted && bootTurbo;
  const speed = turboBooting ? BOOT_TURBO : SPEEDS[speedKey];

  do {
    const t0 = performance.now();
    status = wasm.linux_run(chunk);
    const dt = Math.max(0.05, performance.now() - t0);
    // Aim each slice at the selected budget so typing stays responsive.
    if (slices < 2) {
      chunk = Math.min(
        4_000_000,
        Math.max(20_000, Math.round(chunk * (speed.sliceMs / dt))),
      );
    }
    slices += 1;
    if (status === STATUS_FAULT) break;
  } while (performance.now() - frameStart < speed.frameMs && slices < speed.maxSlices);

  const now = performance.now();
  // During turbo boot the framebuffer is mostly scrolling text; cap blits so
  // the extra CPU goes to the guest, but keep the canvas visibly alive.
  if (!turboBooting || now - lastBlitAt >= BOOT_BLIT_MS) {
    blit();
    lastBlitAt = now;
  }
  report(status);

  if (status === STATUS_FAULT) {
    running = false;
    const code = wasm.linux_fault();
    faultEl.textContent = `guest fault ${code} at pc 0x${wasm.linux_pc().toString(16)}`;
    setStatus("stopped");
    return;
  }

  if (!booted) {
    pollBootPrompt(now);
    if (!booted && now - lastBootStatusAt >= BOOT_STATUS_MS) {
      lastBootStatusAt = now;
      setStatus(
        `booting Linux ${KERNEL.label}… ${(wasm.linux_steps() / 1e6).toFixed(1)}M steps`,
      );
    }
  }

  schedule();
}

function report(status) {
  const steps = wasm.linux_steps();
  const now = performance.now();
  if (now - lastPerfAt > 250) {
    const dps = lastPerfAt ? steps - lastPerfSteps : 0;
    const rate = lastPerfAt ? (dps / ((now - lastPerfAt) / 1000)) / 1e6 : 0;
    perfEl.textContent = `${(steps / 1e6).toFixed(1)}M steps · ${rate.toFixed(1)}M/s`;
    lastPerfAt = now;
    lastPerfSteps = steps;
  }
  if (
    booted &&
    status === STATUS_BUDGET &&
    steps > 1_000_000 &&
    now >= statusHoldUntil
  ) {
    setStatus("running · click the terminal and type", true);
  }
}

function send(bytes) {
  if (!running || !bytes || bytes.length === 0) return;
  const cap = wasm.scratch_cap();
  if (bytes.length > cap) bytes = bytes.subarray(0, cap);
  bytesView(wasm.scratch_ptr(), bytes.length).set(bytes);
  wasm.term_input(bytes.length);
  lastInputAt = performance.now();
  wake();
}

function keyToBytes(event) {
  const { key, ctrlKey, altKey, metaKey } = event;
  if (metaKey) return null;

  if (ctrlKey && !altKey && key.length === 1) {
    const code = key.toUpperCase().charCodeAt(0);
    if (code >= 0x40 && code <= 0x5f) {
      // Ctrl+Space, Ctrl+@ etc. collapse to 0; keep the common letters.
      return Uint8Array.of(code === 0x40 ? 0x00 : code - 0x40);
    }
    if (key === " ") return Uint8Array.of(0x00);
  }

  switch (key) {
    case "Enter":
      return Uint8Array.of(0x0d);
    case "Backspace":
      return Uint8Array.of(0x7f);
    case "Tab":
      return Uint8Array.of(0x09);
    case "Escape":
      return Uint8Array.of(0x1b);
    case "ArrowUp":
      return encoder.encode("\x1b[A");
    case "ArrowDown":
      return encoder.encode("\x1b[B");
    case "ArrowRight":
      return encoder.encode("\x1b[C");
    case "ArrowLeft":
      return encoder.encode("\x1b[D");
    case "Home":
      return encoder.encode("\x1b[H");
    case "End":
      return encoder.encode("\x1b[F");
    case "PageUp":
      return encoder.encode("\x1b[5~");
    case "PageDown":
      return encoder.encode("\x1b[6~");
    case "Delete":
      return encoder.encode("\x1b[3~");
    case "Insert":
      return encoder.encode("\x1b[2~");
    default:
      break;
  }

  if (key.length === 1) {
    if (altKey) return encoder.encode(`\x1b${key}`);
    return encoder.encode(key);
  }
  return null;
}

window.addEventListener("keydown", (event) => {
  if (!running) return;
  wakeFromSleep();
  // The hidden terminal input owns its own key path; the header controls keep
  // their native keyboard behavior (Tab navigation, Space/Enter activation).
  if (
    event.target instanceof HTMLInputElement ||
    event.target instanceof HTMLTextAreaElement ||
    event.target instanceof HTMLButtonElement ||
    event.target instanceof HTMLSelectElement
  ) {
    return;
  }
  const bytes = keyToBytes(event);
  if (!bytes) return;
  event.preventDefault();
  if (document.activeElement !== canvas && document.activeElement !== terminalInput) {
    focusTerminal();
  }
  send(bytes);
});

// Works for paste on the canvas, the hidden input, and anywhere else on the
// page. The input is empty after every keystroke, so no duplicate insertion.
window.addEventListener("paste", (event) => {
  if (!running) return;
  const text = event.clipboardData?.getData("text");
  if (!text) return;
  event.preventDefault();
  pasteText(text);
});

updateSleepUI();
loadStagedManifest();

boot().catch((error) => {
  console.error(error);
  running = false;
  booting = false;
  asleep = false;
  updateSleepUI();
  setStatus("failed to start");
  faultEl.textContent = String(error.message || error);
});
