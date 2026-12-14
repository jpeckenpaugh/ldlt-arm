//! `ldlt-arm-linux-wasm` — boot Linux to a BusyBox shell in the browser.
//!
//! This is the wasm32 sibling of `rbrix --boot`, with the machine's PL011 UART
//! wired straight into `lterm`'s VT100 parser. The JS page only copies the boot
//! blobs into the staging buffer, schedules `linux_run` calls, and blits the
//! framebuffer.
//!
//! ```text
//! linux_asset_ptr()/linux_asset_cap()   staging buffer for one boot blob
//! linux_load(kind, len)                 kind 0=dtb 1=image 2=initramfs
//! linux_load_atags(kind, len)           image/initramfs only (no DTB)
//! linux_set_initramfs_base(addr)        initramfs load address
//!                                       (default 8 MiB; 4.19/2.6 use 16 MiB)
//! linux_set_ram_mb(mb)                  2.6 ATAGS memory size (32..128 MiB)
//! linux_set_time_scale(ns)              guest time per retired instruction
//!                                       (100..1000 ns; default 1000)
//! linux_boot()                          apply the ARM Linux boot protocol
//! linux_boot_atags()                    pre-2.6 style ATAGS boot (no DTB)
//! linux_run(max_steps) -> status        0 budget, 3 fault
//! linux_steps()/linux_pc()/linux_fault()
//! scratch_ptr()/scratch_cap()           JS <-> wasm byte staging
//! share_add_file(path_len, mode, len)   add a file to the live 9P share
//! share_remove(path_len)                remove a share file (or empty dir)
//! share_count()                         number of regular files in the share
//! share_clear()                         reset the share to an empty root
//! term_input(len)/term_paste(len)       keyboard bytes from scratch
//! term_render() -> changed              redraw dirty rows, 1 when blitted
//! term_blink(on)                        cursor blink phase
//! term_text(cap) -> len                 visible screen as UTF-8 in scratch
//! term_fb_ptr()/term_fb_width()/term_fb_height()
//! ```
//!
//! The CPU/machine and the Linux trap loop live in `ldlt-arm-linux`; this crate
//! owns the static arena, terminal, framebuffer, and the C ABI glue. Nothing
//! here uses `std`, a clock, threads, or filesystem access.

#![no_std]
#![allow(static_mut_refs)]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicUsize, Ordering};

use ldlt_arm_linux::ldlt_arm9p::HostFs;
use ldlt_arm_linux::{BlobKind, BootError, RunStatus, Runner, PROFILES};
use lterm::Terminal;

mod mem_fs;

use mem_fs::{MemFs, SharedFs};

const ABI_VERSION: u32 = 1;

/// Guest RAM: matches the 128 MiB machine used by all profiles.
const RAM_SIZE: usize = 128 * 1024 * 1024;
/// Backing arena for the machine's RAM vector, device queues, and the mutable
/// 9P share. 128 MiB goes to guest RAM; a fully populated 48 MiB `share.bin`
/// (which `MemFs` copies out of the static `SHARE` buffer) plus uploads needs
/// the rest. 256 MiB leaves ~80 MiB of headroom while keeping the wasm image
/// comfortably inside browser limits.
const ARENA_SIZE: usize = 256 * 1024 * 1024;
/// One boot blob at a time (the 3.19 Image is ~6.3 MiB, 4.19 needs headroom).
const ASSET_CAP: usize = 24 * 1024 * 1024;
/// Shared staging for keyboard input and screen text.
const SCRATCH_CAP: usize = 64 * 1024;
/// Maximum `share.bin` archive size.
const SHARE_CAP: usize = 48 * 1024 * 1024;

const COLS: usize = 132;
const ROWS: usize = 50;
const SCROLLBACK: usize = 256;
const SCALE: usize = 2;
const FB_W: usize = COLS * 6 * SCALE;
const FB_H: usize = ROWS * 10 * SCALE;

/// Default browser profile: Linux 3.19.8 (DTB).
const DEFAULT_PROFILE: usize = 1;
/// Pre-device-tree profile: Linux 2.6.39.4 (ATAGS).
const ATAGS_PROFILE: usize = 0;

const ASSET_DTB: u32 = 0;
const ASSET_IMAGE: u32 = 1;
const ASSET_INITRAMFS: u32 = 2;

const STATUS_BUDGET: i32 = 0;
const STATUS_FAULT: i32 = 3;

type Term = Terminal<COLS, ROWS, SCROLLBACK>;

#[repr(align(16))]
struct AllocArena(#[allow(dead_code)] [u8; ARENA_SIZE]);
static mut ALLOC_ARENA: AllocArena = AllocArena([0; ARENA_SIZE]);
static ALLOC_NEXT: AtomicUsize = AtomicUsize::new(0);

struct BumpAllocator;

unsafe impl GlobalAlloc for BumpAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align();
        let current = ALLOC_NEXT.load(Ordering::Relaxed);
        let start = match current.checked_add(align - 1) {
            Some(value) => value & !(align - 1),
            None => return core::ptr::null_mut(),
        };
        let end = match start.checked_add(layout.size()) {
            Some(value) if value <= ARENA_SIZE => value,
            _ => return core::ptr::null_mut(),
        };
        ALLOC_NEXT.store(end, Ordering::Relaxed);
        // SAFETY: `start..end` is inside the static arena and the arena base is
        // 16-byte aligned; wasm32 is single-threaded.
        unsafe { (addr_of_mut!(ALLOC_ARENA) as *mut u8).add(start) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let base = addr_of_mut!(ALLOC_ARENA) as usize;
        let start = ptr as usize;
        let end = start.saturating_add(layout.size());
        if start >= base
            && end <= base + ARENA_SIZE
            && end == base + ALLOC_NEXT.load(Ordering::Relaxed)
        {
            ALLOC_NEXT.store(start - base, Ordering::Relaxed);
        }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: BumpAllocator = BumpAllocator;

static mut ASSET: [u8; ASSET_CAP] = [0; ASSET_CAP];
static mut SHARE: [u8; SHARE_CAP] = [0; SHARE_CAP];
static mut SCRATCH: [u8; SCRATCH_CAP] = [0; SCRATCH_CAP];
static mut FB: [u32; FB_W * FB_H] = [0; FB_W * FB_H];
static mut TERM: Term = Terminal::new();

static mut RUNNER: Option<Runner> = None;
/// The one mutable share tree. `host_fs()` and the upload ABI clone the same
/// `Rc`, so new files become visible to the live 9P server without replacing
/// (and resetting) its fids.
static mut FS: Option<SharedFs> = None;

static mut DIRTY: bool = true;
static mut OUTPUT_SEQ: u32 = 0;

/// UART tail, used to spot the BusyBox prompt across chunk boundaries.
static mut TAIL: [u8; 8] = [0; 8];
static mut TAIL_LEN: usize = 0;
/// A browser canvas has no host echo, so once the shell is up we turn the
/// guest's own echo back on (which also restores tty line editing).
static mut ECHO_FIXED: bool = false;

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

// ---------------------------------------------------------------------------
// Static accessors.
// ---------------------------------------------------------------------------

fn fs_handle() -> SharedFs {
    unsafe {
        let slot = &mut *addr_of_mut!(FS);
        if slot.is_none() {
            *slot = Some(SharedFs::new(MemFs::demo()));
        }
        match slot {
            Some(fs) => fs.clone(),
            None => unreachable!(),
        }
    }
}

fn host_fs() -> alloc::boxed::Box<dyn HostFs> {
    alloc::boxed::Box::new(fs_handle())
}

fn new_runner() -> Runner {
    Runner::with_9p(PROFILES[DEFAULT_PROFILE], RAM_SIZE, host_fs(), b"share")
}

/// The lazily constructed shared runner.
fn runner_opt() -> Option<&'static mut Runner> {
    unsafe { (*addr_of_mut!(RUNNER)).as_mut() }
}

fn runner() -> &'static mut Runner {
    if runner_opt().is_none() {
        unsafe {
            *addr_of_mut!(RUNNER) = Some(new_runner());
        }
    }
    match runner_opt() {
        Some(runner) => runner,
        None => unreachable!(),
    }
}

fn install_share() {
    unsafe {
        let slot = &mut *addr_of_mut!(RUNNER);
        match slot {
            Some(runner) => runner.install_9p(host_fs(), b"share"),
            None => *slot = Some(new_runner()),
        }
    }
}

#[inline]
fn term() -> &'static mut Term {
    unsafe { &mut *addr_of_mut!(TERM) }
}

#[inline]
fn framebuffer() -> &'static mut [u32] {
    unsafe { core::slice::from_raw_parts_mut(addr_of_mut!(FB) as *mut u32, FB_W * FB_H) }
}

// ---------------------------------------------------------------------------
// Boot blobs.
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn linux_abi_version() -> u32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn linux_asset_ptr() -> *mut u8 {
    addr_of_mut!(ASSET) as *mut u8
}

#[no_mangle]
pub extern "C" fn linux_asset_cap() -> u32 {
    ASSET_CAP as u32
}

#[no_mangle]
pub extern "C" fn linux_share_ptr() -> *mut u8 {
    addr_of_mut!(SHARE) as *mut u8
}

#[no_mangle]
pub extern "C" fn linux_share_cap() -> u32 {
    SHARE_CAP as u32
}

/// Replace the share tree from a packed `A9FS` archive copied into
/// `linux_share_ptr()`. A zero length (or no archive) resets the built-in
/// `README`/`hello.txt` demo files. The existing `SharedFs` handle is kept, so a
/// running machine observes the new contents; the 9P backend is reinstalled so
/// pre-boot seeding also works when no runner exists yet.
///
/// Returns 0 on success, -1 if `len` exceeds the cap, -2 if the archive is
/// malformed.
#[no_mangle]
pub extern "C" fn linux_share_load(len: u32) -> i32 {
    let len = len as usize;
    if len > SHARE_CAP {
        return -1;
    }
    let fs = if len == 0 {
        MemFs::demo()
    } else {
        let data = unsafe { core::slice::from_raw_parts(addr_of!(SHARE) as *const u8, len) };
        match MemFs::from_archive(data) {
            Ok(fs) => fs,
            Err(()) => return -2,
        }
    };
    fs_handle().reset(fs);
    install_share();
    0
}

/// Add or overwrite a file in the live share.
///
/// `path_len` bytes are read from `scratch_ptr()` and `data_len` bytes from
/// `linux_asset_ptr()`. Paths are relative to the share root (`bin/tool`, not
/// `/bin/tool`) and must not contain empty components or `..`. Intermediate
/// directories are created; `mode` 0 means 0644, while the browser UI passes
/// 0755 for uploaded executables. Returns 0 on success, -1 for a bad length,
/// -2 for an invalid path or filesystem error.
///
/// The machine's 9P backend shares this tree, so the file is immediately
/// readable. Guest attribute caching may hide it briefly: remount the share or
/// run `echo 3 > /proc/sys/vm/drop_caches` if `ls` does not show it.
#[no_mangle]
pub extern "C" fn share_add_file(path_len: u32, mode: u32, data_len: u32) -> i32 {
    let path_len = path_len as usize;
    let data_len = data_len as usize;
    if path_len == 0 || path_len > SCRATCH_CAP || data_len > ASSET_CAP {
        return -1;
    }
    let path = unsafe { core::slice::from_raw_parts(addr_of!(SCRATCH) as *const u8, path_len) };
    let data = unsafe { core::slice::from_raw_parts(addr_of!(ASSET) as *const u8, data_len) };
    match fs_handle().add_file(path, mode, data) {
        Ok(()) => 0,
        Err(()) => -2,
    }
}

/// Remove a file (or an empty directory) from the share. `path_len` bytes are
/// read from `scratch_ptr()`. Returns 0 on success, -1 for a bad length, -2 if
/// the path is missing or not removable.
#[no_mangle]
pub extern "C" fn share_remove(path_len: u32) -> i32 {
    let path_len = path_len as usize;
    if path_len == 0 || path_len > SCRATCH_CAP {
        return -1;
    }
    let path = unsafe { core::slice::from_raw_parts(addr_of!(SCRATCH) as *const u8, path_len) };
    match fs_handle().remove_path(path) {
        Ok(()) => 0,
        Err(()) => -2,
    }
}

/// Number of regular files currently exposed through the share.
#[no_mangle]
pub extern "C" fn share_count() -> u32 {
    fs_handle().file_count()
}

/// Reset the share to an empty root (no files, no demo entries).
#[no_mangle]
pub extern "C" fn share_clear() {
    fs_handle().reset(MemFs::empty());
}

/// Set the guest physical address the initramfs is loaded at. Must be called
/// before `linux_load(2, ..)`/`linux_boot`. Returns 0 on success, -1 if the
/// address is not 4-byte aligned or would overlap the Image/DTB.
#[no_mangle]
pub extern "C" fn linux_set_initramfs_base(addr: u32) -> i32 {
    match runner().set_initramfs_base(addr) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Copy `len` bytes from the staging buffer into guest RAM at the address the
/// blob kind requires. Returns 0 on success, or a negative error.
#[no_mangle]
pub extern "C" fn linux_load(kind: u32, len: u32) -> i32 {
    let len = len as usize;
    if len == 0 || len > ASSET_CAP {
        return -1;
    }
    let data = unsafe { core::slice::from_raw_parts(addr_of_mut!(ASSET) as *const u8, len) };

    let kind = match kind {
        ASSET_DTB => BlobKind::Dtb,
        ASSET_IMAGE => BlobKind::Image,
        ASSET_INITRAMFS => BlobKind::Initramfs,
        _ => return -1,
    };

    match runner().load(kind, data) {
        Ok(()) => 0,
        Err(BootError::DtbTooShort | BootError::DtbBadMagic { .. }) => -2,
        Err(_) => -3,
    }
}

/// ATAGS sibling of [`linux_load`] for pre-device-tree kernels: the image and
/// initramfs load exactly as before, but kind 0 (DTB) is rejected because 2.6
/// has no device tree.
#[no_mangle]
pub extern "C" fn linux_load_atags(kind: u32, len: u32) -> i32 {
    match kind {
        ASSET_IMAGE | ASSET_INITRAMFS => linux_load(kind, len),
        _ => -1,
    }
}

/// Select the guest-visible RAM size for an ATAGS boot. Device-tree kernels get
/// the same value by patching their DTB `mem=` field in JS. Returns 0, or -1 if
/// `mb` is outside 32..=128 or not a multiple of 4.
#[no_mangle]
pub extern "C" fn linux_set_ram_mb(mb: u32) -> i32 {
    match runner().set_ram_mb(mb) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Set how much guest time passes per retired instruction. The default 1000 ns
/// is a 1 MHz guest instruction rate; 100/200/500 ns are 10/5/2 MHz.
#[no_mangle]
pub extern "C" fn linux_set_time_scale(ns: u32) -> i32 {
    match runner().set_time_scale(ns) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

fn prepare_boot() {
    unsafe {
        // Reuse the statically initialised terminal (a 132x50 `Terminal`
        // temporary is large enough to stress the wasm stack). The page
        // reloads for a kernel switch, so the static grid starts blank.
        term().resize(80, 24);
        DIRTY = true;
        OUTPUT_SEQ = 0;
        TAIL = [0; 8];
        TAIL_LEN = 0;
        ECHO_FIXED = false;
    }
}

/// Apply the ARM Linux boot protocol and reset the CPU.
#[no_mangle]
pub extern "C" fn linux_boot() -> i32 {
    prepare_boot();
    let runner = runner();
    runner.set_profile(PROFILES[DEFAULT_PROFILE]);
    match runner.boot() {
        Ok(()) => 0,
        Err(BootError::DtbTooShort | BootError::DtbBadMagic { .. }) => -2,
        Err(_) => -3,
    }
}

/// Boot a pre-device-tree kernel: synthesize the ATAG list and set `r2` to it
/// instead of a DTB.
#[no_mangle]
pub extern "C" fn linux_boot_atags() -> i32 {
    prepare_boot();
    let runner = runner();
    runner.set_profile(PROFILES[ATAGS_PROFILE]);
    match runner.boot() {
        Ok(()) => 0,
        Err(_) => -3,
    }
}

// ---------------------------------------------------------------------------
// Run loop.
// ---------------------------------------------------------------------------

fn feed_host_input(runner: &mut Runner) {
    // Bounded per call; the RX ring holds at most 255 bytes anyway.
    for _ in 0..256 {
        match term().rx_pop() {
            Some(byte) => runner.push_console_input(&[byte]),
            None => break,
        }
    }
}

fn remember_tail(bytes: &[u8]) {
    let tail = unsafe { &mut *addr_of_mut!(TAIL) };
    let mut len = unsafe { *addr_of_mut!(TAIL_LEN) };
    for &byte in bytes {
        if len < tail.len() {
            tail[len] = byte;
            len += 1;
        } else {
            tail.copy_within(1.., 0);
            tail[tail.len() - 1] = byte;
        }
    }
    unsafe {
        *addr_of_mut!(TAIL_LEN) = len;
    }
}

fn tail_contains(needle: &[u8]) -> bool {
    let tail = unsafe { &*addr_of_mut!(TAIL) };
    let len = unsafe { *addr_of_mut!(TAIL_LEN) };
    if needle.len() > len {
        return false;
    }
    (0..=len - needle.len()).any(|offset| &tail[offset..offset + needle.len()] == needle)
}

/// Hand UART output to the terminal. Once the guest prompt shows up, enable
/// guest-side echo so the canvas shows what is being typed.
fn drain_uart(runner: &mut Runner) {
    let mut had_output = false;
    {
        runner.drain_uart(|bytes| {
            had_output = true;
            remember_tail(bytes);
            term().write_bytes(bytes);
            unsafe {
                DIRTY = true;
                OUTPUT_SEQ = OUTPUT_SEQ.wrapping_add(1);
            }
        });
    }

    if had_output && unsafe { !ECHO_FIXED } && tail_contains(b"~ #") {
        unsafe {
            ECHO_FIXED = true;
        }
        // Drop the first prompt line before the injected command runs, so the
        // shell's fresh prompt replaces it instead of stacking on the same row.
        term().write_bytes(b"\r\x1b[2K");
        runner.push_console_input(b"stty echo\r");
    }
}

#[no_mangle]
pub extern "C" fn linux_run(max_steps: u32) -> i32 {
    let Some(runner) = runner_opt() else {
        return STATUS_FAULT;
    };
    if !runner.is_booted() {
        return STATUS_FAULT;
    }

    feed_host_input(runner);

    let status = runner.run(u64::from(max_steps));
    drain_uart(runner);
    match status {
        RunStatus::Budget => STATUS_BUDGET,
        RunStatus::Fault => STATUS_FAULT,
    }
}

#[no_mangle]
pub extern "C" fn linux_steps() -> f64 {
    runner_opt()
        .map(|runner| runner.steps() as f64)
        .unwrap_or(0.0)
}

/// Increments whenever new guest UART bytes reach the terminal.
#[no_mangle]
pub extern "C" fn linux_output_seq() -> u32 {
    unsafe { OUTPUT_SEQ }
}

#[no_mangle]
pub extern "C" fn linux_pc() -> u32 {
    runner_opt().map(|runner| runner.pc()).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn linux_fault() -> u32 {
    runner_opt().map(|runner| runner.fault_code()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Terminal ABI.
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn scratch_ptr() -> *mut u8 {
    addr_of_mut!(SCRATCH) as *mut u8
}

#[no_mangle]
pub extern "C" fn scratch_cap() -> u32 {
    SCRATCH_CAP as u32
}

/// Queue `len` bytes from the scratch buffer as guest keyboard input.
#[no_mangle]
pub extern "C" fn term_input(len: u32) {
    let len = (len as usize).min(SCRATCH_CAP);
    let bytes = unsafe { core::slice::from_raw_parts(rebased_scratch(), len) };
    term().rx_push_bytes(bytes);
}

/// Queue `len` bytes from the scratch buffer as a bracketed paste.
#[no_mangle]
pub extern "C" fn term_paste(len: u32) {
    let len = (len as usize).min(SCRATCH_CAP);
    let bytes = unsafe { core::slice::from_raw_parts(rebased_scratch(), len) };
    term().paste_bytes(bytes);
}

#[inline]
fn rebased_scratch() -> *const u8 {
    addr_of_mut!(SCRATCH) as *const u8
}

#[no_mangle]
pub extern "C" fn term_blink(on: u32) {
    term().set_blink(on != 0);
    unsafe {
        DIRTY = true;
    }
}

/// Redraw dirty rows. Returns 1 when the framebuffer changed.
#[no_mangle]
pub extern "C" fn term_render() -> u32 {
    let dirty = unsafe { DIRTY };
    if !dirty {
        return 0;
    }
    let t = term();
    let stride = t.cols() * 6 * SCALE;
    t.render_rgba8888(framebuffer(), stride, SCALE);
    unsafe {
        DIRTY = false;
    }
    1
}

/// Copy the visible screen into the scratch buffer as UTF-8. Returns the byte
/// length written.
#[no_mangle]
pub extern "C" fn term_text(cap: u32) -> u32 {
    let cap = (cap as usize).min(SCRATCH_CAP);
    if cap == 0 {
        return 0;
    }
    let t = term();
    let cols = t.cols();
    let rows = t.rows();
    let out = unsafe { core::slice::from_raw_parts_mut(rebased_scratch() as *mut u8, cap) };
    t.copy_range(0, 0, cols.saturating_sub(1), rows.saturating_sub(1), out) as u32
}

#[no_mangle]
pub extern "C" fn term_take_bel() -> u32 {
    if term().take_bel() {
        1
    } else {
        0
    }
}

/// Resize the terminal viewport (clamped to 132x50). Returns the applied
/// size packed as `(cols << 16) | rows`.
#[no_mangle]
pub extern "C" fn term_resize(cols: u32, rows: u32) -> u32 {
    let t = term();
    t.resize(cols as usize, rows as usize);
    ((t.cols() as u32) << 16) | (t.rows() as u32)
}

#[no_mangle]
pub extern "C" fn term_fb_ptr() -> *const u32 {
    addr_of_mut!(FB) as *const u32
}

#[no_mangle]
pub extern "C" fn term_fb_width() -> u32 {
    (term().cols() * 6 * SCALE) as u32
}

#[no_mangle]
pub extern "C" fn term_fb_height() -> u32 {
    (term().rows() * 10 * SCALE) as u32
}
