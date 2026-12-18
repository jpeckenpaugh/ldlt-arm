//! Brix host framebuffer/input bridge layered over the existing 9P share.
//!
//! The guest Brix runner writes a full 800x600 RGBA8888 framebuffer to
//! `/mnt/share/.brix-fb` and polls 16-byte input records from
//! `/mnt/share/.brix-input`.  `BrixFs` wraps the read-only `ArchiveFs` (or
//! `DemoFs`) backend and adds those two hidden root entries while leaving every
//! real share file and directory entry untouched.
//!
//! The framebuffer and input ring live in wasm linear memory behind stable
//! static addresses; `lib.rs` exports them to the browser page.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicU32, Ordering};

use ldlt_arm_linux::ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

pub const BRIX_FB_WIDTH: u32 = 800;
pub const BRIX_FB_HEIGHT: u32 = 600;
pub const BRIX_FB_BYTES_PER_PIXEL: usize = 4;
pub const BRIX_FB_STRIDE: usize = BRIX_FB_WIDTH as usize * BRIX_FB_BYTES_PER_PIXEL;
pub const BRIX_FB_SIZE: usize = BRIX_FB_STRIDE * BRIX_FB_HEIGHT as usize;

const INPUT_RECORD_LEN: usize = 16;
const INPUT_QUEUE_CAP: usize = 64;

/// Entry handles for the two virtual root files.  Backends number real
/// entries from 1 (ArchiveFs caps archives at 1M entries), so these sentinels
/// cannot collide with a share entry.
const FB_ENTRY: Entry = Entry(0xFFFF_FFF0);
const INPUT_ENTRY: Entry = Entry(0xFFFF_FFF1);

static mut BRIX_FB: [u8; BRIX_FB_SIZE] = [0; BRIX_FB_SIZE];
static FB_SEQ: AtomicU32 = AtomicU32::new(0);

/// Fixed-size ring of encoded 16-byte input records.  Keeping the queue as a
/// plain static array avoids allocation in the wasm FFI path and guarantees
/// the bounded drop-oldest behavior.
static mut INPUT_QUEUE: [[u8; INPUT_RECORD_LEN]; INPUT_QUEUE_CAP] =
    [[0; INPUT_RECORD_LEN]; INPUT_QUEUE_CAP];
static mut INPUT_HEAD: usize = 0;
static mut INPUT_LEN: usize = 0;
/// Most recently popped 16-byte record, used for continuation reads at a
/// non-zero offset within the fixed-size pseudo-file.
static mut INPUT_CURRENT: [u8; INPUT_RECORD_LEN] = [0; INPUT_RECORD_LEN];

pub fn fb_ptr() -> *const u8 {
    addr_of!(BRIX_FB) as *const u8
}

pub fn fb_width() -> u32 {
    BRIX_FB_WIDTH
}

pub fn fb_height() -> u32 {
    BRIX_FB_HEIGHT
}

pub fn fb_stride() -> u32 {
    BRIX_FB_STRIDE as u32
}

pub fn fb_seq() -> u32 {
    FB_SEQ.load(Ordering::Relaxed)
}

/// Clear the framebuffer, drop queued input, and reset the sequence counter.
/// Called when a new guest boot starts.
pub fn reset() {
    unsafe {
        core::ptr::write_bytes(addr_of!(BRIX_FB) as *mut u8, 0, BRIX_FB_SIZE);
        core::ptr::write_bytes(addr_of!(INPUT_CURRENT) as *mut u8, 0, INPUT_RECORD_LEN);
        *addr_of_mut!(INPUT_HEAD) = 0;
        *addr_of_mut!(INPUT_LEN) = 0;
    }
    FB_SEQ.store(0, Ordering::Relaxed);
}

/// Encode one input record and enqueue it, dropping the oldest record if the
/// queue is already full.
pub fn input_push(kind: i32, mods: i32, code: i32, x: i32, y: i32) {
    let mut record = [0u8; INPUT_RECORD_LEN];
    record[0] = kind as u8;
    record[1] = mods as u8;
    record[2..4].copy_from_slice(&(code as i16).to_le_bytes());
    record[4..8].copy_from_slice(&x.to_le_bytes());
    record[8..12].copy_from_slice(&y.to_le_bytes());
    // bytes 12..16 stay zero (reserved)

    // SAFETY: wasm32 is single-threaded and all indexing is bounded by the
    // static ring capacity.
    unsafe {
        let queue = &mut *addr_of_mut!(INPUT_QUEUE);
        let head = *addr_of!(INPUT_HEAD);
        let len = *addr_of!(INPUT_LEN);
        if len == INPUT_QUEUE_CAP {
            // Queue is full: overwrite the oldest slot and advance head.
            queue[head] = record;
            *addr_of_mut!(INPUT_HEAD) = (head + 1) % INPUT_QUEUE_CAP;
        } else {
            let tail = (head + len) % INPUT_QUEUE_CAP;
            queue[tail] = record;
            *addr_of_mut!(INPUT_LEN) = len + 1;
        }
    }
}

/// Pop one input record, or return an all-zero record when the queue is empty.
fn input_pop() -> [u8; INPUT_RECORD_LEN] {
    // SAFETY: single-threaded wasm; head/len are maintained in range.
    unsafe {
        let head = *addr_of!(INPUT_HEAD);
        let len = *addr_of!(INPUT_LEN);
        if len == 0 {
            return [0u8; INPUT_RECORD_LEN];
        }
        let record = (*addr_of!(INPUT_QUEUE))[head];
        *addr_of_mut!(INPUT_HEAD) = (head + 1) % INPUT_QUEUE_CAP;
        *addr_of_mut!(INPUT_LEN) = len - 1;
        record
    }
}

fn read_input(offset: u64, count: u32) -> Vec<u8> {
    if count == 0 || offset >= INPUT_RECORD_LEN as u64 {
        return Vec::new();
    }
    let start = offset as usize;
    let wanted = (count as usize).min(INPUT_RECORD_LEN - start);
    // Offset 0 starts a new record (the guest polls with pread at 0); later
    // offsets continue that record instead of consuming another queued event.
    // SAFETY: single-threaded wasm and starts are bounded by INPUT_RECORD_LEN.
    let record = unsafe {
        if offset == 0 {
            let rec = input_pop();
            *addr_of_mut!(INPUT_CURRENT) = rec;
            rec
        } else {
            *addr_of!(INPUT_CURRENT)
        }
    };
    record[start..start + wanted].to_vec()
}

fn write_fb(offset: u64, data: &[u8]) -> Result<u32, Errno> {
    if offset >= BRIX_FB_SIZE as u64 {
        return Err(Errno::Inval);
    }
    let start = offset as usize;
    let count = data.len().min(BRIX_FB_SIZE - start);
    if count == 0 {
        return Ok(0);
    }
    // SAFETY: `start + count <= BRIX_FB_SIZE` checked above.
    unsafe {
        let fb = &mut *addr_of_mut!(BRIX_FB);
        fb[start..start + count].copy_from_slice(&data[..count]);
    }
    // Wrapping counter: each successful write advances the sequence the page
    // watches to know when to re-blit the static framebuffer.
    FB_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(count as u32)
}

fn is_fb(entry: Entry) -> bool {
    entry == FB_ENTRY
}

fn is_input(entry: Entry) -> bool {
    entry == INPUT_ENTRY
}

fn is_virtual(entry: Entry) -> bool {
    is_fb(entry) || is_input(entry)
}

fn is_virtual_name(name: &[u8]) -> bool {
    name == b".brix-fb" || name == b".brix-input"
}

/// Host filesystem wrapper that adds the Brix pseudo-files at the share root.
pub struct BrixFs {
    inner: Box<dyn HostFs>,
}

impl BrixFs {
    pub fn new(inner: Box<dyn HostFs>) -> Self {
        Self { inner }
    }
}

impl HostFs for BrixFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        self.inner.root()
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        match name {
            b".brix-fb" if dir == self.inner.root()? => Ok(FB_ENTRY),
            b".brix-input" if dir == self.inner.root()? => Ok(INPUT_ENTRY),
            _ => self.inner.lookup(dir, name),
        }
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        if is_fb(entry) {
            return Ok(Meta {
                is_dir: false,
                size: BRIX_FB_SIZE as u64,
                mtime_ms: 0,
                mode: 0o666,
            });
        }
        if is_input(entry) {
            return Ok(Meta {
                is_dir: false,
                size: INPUT_RECORD_LEN as u64,
                mtime_ms: 0,
                mode: 0o444,
            });
        }
        self.inner.meta(entry)
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        if is_fb(entry) {
            // Write-only framebuffer pseudo-file.
            return Err(Errno::NotSupported);
        }
        if is_input(entry) {
            return Ok(read_input(offset, count));
        }
        self.inner.read(entry, offset, count)
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        if is_fb(entry) {
            return write_fb(offset, data);
        }
        if is_input(entry) {
            return Err(Errno::NotSupported);
        }
        self.inner.write(entry, offset, data)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        if is_virtual(entry) {
            return Err(Errno::NotDir);
        }
        // Add the Brix virtual files as ordinary root dotfiles: normal `ls`
        // hides them, `ls -a` shows them, and every real share entry is
        // preserved unchanged.
        let mut entries = self.inner.read_dir(entry)?;
        if entry == self.inner.root()? {
            if !entries.iter().any(|de| de.name == b".brix-fb") {
                entries.push(DirEntry {
                    name: b".brix-fb".to_vec(),
                    entry: FB_ENTRY,
                });
            }
            if !entries.iter().any(|de| de.name == b".brix-input") {
                entries.push(DirEntry {
                    name: b".brix-input".to_vec(),
                    entry: INPUT_ENTRY,
                });
            }
        }
        Ok(entries)
    }

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        if is_virtual_name(name) && dir == self.inner.root()? {
            return Err(Errno::Exists);
        }
        self.inner.create(dir, name, is_dir)
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        if is_virtual(entry) {
            return Err(Errno::NotSupported);
        }
        self.inner.remove(entry)
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        if is_virtual_name(old) {
            return Err(Errno::NotSupported);
        }
        if is_virtual_name(new) && dir == self.inner.root()? {
            return Err(Errno::Exists);
        }
        self.inner.rename(dir, old, new)
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        if is_virtual(entry) {
            // The pseudo-files have fixed logical sizes; opening with O_TRUNC
            // (for example shell redirection to `.brix-fb`) is a no-op.
            return Ok(entry);
        }
        self.inner.truncate(entry)
    }

    fn now_ms(&self) -> u32 {
        self.inner.now_ms()
    }
}
