// Full-machine snapshots for the /linux/ page.
//
// The wasm module owns everything: guest RAM, CPU, devices, 9P/ArchiveFs, the
// terminal grid, time/steps, and its clocks all live in linear memory plus wasm
// globals. A running instance therefore snapshots as one contiguous
// `memory.buffer` copy. Restoring that copy into a freshly instantiated
// instance of the same module resumes a booted guest without replaying the
// kernel boot.
//
// The caller must pause `linux_run` while capturing. Snapshotting a machine
// mid-slice would tear guest memory; this module cannot suspend the CPU itself.

const DB_NAME = "brix-linux";
const STORE_NAME = "snapshots";
const FORMAT_VERSION = 1;

const META_FIELDS = ["variant", "kernel", "ram", "clock", "size", "assetVersion"];

let dbPromise = null;

function hasIndexedDB() {
  try {
    return typeof indexedDB !== "undefined" && indexedDB !== null;
  } catch {
    return false;
  }
}

function hasCompression() {
  return (
    typeof CompressionStream === "function" &&
    typeof DecompressionStream === "function" &&
    typeof Blob === "function" &&
    typeof Blob.prototype.stream === "function" &&
    typeof Response === "function"
  );
}

/** True when the browser can compress, decompress, and persist snapshots. */
export function snapshotSupported() {
  return hasIndexedDB() && hasCompression();
}

function normalizeMeta(meta) {
  if (!meta || typeof meta !== "object") {
    throw new Error("snapshot meta is required");
  }
  const out = {};
  for (const field of META_FIELDS) {
    const value = meta[field];
    if (value === undefined || value === null || value === "") {
      throw new Error(`snapshot meta.${field} is required`);
    }
    out[field] = String(value);
  }
  return out;
}

function snapshotKey(meta) {
  const normalized = normalizeMeta(meta);
  return [`v${FORMAT_VERSION}`, ...META_FIELDS.map((field) => normalized[field])].join(":");
}

function metaMatches(stored, meta) {
  if (!stored || typeof stored !== "object") return false;
  for (const field of META_FIELDS) {
    if (String(stored[field]) !== meta[field]) return false;
  }
  return true;
}

function describeError(error) {
  if (!error) return "unknown error";
  const name = error.name ? `${error.name}: ` : "";
  return `${name}${error.message || String(error)}`;
}

function snapshotError(action, error) {
  const wrapped = new Error(`snapshot ${action} failed: ${describeError(error)}`);
  wrapped.cause = error;
  return wrapped;
}

function openDb() {
  if (!snapshotSupported()) {
    return Promise.reject(
      new Error("snapshots need IndexedDB and CompressionStream support"),
    );
  }
  if (dbPromise) return dbPromise;

  dbPromise = new Promise((resolve, reject) => {
    let request;
    try {
      request = indexedDB.open(DB_NAME, 1);
    } catch (error) {
      reject(error);
      return;
    }
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE_NAME)) {
        db.createObjectStore(STORE_NAME);
      }
    };
    request.onsuccess = () => {
      const db = request.result;
      // Another tab upgraded or deleted the database: drop the cache so the
      // next call reopens instead of using a closed handle.
      db.onversionchange = () => {
        db.close();
        dbPromise = null;
      };
      db.onclose = () => {
        dbPromise = null;
      };
      resolve(db);
    };
    request.onerror = () => reject(request.error || new Error("IndexedDB open failed"));
    request.onblocked = () => {
      // Keep waiting; the open request may still succeed once the other tab
      // closes its connection.
    };
  }).catch((error) => {
    dbPromise = null;
    throw error;
  });

  return dbPromise;
}

function idbGet(key) {
  return openDb().then(
    (db) =>
      new Promise((resolve, reject) => {
        let tx;
        try {
          tx = db.transaction(STORE_NAME, "readonly");
        } catch (error) {
          reject(error);
          return;
        }
        const request = tx.objectStore(STORE_NAME).get(key);
        request.onsuccess = () => resolve(request.result);
        request.onerror = () =>
          reject(request.error || new Error("IndexedDB read failed"));
      }),
  );
}

function idbPut(key, value) {
  return openDb().then(
    (db) =>
      new Promise((resolve, reject) => {
        let tx;
        try {
          tx = db.transaction(STORE_NAME, "readwrite");
        } catch (error) {
          reject(error);
          return;
        }
        // Quota failures can abort the transaction after the request succeeds,
        // so resolve only on `complete`.
        tx.oncomplete = () => resolve();
        tx.onerror = () =>
          reject(tx.error || new Error("IndexedDB write failed"));
        tx.onabort = () =>
          reject(tx.error || new Error("IndexedDB write aborted"));
        try {
          tx.objectStore(STORE_NAME).put(value, key);
        } catch (error) {
          try {
            tx.abort();
          } catch {
            // already aborted
          }
          reject(error);
        }
      }),
  );
}

function idbDelete(key) {
  return openDb().then(
    (db) =>
      new Promise((resolve, reject) => {
        let tx;
        try {
          tx = db.transaction(STORE_NAME, "readwrite");
        } catch (error) {
          reject(error);
          return;
        }
        tx.oncomplete = () => resolve();
        tx.onerror = () =>
          reject(tx.error || new Error("IndexedDB delete failed"));
        tx.onabort = () =>
          reject(tx.error || new Error("IndexedDB delete aborted"));
        try {
          tx.objectStore(STORE_NAME).delete(key);
        } catch (error) {
          try {
            tx.abort();
          } catch {
            // already aborted
          }
          reject(error);
        }
      }),
  );
}

function idbClear() {
  return openDb().then(
    (db) =>
      new Promise((resolve, reject) => {
        let tx;
        try {
          tx = db.transaction(STORE_NAME, "readwrite");
        } catch (error) {
          reject(error);
          return;
        }
        tx.oncomplete = () => resolve();
        tx.onerror = () =>
          reject(tx.error || new Error("IndexedDB clear failed"));
        tx.onabort = () =>
          reject(tx.error || new Error("IndexedDB clear aborted"));
        try {
          tx.objectStore(STORE_NAME).clear();
        } catch (error) {
          try {
            tx.abort();
          } catch {
            // already aborted
          }
          reject(error);
        }
      }),
  );
}

async function discard(key) {
  try {
    await idbDelete(key);
  } catch {
    // A stale record that cannot be deleted is still ignored.
  }
}

function memoryBuffer(wasm) {
  const buffer = wasm && wasm.memory && wasm.memory.buffer;
  if (!buffer) throw new Error("wasm instance does not export memory");
  return buffer;
}

/**
 * Capture the whole linear memory of a paused machine and persist it,
 * gzip-compressed, in IndexedDB.
 *
 * Returns the stored (compressed) byte count and the save timestamp.
 */
export async function captureSnapshot(wasm, meta) {
  if (!snapshotSupported()) {
    throw new Error(
      "snapshot capture is unavailable: this browser lacks IndexedDB or CompressionStream",
    );
  }

  const normalized = normalizeMeta(meta);
  const key = snapshotKey(normalized);
  const savedAt = Date.now();

  let byteLength = 0;
  let compressed = null;
  try {
    const buffer = memoryBuffer(wasm);
    byteLength = buffer.byteLength;

    // Blob copies the bytes once; the Uint8Array view is released immediately
    // so the raw 292 MB host copy is not retained during compression. The
    // uncompressed Blob is released as soon as the compressed Blob exists.
    let rawView = new Uint8Array(buffer);
    let raw = new Blob([rawView]);
    rawView = null;

    const stream = raw.stream().pipeThrough(new CompressionStream("gzip"));
    compressed = await new Response(stream).blob();
    raw = null;
  } catch (error) {
    throw snapshotError("capture", error);
  }

  const record = {
    format: FORMAT_VERSION,
    key,
    meta: normalized,
    byteLength,
    compressedBytes: compressed.size,
    savedAt,
    data: compressed,
  };

  try {
    await idbPut(key, record);
  } catch (error) {
    throw snapshotError("save", error);
  }

  return { bytes: compressed.size, savedAt };
}

/**
 * Restore a snapshot into a freshly instantiated wasm instance, before any
 * linux_load/linux_boot/linux_run call. Returns false when no exact snapshot
 * exists, the record is stale/corrupt, or the browser cannot restore.
 */
export async function tryRestoreSnapshot(wasm, meta) {
  if (!snapshotSupported()) return false;

  let normalized;
  let key;
  try {
    normalized = normalizeMeta(meta);
    key = snapshotKey(normalized);
  } catch {
    return false;
  }

  let record;
  try {
    record = await idbGet(key);
  } catch {
    // IndexedDB unavailable, blocked, or corrupt: fall back to a cold boot.
    return false;
  }

  if (!record) return false;

  if (
    record.format !== FORMAT_VERSION ||
    record.key !== key ||
    !metaMatches(record.meta, normalized) ||
    typeof record.byteLength !== "number"
  ) {
    await discard(key);
    return false;
  }

  let bytes;
  try {
    if (!record.data || typeof record.data.stream !== "function") {
      throw new Error("snapshot record has no compressed Blob");
    }
    const stream = record.data.stream().pipeThrough(new DecompressionStream("gzip"));
    bytes = new Uint8Array(await new Response(stream).arrayBuffer());
  } catch {
    await discard(key);
    return false;
  }

  let buffer;
  try {
    buffer = memoryBuffer(wasm);
    if (record.byteLength % 65536 !== 0) {
      await discard(key);
      return false;
    }
    const currentPages = buffer.byteLength / 65536;
    const targetPages = record.byteLength / 65536;
    if (targetPages < currentPages) {
      // A fresh instance already grew beyond the snapshot: cannot shrink.
      await discard(key);
      return false;
    }
    if (targetPages > currentPages) {
      try {
        wasm.memory.grow(targetPages - currentPages);
      } catch {
        await discard(key);
        return false;
      }
      buffer = memoryBuffer(wasm);
    }
  } catch {
    return false;
  }

  if (bytes.byteLength !== record.byteLength || bytes.byteLength !== buffer.byteLength) {
    // The module/profile changed or the guest grew its memory since capture.
    // The snapshot cannot map onto this instance.
    await discard(key);
    return false;
  }

  try {
    new Uint8Array(buffer).set(bytes);
  } catch {
    // Detached or otherwise unusable buffer: the caller will cold boot.
    return false;
  }

  return true;
}

/** Delete every stored snapshot. Resolves when the delete is committed. */
export async function clearSnapshots() {
  if (!snapshotSupported()) return;
  try {
    await idbClear();
  } catch (error) {
    throw snapshotError("clear", error);
  }
}
