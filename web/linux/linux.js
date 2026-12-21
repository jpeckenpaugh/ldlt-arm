// Brix on Linux — the experimental subset/build of Lodolite Brix
// (https://brix.lodolite.studio/) that boots Linux 2.6.39.4 through 6.19.14
// on the ldlt-arm A32 core compiled to wasm32.
//
// The wasm module owns the whole machine (selectable guest RAM, PL011, SP804, GIC) and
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
import { UserNet } from "./net.js?v=20261221f";

const KERNELS = {
  "2.6": {
    label: "2.6.39.4",
    image: "Image-2.6.39.4.gz",
    initramfs: "initramfs-2.6.39.4.cpio.gz",
    initramfsGeneric: "initramfs-2.6.39.4-generic.cpio.gz",
    initramfsBase: 0x01000000,
    mode: "atags",
  },
  "3.19": {
    label: "3.19.8",
    image: "Image-3.19.8.gz",
    dtb: "vexpress-brix-3.19.dtb",
    initramfs: "initramfs-3.19.8.cpio.gz",
    initramfsGeneric: "initramfs-3.19.8-generic.cpio.gz",
    initramfsAlpine: "initramfs-3.19.8-alpine.cpio.gz",
    initramfsBase: 0x00800000,
  },
  "4.19": {
    label: "4.19.325",
    image: "Image-4.19.325.gz",
    dtb: "vexpress-brix-4.19.dtb",
    initramfs: "initramfs-4.19.325.cpio.gz",
    initramfsGeneric: "initramfs-4.19.325-generic.cpio.gz",
    initramfsBase: 0x01000000,
  },
  "5.15": {
    label: "5.15.227",
    image: "Image-5.15.227.gz",
    dtb: "vexpress-brix-5.15.dtb",
    initramfs: "initramfs-5.15.227.cpio.gz",
    initramfsGeneric: "initramfs-5.15.227-generic.cpio.gz",
    initramfsBase: 0x01000000,
  },
  "6.19": {
    label: "6.19.14",
    image: "Image-6.19.14.gz",
    dtb: "vexpress-brix-6.19.dtb",
    initramfs: "initramfs-6.19.14.cpio.gz",
    initramfsGeneric: "initramfs-6.19.14-generic.cpio.gz",
    initramfsBase: 0x01000000,
  },
};

const DEFAULT_KERNEL = "3.19";
const ALPINE_KERNEL = "3.19";
const hasKernel = (key) => Object.prototype.hasOwnProperty.call(KERNELS, key);
const searchParams = new URLSearchParams(location.search);
// `?opencode=1` boots the generic 3.19 BusyBox initramfs, installs the wasm
// virtio-net NIC with a browser fetch-backed user-mode network, and auto-runs
// the host relay's oc.sh in the serial console.
const OPENCODE = searchParams.get("opencode") === "1";
const requestedKernel = searchParams.get("kernel");
const KERNEL_KEY = OPENCODE
  ? ALPINE_KERNEL
  : hasKernel(requestedKernel)
    ? requestedKernel
    : DEFAULT_KERNEL;
const KERNEL = KERNELS[KERNEL_KEY];

// `?variant=brix` boots the Brix Desktop + Lodolite System Manager initramfs;
// `?variant=generic` boots the original BusyBox-only initramfs with neither
// daemon auto-starting; `?variant=alpine` boots the Alpine Linux initramfs on
// kernel 3.19 with the browser user-mode network enabled for apk. Brix is the
// default for bare /linux/ links; Alpine falls back to generic on other kernels.
// `?opencode=1` defaults to generic (the oc.sh browser test mode) and can be
// combined with `?variant=alpine` to run oc.sh on the Alpine rootfs.
const VARIANTS = {
  brix: {
    label: "Brix on Linux · Brix Desktop + Lodolite System Manager",
    short: "Brix on Linux",
    initramfs: (kernel) => kernel.initramfs,
  },
  generic: {
    label: "Generic Linux (BusyBox shell)",
    short: "Generic Linux",
    initramfs: (kernel) => kernel.initramfsGeneric,
  },
  alpine: {
    label: "Alpine Linux · apk shell",
    short: "Alpine Linux",
    initramfs: (kernel) => kernel.initramfsAlpine,
  },
};
const DEFAULT_VARIANT = "brix";
const hasVariant = (key) => Object.prototype.hasOwnProperty.call(VARIANTS, key);
const variantSupportsKernel = (variantKey, kernelKey) =>
  variantKey !== "alpine" ||
  (kernelKey === ALPINE_KERNEL && Boolean(KERNELS[kernelKey]?.initramfsAlpine));
const requestedVariant = searchParams.get("variant");
function resolveVariantKey() {
  if (OPENCODE) {
    if (requestedVariant === "alpine" && variantSupportsKernel("alpine", KERNEL_KEY)) {
      return "alpine";
    }
    return "generic";
  }
  if (!hasVariant(requestedVariant)) return DEFAULT_VARIANT;
  if (!variantSupportsKernel(requestedVariant, KERNEL_KEY)) return "generic";
  return requestedVariant;
}
const VARIANT_KEY = resolveVariantKey();
const VARIANT = VARIANTS[VARIANT_KEY];
const HAS_BRIX = VARIANT_KEY === "brix";
const IS_ALPINE = VARIANT_KEY === "alpine";
// Browser user-mode networking is needed by the oc.sh test mode and by Alpine
// apk over the relay at 10.0.2.2:8765. `OPENCODE` still exclusively controls
// oc.sh auto-start and snapshot disabling below.
const NET_ENABLED = OPENCODE || IS_ALPINE;
const INITRAMFS_FILE = VARIANT.initramfs(KERNEL);

// Keep stale/unsupported combinations out of the address bar: opencode always
// means generic 3.19, and an Alpine request on another kernel falls back to
// generic so it never tries to fetch a missing initramfs.
{
  const url = new URL(location.href);
  let changed = false;
  if (OPENCODE) {
    if (
      url.searchParams.has("variant") &&
      url.searchParams.get("variant") !== VARIANT_KEY
    ) {
      url.searchParams.set("variant", VARIANT_KEY);
      changed = true;
    }
    if (url.searchParams.has("kernel") && url.searchParams.get("kernel") !== KERNEL_KEY) {
      url.searchParams.delete("kernel");
      changed = true;
    }
  } else if (
    requestedVariant &&
    hasVariant(requestedVariant) &&
    requestedVariant !== VARIANT_KEY
  ) {
    url.searchParams.set("variant", VARIANT_KEY);
    changed = true;
  }
  if (changed) history.replaceState(null, "", url);
}

const ASSETS =
  KERNEL.mode === "atags"
    ? [
        { file: KERNEL.image, kind: 1, label: "kernel", gunzip: true },
        { file: INITRAMFS_FILE, kind: 2, label: "initramfs" },
      ]
    : [
        { file: KERNEL.dtb, kind: 0, label: "DTB" },
        { file: KERNEL.image, kind: 1, label: "kernel", gunzip: true },
        { file: INITRAMFS_FILE, kind: 2, label: "initramfs" },
      ];

// Cache-buster for every Linux asset. Bump with the index.html script tag when
// a kernel/initramfs/DTB/share changes; GitHub Pages serves the old copy for
// hours.
const ASSET_VERSION = "20261221f";

// Terminal viewport choices. The wasm terminal is compiled for 132x50 max.
const SIZES = {
  "80x24": { cols: 80, rows: 24, label: "80×24" },
  "100x30": { cols: 100, rows: 30, label: "100×30" },
  "132x43": { cols: 132, rows: 43, label: "132×43" },
  "60x40": { cols: 60, rows: 40, label: "60×40 portrait" },
  "80x50": { cols: 80, rows: 50, label: "80×50 portrait" },
};
const DEFAULT_SIZE = "80x24";

// Guest RAM tiers. The wasm machine grows its backing linear memory to the
// selected tier (64 MiB..512 MiB); 2.6 keeps its original 32 MiB option too.
// Above 256 MiB the extra RAM lives in a high bank above the fixed device
// window, which the wasm module patches into the DTB/ATAGS.
const RAM_TIERS = {
  "2.6": [32, 64, 128, 256, 512],
  "3.19": [64, 128, 256, 512],
  "4.19": [64, 128, 256, 512],
  "5.15": [64, 128, 256, 512],
  "6.19": [64, 128, 256, 512],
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
// larger frame budget. Once the guest console appears the selected Speed takes
// over again; guest time is untouched.
const BOOT_TURBO = { label: "Turbo boot", frameMs: 30, sliceMs: 16, maxSlices: 1200 };
const BOOT_BLIT_MS = 250;
const BOOT_STATUS_MS = 500;
const BOOT_PROMPT_POLL_MS = 250;

// Fixed guest time scale for the browser console: 1 µs per retired instruction.
// The wasm ABI still exposes linux_set_time_scale for headless checks/advanced
// callers, but there is no user-facing Clock control.
const TIME_SCALE_NS = 1000;
// Kept in snapshot metadata for compatibility with the existing snapshot key.
const SNAPSHOT_CLOCK_KEY = "1";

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

const STATUS_BUDGET = 0;
const STATUS_FAULT = 3;

const canvas = document.getElementById("screen");
const ctx = canvas.getContext("2d");
const statusEl = document.getElementById("status");
const faultEl = document.getElementById("fault");
const perfEl = document.getElementById("perf");
const hintEl = document.getElementById("hint");
const reloadButton = document.getElementById("reload");
const variantSelect = document.getElementById("variant");
const buildMetaEl = document.getElementById("build-meta");
const terminalMetaEl = document.getElementById("terminal-meta");
const kernelSelect = document.getElementById("kernel");
const versionEl = document.getElementById("version");
const stage = document.getElementById("stage");
const sizeSelect = document.getElementById("size");
const ramSelect = document.getElementById("ram");
const speedSelect = document.getElementById("speed");
const fitToggle = document.getElementById("fit");
const terminalInput = document.getElementById("terminal-input");
const keyBar = document.getElementById("keybar");
const keysButton = document.getElementById("keys");
const bootTurboToggle = document.getElementById("boot-turbo");
const sleepButton = document.getElementById("sleep");
const snapshotButton = document.getElementById("snapshot");
const clearSnapshotButton = document.getElementById("clear-snapshot");
const brixPane = document.getElementById("brix-pane");
const brixCanvas = document.getElementById("brix-screen");
const brixCtx = brixCanvas ? brixCanvas.getContext("2d") : null;
const brixPlaceholder = document.getElementById("brix-placeholder");
const brixMeta = document.getElementById("brix-meta");
const viewTabs = document.getElementById("view-tabs");
const tabBrix = document.getElementById("tab-brix");
const tabTerminal = document.getElementById("tab-terminal");
const workspace = document.getElementById("workspace");
const terminalPane = document.getElementById("terminal-pane");
const terminalToggle = document.getElementById("terminal-toggle");
let showTerminal = !HAS_BRIX || stored("terminal", "1") !== "0";

// Reflect the selected variant and kernel in the title, heading, and selectors.
document.body.dataset.variant = VARIANT_KEY;
document.title = HAS_BRIX
  ? `Brix on Linux · Linux ${KERNEL.label} (wasm32)`
  : IS_ALPINE
    ? `Alpine Linux ${KERNEL.label} on Lodolite ARM (wasm32)`
    : `Generic Linux ${KERNEL.label} on Lodolite ARM (wasm32)`;
if (versionEl) versionEl.textContent = KERNEL.label;
if (buildMetaEl) {
  buildMetaEl.textContent = OPENCODE
    ? `oc.sh browser test · Linux 3.19.8 · ttyAMA0 · ${IS_ALPINE ? "Alpine" : "BusyBox 1.38.0"}`
    : IS_ALPINE
      ? `${VARIANT.label} · vexpress · ttyAMA0 · Alpine`
      : `${VARIANT.label} · vexpress · ttyAMA0 · BusyBox 1.38.0`;
}
if (terminalMetaEl) {
  terminalMetaEl.textContent = HAS_BRIX
    ? "ttyAMA0 · Lodolite System Manager"
    : IS_ALPINE
      ? "ttyAMA0 · Alpine shell"
      : "ttyAMA0 · BusyBox shell";
}
if (variantSelect) {
  const alpineOption = variantSelect.querySelector('option[value="alpine"]');
  if (alpineOption) {
    const alpineAvailable = variantSupportsKernel("alpine", KERNEL_KEY);
    alpineOption.hidden = !alpineAvailable;
    alpineOption.disabled = !alpineAvailable;
  }
  variantSelect.value = VARIANT_KEY;
  variantSelect.addEventListener("change", () => {
    let next = hasVariant(variantSelect.value) ? variantSelect.value : DEFAULT_VARIANT;
    if (!variantSupportsKernel(next, KERNEL_KEY)) next = "generic";
    const url = new URL(location.href);
    // Keep the oc.sh test-mode modifier when switching between the two
    // variants that support it (generic and Alpine); Brix does not auto-start
    // oc.sh, so leave test mode when selecting Brix.
    if (next === "brix") {
      url.searchParams.delete("opencode");
      url.searchParams.delete("ocui");
    }
    if (next === DEFAULT_VARIANT) url.searchParams.delete("variant");
    else url.searchParams.set("variant", next);
    location.assign(url);
  });
}
if (kernelSelect) {
  kernelSelect.value = KERNEL_KEY;
  kernelSelect.addEventListener("change", () => {
    const key = hasKernel(kernelSelect.value) ? kernelSelect.value : DEFAULT_KERNEL;
    const url = new URL(location.href);
    // oc.sh test mode forces kernel 3.19; explicitly choosing another kernel
    // leaves that mode.
    if (key !== ALPINE_KERNEL) {
      url.searchParams.delete("opencode");
      url.searchParams.delete("ocui");
    }
    if (key === DEFAULT_KERNEL) url.searchParams.delete("kernel");
    else url.searchParams.set("kernel", key);
    if (VARIANT_KEY === "alpine" && !variantSupportsKernel("alpine", key)) {
      url.searchParams.set("variant", "generic");
    }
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

// The former Clock control is gone; drop any stale query parameter or stored
// preference so reloads do not carry it forward.
if (query.has("clock")) updateQuery();
try {
  localStorage.removeItem(`${STORAGE_PREFIX}clock`);
} catch {
  // Storage may be unavailable in private mode.
}

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: false });

let wasm = null;
let mem = null;
let fbW = 0;
let fbH = 0;
let image = null;

let brixFbW = 0;
let brixFbH = 0;
let brixFbStride = 0;
let brixImage = null;
let brixLastSeq = null;
let brixHasFrame = false;
let brixAvailable = false;
let brixLastPresentAt = 0;
let brixPendingMove = null;
let brixLastMoveAt = 0;

let running = false;
let booted = false;
let asleep = false;
let chunk = 250_000;
let lastPerfAt = 0;
let lastPerfSteps = 0;
let focused = false;

let rafPending = false;
let rafId = 0;
let idleTimer = 0;
let net = null;
let netRxPending = [];
let opencodeStarted = false;
let lastOutputAt = 0;
let lastInputAt = 0;
let lastNetAt = 0;
let lastOutputSeq = 0;
let lastBlitAt = 0;
let lastBootStatusAt = 0;
let lastPromptPollAt = 0;
let capturingSnapshot = false;
let statusHoldUntil = 0;

// When the shell has been idle for five minutes the guest spins in its kernel
// idle loop. Keep guest time roughly real-time (~1M steps/s) instead of pinning
// a core at 30M/s; commands and network work keep full speed until then.
const IDLE_AFTER_MS = 5 * 60 * 1000;
const IDLE_STEP = 250_000;
const IDLE_DELAY_MS = 250;
// After a fetch completes, oc.sh may spend several seconds of guest CPU parsing
// JSON/DSML, running tools, and redrawing the TUI without emitting UART output.
// Keep the full Speed budget for that work instead of dropping to the idle step
// rate mid-turn. A pending fetch (guest blocked in wget) may still idle-throttle.
const NET_REPLY_BUSY_MS = 10000;
// Match the ldlt-gpu panel's host presentation cadence: scan out at 10 fps and
// only upload a new frame when the guest's commit sequence changes.
const BRIX_TARGET_FPS = 10;
const BRIX_FRAME_MS = 1000 / BRIX_TARGET_FPS;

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

// --- Brix framebuffer appliance -------------------------------------------
// Brix key/button codes mirror ldlt-brix/web/host.js (the same integer
// namespace the guest runner decodes from the virtual GPU input ring).
const BRIX_KEY_CODES = {
  ArrowLeft: 1, ArrowRight: 2, " ": 3,
  "0": 10, "1": 11, "2": 12, "3": 13, "4": 14,
  "5": 15, "6": 16, "7": 17, "8": 18, "9": 19,
  "+": 20, "-": 21, "*": 22, x: 22, X: 22, "/": 23,
  "=": 24, Enter: 24, Escape: 25, Backspace: 26, ".": 27, ",": 27,
  f: 30, F: 30, n: 31, N: 31, r: 32, R: 32, Tab: 33,
  PageUp: 34, "[": 34, PageDown: 35, "]": 35,
  "{": 36, "<": 36, "}": 37, ">": 37,
  j: 38, J: 38, k: 39, K: 39, i: 40, I: 40,
  Home: 41, End: 42, c: 43, C: 43, m: 44, M: 44,
  ArrowUp: 50, ArrowDown: 51,
  F9: 60, F10: 61, F5: 62, o: 63, O: 63, d: 64, D: 64,
};
const BRIX_MODS = { Shift: 1, Ctrl: 2, Alt: 4, Meta: 8 };

function applyTerminalVisibility() {
  if (terminalPane) terminalPane.hidden = !HAS_BRIX ? false : !showTerminal;
  if (terminalToggle) {
    terminalToggle.hidden = !HAS_BRIX;
    terminalToggle.textContent = showTerminal ? "Hide terminal" : "Show terminal";
    terminalToggle.setAttribute("aria-expanded", String(showTerminal));
  }
}

function setView(view) {
  const next = !HAS_BRIX || view === "terminal" ? "terminal" : "brix";
  if (next === "terminal" && !showTerminal) {
    showTerminal = true;
    storePref("terminal", "1");
    applyTerminalVisibility();
  }
  if (workspace) workspace.dataset.view = next;
  if (tabBrix) tabBrix.setAttribute("aria-selected", String(next === "brix"));
  if (tabTerminal) tabTerminal.setAttribute("aria-selected", String(next === "terminal"));
  if (next === "terminal") applyFit();
}

if (tabBrix) tabBrix.addEventListener("click", () => setView("brix"));
if (tabTerminal) tabTerminal.addEventListener("click", () => setView("terminal"));
if (terminalToggle) {
  terminalToggle.addEventListener("click", () => {
    showTerminal = !showTerminal;
    storePref("terminal", showTerminal ? "1" : "0");
    applyTerminalVisibility();
    if (!showTerminal && workspace && workspace.dataset.view === "terminal") {
      setView("brix");
    }
    applyFit();
  });
}
applyTerminalVisibility();

function updateBrixMeta() {
  if (!brixMeta || !brixAvailable) return;
  const size = `${brixFbW}×${brixFbH}`;
  brixMeta.textContent = brixHasFrame
    ? `${size} · live · ${BRIX_TARGET_FPS} fps · click to focus`
    : `${size} · waiting for frame`;
}

function hasBrixExports(exports) {
  return Boolean(
    exports &&
      typeof exports.linux_brix_fb_ptr === "function" &&
      typeof exports.linux_brix_fb_width === "function" &&
      typeof exports.linux_brix_fb_height === "function" &&
      typeof exports.linux_brix_fb_stride === "function" &&
      typeof exports.linux_brix_fb_seq === "function",
  );
}

function disableBrix() {
  brixAvailable = false;
  brixImage = null;
  brixLastSeq = null;
  brixHasFrame = false;
  if (brixPane) brixPane.hidden = true;
  if (viewTabs) viewTabs.hidden = true;
  setView("terminal");
}

function initBrix() {
  if (!HAS_BRIX) {
    disableBrix();
    return false;
  }
  if (!wasm || !hasBrixExports(wasm)) {
    console.info("Brix framebuffer exports are absent; hiding the Brix pane");
    disableBrix();
    return false;
  }
  if (!brixCanvas || !brixCtx || typeof brixCtx.createImageData !== "function") {
    disableBrix();
    return false;
  }
  const width = Number(wasm.linux_brix_fb_width()) || 0;
  const height = Number(wasm.linux_brix_fb_height()) || 0;
  const stride = Number(wasm.linux_brix_fb_stride()) || 0;
  if (
    width <= 0 ||
    height <= 0 ||
    width > 8192 ||
    height > 8192 ||
    stride < width * 4
  ) {
    console.warn(`Brix framebuffer has invalid geometry ${width}x${height} stride ${stride}`);
    disableBrix();
    return false;
  }
  brixFbW = width;
  brixFbH = height;
  brixFbStride = stride;
  brixAvailable = true;
  brixLastSeq = null;
  brixHasFrame = false;
  brixLastPresentAt = 0;
  brixPendingMove = null;
  brixLastMoveAt = 0;
  brixCanvas.width = width;
  brixCanvas.height = height;
  brixImage = brixCtx.createImageData(width, height);
  if (brixPane) brixPane.hidden = false;
  if (viewTabs) viewTabs.hidden = false;
  if (brixPlaceholder) {
    brixPlaceholder.hidden = false;
    brixPlaceholder.textContent = "waiting for Brix…";
  }
  updateBrixMeta();
  setView("brix");
  renderBrix();
  return true;
}

function resetBrix() {
  if (!brixAvailable) return;
  brixLastSeq = null;
  brixHasFrame = false;
  brixLastPresentAt = 0;
  brixPendingMove = null;
  brixLastMoveAt = 0;
  if (brixPlaceholder) {
    brixPlaceholder.hidden = false;
    brixPlaceholder.textContent = "waiting for Brix…";
  }
  updateBrixMeta();
}

function hasNonZeroBytes(bytes) {
  for (let i = 0; i < bytes.length; i += 1) {
    if (bytes[i] !== 0) return true;
  }
  return false;
}

function pushBrixHostTime(now) {
  if (!HAS_BRIX || !wasm || typeof wasm.linux_brix_host_time_ms !== "function") return;
  wasm.linux_brix_host_time_ms(Math.floor(now) >>> 0);
}

function renderBrix(now = performance.now()) {
  if (!brixAvailable || !wasm || !mem || !brixCtx || !brixImage) return false;
  let seq;
  try {
    seq = wasm.linux_brix_fb_seq() >>> 0;
  } catch {
    return false;
  }
  if (seq === brixLastSeq) return false;
  // Host-side presentation target: coalesce guest updates to 10 fps. Leave
  // brixLastSeq unchanged while waiting so the latest committed frame is
  // picked up on the next interval instead of uploading every intermediate.
  if (now - brixLastPresentAt < BRIX_FRAME_MS) return false;
  brixLastSeq = seq;

  const ptr = wasm.linux_brix_fb_ptr() >>> 0;
  const width = brixFbW;
  const height = brixFbH;
  const stride = brixFbStride;
  const rowBytes = width * 4;
  const bytesNeeded = stride * (height - 1) + rowBytes;
  if (ptr + bytesNeeded > mem.buffer.byteLength) return false;
  const src = new Uint8Array(mem.buffer, ptr, bytesNeeded);
  const contiguous = stride === rowBytes;

  if (!brixHasFrame) {
    let nonEmpty = false;
    if (contiguous) {
      nonEmpty = hasNonZeroBytes(src);
    } else {
      for (let y = 0; y < height; y += 1) {
        if (hasNonZeroBytes(src.subarray(y * stride, y * stride + rowBytes))) {
          nonEmpty = true;
          break;
        }
      }
    }
    if (!nonEmpty) return false;
  }

  if (contiguous) {
    brixImage.data.set(src);
  } else {
    for (let y = 0; y < height; y += 1) {
      brixImage.data.set(
        src.subarray(y * stride, y * stride + rowBytes),
        y * rowBytes,
      );
    }
  }
  brixCtx.putImageData(brixImage, 0, 0);
  brixLastPresentAt = now;
  if (!brixHasFrame) {
    brixHasFrame = true;
    if (brixPlaceholder) brixPlaceholder.hidden = true;
    updateBrixMeta();
  }
  return true;
}

function flushBrixPointerMove(now = performance.now(), force = false) {
  if (!brixAvailable || !brixPendingMove || !running || asleep) return false;
  if (!force && now - brixLastMoveAt < BRIX_FRAME_MS) return false;
  const point = brixPendingMove;
  brixPendingMove = null;
  brixLastMoveAt = now;
  return pushBrixInput(2, 0, 0, point.x, point.y);
}

function pushBrixInput(kind, mods = 0, code = 0, x = 0, y = 0) {
  if (
    !brixAvailable ||
    !running ||
    !wasm ||
    typeof wasm.linux_brix_input_push !== "function"
  ) {
    return false;
  }
  wakeFromSleep();
  lastInputAt = performance.now();
  wasm.linux_brix_input_push(kind, mods, code, x, y);
  wake();
  return true;
}

function brixMods(event) {
  return (
    (event.shiftKey ? BRIX_MODS.Shift : 0) |
    (event.ctrlKey ? BRIX_MODS.Ctrl : 0) |
    (event.altKey ? BRIX_MODS.Alt : 0) |
    (event.metaKey ? BRIX_MODS.Meta : 0)
  );
}

function brixPoint(event) {
  const rect = brixCanvas.getBoundingClientRect();
  const width = brixFbW || 800;
  const height = brixFbH || 600;
  if (rect.width <= 0 || rect.height <= 0) return { x: 0, y: 0 };
  const x = Math.floor(((event.clientX - rect.left) / rect.width) * width);
  const y = Math.floor(((event.clientY - rect.top) / rect.height) * height);
  return {
    x: Math.max(0, Math.min(width - 1, x)),
    y: Math.max(0, Math.min(height - 1, y)),
  };
}

if (brixCanvas) {
  brixCanvas.addEventListener("keydown", (event) => {
    if (!brixAvailable) return;
    const code = BRIX_KEY_CODES[event.key];
    if (code === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    pushBrixInput(1, brixMods(event), code, 0, 0);
  });
  brixCanvas.addEventListener("pointerdown", (event) => {
    if (!brixAvailable || (event.pointerType === "mouse" && event.button !== 0)) return;
    event.preventDefault();
    try {
      brixCanvas.focus({ preventScroll: true });
    } catch {
      brixCanvas.focus();
    }
    const { x, y } = brixPoint(event);
    // Deliver the latest hover position before the click so the guest has the
    // matching focus state, then keep the click itself immediate.
    brixPendingMove = { x, y };
    flushBrixPointerMove(performance.now(), true);
    pushBrixInput(3, 0, 0, x, y);
  });
  brixCanvas.addEventListener("pointermove", (event) => {
    if (!brixAvailable || !running || asleep) return;
    const { x, y } = brixPoint(event);
    brixPendingMove = { x, y };
    if (performance.now() - brixLastMoveAt >= BRIX_FRAME_MS) {
      flushBrixPointerMove();
    } else if (!idleTimer) {
      schedule();
    }
  });
  brixCanvas.addEventListener("pointerleave", () => {
    if (!brixAvailable) return;
    brixPendingMove = null;
    pushBrixInput(4, 0, 0, 0, 0);
  });
}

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
  url.searchParams.delete("clock");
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
  const pane = stage.parentElement;
  const paneWidth = pane ? pane.clientWidth : 0;
  const availableWidth = paneWidth > 0 ? paneWidth : Math.min(window.innerWidth - 32, 1040);
  const maxW = Math.max(200, Math.min(availableWidth, 1040));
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

// Move Ethernet frames between the wasm virtio-net device and the JS
// fetch-backed user-mode network. RX frames are retried until the guest has a
// virtio RX buffer available (rather than silently dropping them).
function serviceNetwork() {
  if (!NET_ENABLED || !net || !wasm) return;
  let netActivity = false;
  for (let i = 0; i < 64; i += 1) {
    const len = wasm.linux_net_take_tx();
    if (len <= 0) break;
    const frame = bytesView(wasm.scratch_ptr(), len).slice();
    net.handleTxFrame(frame);
    netActivity = true;
  }
  const frames = net.poll();
  if (frames.length) {
    netRxPending.push(...frames);
    netActivity = true;
  }
  while (netRxPending.length) {
    const frame = netRxPending[0];
    if (frame.length > wasm.scratch_cap()) {
      netRxPending.shift();
      continue;
    }
    bytesView(wasm.scratch_ptr(), frame.length).set(frame);
    const rc = wasm.linux_net_push_rx(frame.length);
    if (rc === 1) {
      netRxPending.shift();
      netActivity = true;
      continue;
    }
    if (rc === 0) break;
    netRxPending.shift();
  }
  if (netActivity) lastNetAt = performance.now();
}

async function boot() {
  setStatus("loading machine…");
  const wasmBytes = await fetchBytes(`./linux-machine.wasm?v=${ASSET_VERSION}`, "wasm");
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  wasm = instance.exports;
  mem = wasm.memory;
  if (!mem) throw new Error("wasm module did not export memory");

  booted = false;
  asleep = false;
  updateSleepUI();

  const snapshots = snapshotIsSupported();
  if (snapshotButton) snapshotButton.disabled = !snapshots;
  if (clearSnapshotButton) clearSnapshotButton.disabled = !snapshots;
  if (!snapshots) console.info("snapshots are unavailable or disabled for this mode/RAM tier");

  // A restored snapshot already owns the guest terminal, CPU, and RAM. Try it
  // before creating the Runner or touching blob staging buffers. The wasm
  // allocator grows linear memory on demand now, so snapshot.js grows memory to
  // the recorded size before copying the saved image in.
  if (snapshots) {
    try {
      setStatus("checking saved snapshot…");
      if (await tryRestoreSnapshot(wasm, snapshotMeta())) {
        mem = wasm.memory;
        initBrix();
        running = true;
        booted = true;
        asleep = false;
        updateSleepUI();
        resetBrix();
        // A restored terminal may arrive with its dirty flag clear; toggle the
        // cursor once so term_render repaints the whole visible screen.
        if (typeof wasm.term_blink === "function") wasm.term_blink(1);
        syncCanvas();
        blit();
        renderBrix();
        lastOutputAt = lastInputAt = performance.now();
        lastOutputSeq = wasm.linux_output_seq?.() ?? 0;
        setStatus("restored snapshot · click the terminal and type", true);
        statusHoldUntil = performance.now() + 6000;
        startCursorBlink();
        schedule();
        return;
      }
    } catch (error) {
      console.info(`snapshot restore skipped: ${error.message || error}`);
      setStatus("snapshot restore failed; cold booting…");
    }
  }

  // Configure machine/guest RAM before any other export lazily constructs the
  // wasm Runner, so the allocator grows linear memory for the selected tier.
  if (typeof wasm.linux_set_ram_mb !== "function") {
    throw new Error("wasm module has no linux_set_ram_mb export");
  }
  const ramRc = wasm.linux_set_ram_mb(ramMb);
  if (ramRc !== 0) throw new Error(`linux_set_ram_mb(${ramMb}) returned ${ramRc}`);

  if (typeof wasm.linux_set_time_scale !== "function") {
    throw new Error("wasm module has no linux_set_time_scale export");
  }
  const timeRc = wasm.linux_set_time_scale(TIME_SCALE_NS);
  if (timeRc !== 0) throw new Error(`linux_set_time_scale returned ${timeRc}`);

  initBrix();

  if (NET_ENABLED) {
    if (
      typeof wasm.linux_net_install !== "function" ||
      typeof wasm.linux_net_take_tx !== "function" ||
      typeof wasm.linux_net_push_rx !== "function"
    ) {
      throw new Error("wasm module has no browser network bridge");
    }
    const netRc = wasm.linux_net_install();
    if (netRc !== 0) throw new Error(`linux_net_install returned ${netRc}`);
    net = new UserNet({
      baseUrl: location.origin,
      onActivity: () => {
        lastNetAt = performance.now();
        if (running) wake();
      },
    });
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
  // web/linux/share.bin; a deployed build without it keeps the built-in DemoFs
  // (README + hello.txt).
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
    variant: VARIANT_KEY,
    kernel: KERNEL_KEY,
    ram: ramMb,
    clock: SNAPSHOT_CLOCK_KEY,
    size: sizeKey,
    assetVersion: ASSET_VERSION,
  };
}

function snapshotIsSupported() {
  if (OPENCODE || IS_ALPINE || ramMb > 128) return false;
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
    setStatus("wait for the guest console before taking a snapshot");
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
  // Brix initramfs archives launch the Lodolite System Manager from
  // /mnt/share/lodolite-loader on ttyAMA0; the generic variant boots straight
  // to the BusyBox `~ #` prompt. Keep accepting either console.
  if (text.includes("Lodolite System Manager")) return true;
  const lines = text.split("\n").map((line) => line.trimEnd());
  while (lines.length && lines[lines.length - 1].trim() === "") lines.pop();
  const last = lines.length ? lines[lines.length - 1].trim() : "";
  if (last === "~ #") return true;
  return /(^|\n)\s*~\s*#\s*$/.test(text);
}

function maybeStartOpencode() {
  if (!OPENCODE || !booted || opencodeStarted) return;
  opencodeStarted = true;
  const ui = searchParams.get("ocui") === "plain" ? "plain" : "tui";
  const cmd =
    "ifconfig eth0 10.0.2.15 netmask 255.255.255.0 up; " +
    "route add default gw 10.0.2.2 2>/dev/null || true; " +
    "wget -q -T 900 -O /tmp/oc.sh http://10.0.2.2:8765/oc.sh && " +
    "chmod +x /tmp/oc.sh && " +
    `OC_AGENT=1 OC_UI=${ui} OC_TRANSPORT=stream /tmp/oc.sh\r`;
  send(encoder.encode(cmd));
  setStatus("starting oc.sh…", true);
  statusHoldUntil = performance.now() + 6000;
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
  maybeStartOpencode();
}

function pump() {
  if (!running || asleep) return;
  const frameStart = performance.now();
  pushBrixHostTime(frameStart);
  serviceNetwork();

  const seq = wasm.linux_output_seq();
  if (seq !== lastOutputSeq) {
    lastOutputSeq = seq;
    lastOutputAt = frameStart;
  }

  if (!booted) pollBootPrompt(frameStart);

  // Deliver a coalesced pointer move at the 10 fps display cadence; this
  // wakes the machine for the resulting frame if it was idle.
  flushBrixPointerMove(frameStart);

  // Idle throttling only applies once the guest console is up: do not slow a
  // boot that happens to pause for more than two seconds between messages.
  // Network responses wake the guest for CPU-bound oc.sh parsing/redrawing, so
  // keep the full Speed budget after a reply until the next fetch starts (or
  // the grace window expires), even if no UART output appears yet.
  const lastActivity = Math.max(lastOutputAt, lastInputAt, lastNetAt);
  const waitingOnFetch = Boolean(net && net.waitingOnFetch && net.waitingOnFetch());
  const processingReply = lastNetAt > 0 && frameStart - lastNetAt < NET_REPLY_BUSY_MS;
  // Only idle-throttle when the guest is actually waiting at an interactive
  // prompt (oc.sh keeps its own TUI pacing). Long CPU-bound commands such as
  // apk decompression can go minutes without UART/network output while the
  // terminal is not at a shell prompt; throttling those makes the page look
  // hung (1M steps/s instead of ~30M/s).
  const quietCandidate = booted && frameStart - lastActivity > IDLE_AFTER_MS;
  const canIdle = OPENCODE || !quietCandidate || sawShellPrompt();
  if (
    quietCandidate &&
    canIdle &&
    !(net && net.needsAttention()) &&
    !(processingReply && !waitingOnFetch)
  ) {
    serviceNetwork();
    wasm.linux_run(IDLE_STEP);
    serviceNetwork();
    blit();
    renderBrix(frameStart);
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
    serviceNetwork();
    status = wasm.linux_run(chunk);
    serviceNetwork();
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
  renderBrix(now);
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
  if (event.target === brixCanvas || document.activeElement === brixCanvas) return;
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
  if (event.target === brixCanvas || document.activeElement === brixCanvas) return;
  if (!running) return;
  const text = event.clipboardData?.getData("text");
  if (!text) return;
  event.preventDefault();
  pasteText(text);
});

updateSleepUI();

boot().catch((error) => {
  console.error(error);
  running = false;
  asleep = false;
  updateSleepUI();
  disableBrix();
  setStatus("failed to start");
  faultEl.textContent = String(error.message || error);
});
