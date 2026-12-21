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
//! linux_set_ram_mb(mb)                  machine/guest RAM size (32..=512 MiB)
//! linux_set_time_scale(ns)              guest time per retired instruction
//!                                       (100..1000 ns; default 1000)
//! linux_boot()                          apply the ARM Linux boot protocol
//! linux_boot_atags()                    pre-2.6 style ATAGS boot (no DTB)
//! linux_run(max_steps) -> status        0 budget, 3 fault
//! linux_steps()/linux_pc()/linux_fault()
//! scratch_ptr()/scratch_cap()           JS <-> wasm byte staging
//! term_input(len)/term_paste(len)       keyboard bytes from scratch
//! term_render() -> changed              redraw dirty rows, 1 when blitted
//! term_blink(on)                        cursor blink phase
//! term_text(cap) -> len                 visible screen as UTF-8 in scratch
//! term_fb_ptr()/term_fb_width()/term_fb_height()
//! linux_brix_fb_ptr()/linux_brix_fb_width()/linux_brix_fb_height()
//! linux_brix_fb_stride()/linux_brix_fb_seq()
//! linux_brix_input_push(kind, mods, code, x, y) -> i32
//! linux_net_install()                  install the virtio-net NIC before boot
//! linux_net_take_tx() -> i32           oldest guest TX frame into scratch (len, 0 none)
//! linux_net_push_rx(len) -> i32        queue scratch bytes as a guest RX frame
//! ```
//!
//! The CPU/machine and the Linux trap loop live in `ldlt-arm-linux`; this crate
//! owns the static arena, terminal, framebuffer, and the C ABI glue. Nothing
//! here uses `std`, a clock, threads, or filesystem access.

#![no_std]
#![allow(static_mut_refs)]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::arch::wasm32::{memory_grow, memory_size};
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ldlt_arm_linux::ldlt_arm9p::HostFs;
use ldlt_arm_linux::{
    patch_dtb_initrd, patch_dtb_mem, BlobKind, BootError, RunStatus, Runner, MAX_RAM_MB,
    MIN_RAM_MB, PROFILES,
};
use lterm::Terminal;

mod archive_fs;
mod demo_fs;

use archive_fs::ArchiveFs;
use demo_fs::DemoFs;

const ABI_VERSION: u32 = 1;

/// Default machine/guest RAM if `linux_set_ram_mb` is never called.
const DEFAULT_RAM_MB: u32 = 128;
const MIB: usize = 1024 * 1024;
const WASM_PAGE_SIZE: usize = 64 * 1024;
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

/// Guest Ethernet MAC for the optional wasm virtio-net NIC.
const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

/// Maximum DTB copied for the initramfs-size patch; all board DTBs are ~3 KiB.
const DTB_SAVE_CAP: usize = 64 * 1024;

const STATUS_BUDGET: i32 = 0;
const STATUS_FAULT: i32 = 3;

type Term = Terminal<COLS, ROWS, SCROLLBACK>;

const BLOCK_HEADER: usize = 16;
const MIN_BLOCK_SIZE: usize = 32;
const NO_BLOCK: usize = usize::MAX;

/// First-fit free-list allocator over wasm linear-memory pages appended with
/// `memory.grow`.
///
/// The module starts with only its static data and stack; RAM for the selected
/// machine size (64 MiB..1 GiB) is grown on demand when the runner is created.
/// The earlier bump-only arena reclaimed only the top allocation and the Linux
/// guest's small 9P allocations leaked tens of MB during long Brix sessions, so
/// this keeps a coalescing free list inside the dynamically grown region.
static FREE_HEAD: AtomicUsize = AtomicUsize::new(NO_BLOCK);
static FREE_INIT: AtomicBool = AtomicBool::new(false);
/// Absolute wasm linear-memory address where the growable heap starts.
static ALLOC_BASE: AtomicUsize = AtomicUsize::new(0);
/// Bytes of wasm memory appended to the heap so far (always a page multiple).
static ARENA_END: AtomicUsize = AtomicUsize::new(0);

struct FreeListAllocator;

#[inline]
fn arena_base() -> *mut u8 {
    ALLOC_BASE.load(Ordering::Relaxed) as *mut u8
}

unsafe fn block_write(offset: usize, size: usize, next: usize) {
    let words = arena_base().add(offset) as *mut usize;
    words.write(size);
    words.add(1).write(next);
}

unsafe fn block_size(offset: usize) -> usize {
    *(arena_base().add(offset) as *const usize)
}

unsafe fn block_next(offset: usize) -> usize {
    *(arena_base().add(offset).add(core::mem::size_of::<usize>()) as *const usize)
}

unsafe fn block_set_next(offset: usize, next: usize) {
    let words = arena_base().add(offset) as *mut usize;
    words.add(1).write(next);
}

fn ensure_free_list() {
    if !FREE_INIT.swap(true, Ordering::Relaxed) {
        let base = memory_size(0) * WASM_PAGE_SIZE;
        ALLOC_BASE.store(base, Ordering::Relaxed);
        ARENA_END.store(0, Ordering::Relaxed);
        FREE_HEAD.store(NO_BLOCK, Ordering::Relaxed);
    }
}

/// Insert a free block at `offset` (sorted), coalescing with its neighbors.
unsafe fn insert_free_block(offset: usize, mut size: usize) {
    let mut prev = NO_BLOCK;
    let mut current = FREE_HEAD.load(Ordering::Relaxed);
    while current != NO_BLOCK && current < offset {
        prev = current;
        current = block_next(current);
    }
    if current != NO_BLOCK && offset + size == current {
        size += block_size(current);
        current = block_next(current);
    }
    if prev != NO_BLOCK && prev + block_size(prev) == offset {
        let merged = block_size(prev) + size;
        block_write(prev, merged, current);
    } else {
        block_write(offset, size, current);
        if prev == NO_BLOCK {
            FREE_HEAD.store(offset, Ordering::Relaxed);
        } else {
            block_set_next(prev, offset);
        }
    }
}

/// Grow the wasm linear memory and add the new pages to the free list.
fn grow_arena(need_bytes: usize) -> bool {
    if need_bytes == 0 {
        return false;
    }
    let pages = (need_bytes + WASM_PAGE_SIZE - 1) / WASM_PAGE_SIZE;
    let previous = memory_grow(0, pages);
    if previous == usize::MAX {
        return false;
    }
    let old_end = ARENA_END.load(Ordering::Relaxed);
    let added = pages * WASM_PAGE_SIZE;
    ARENA_END.store(old_end + added, Ordering::Relaxed);
    unsafe {
        insert_free_block(old_end, added);
    }
    true
}

unsafe impl GlobalAlloc for FreeListAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > 16 {
            return core::ptr::null_mut();
        }
        ensure_free_list();
        let payload = layout.size().max(1);
        let total = match payload
            .checked_add(BLOCK_HEADER)
            .and_then(|v| v.checked_add(15))
        {
            Some(value) => value & !15,
            None => return core::ptr::null_mut(),
        };
        let total = total.max(MIN_BLOCK_SIZE);

        loop {
            let mut prev = NO_BLOCK;
            let mut current = FREE_HEAD.load(Ordering::Relaxed);
            while current != NO_BLOCK {
                let size = block_size(current);
                if size >= total {
                    let next = block_next(current);
                    let remainder = size - total;
                    if remainder >= MIN_BLOCK_SIZE {
                        let new_offset = current + total;
                        block_write(new_offset, remainder, next);
                        if prev == NO_BLOCK {
                            FREE_HEAD.store(new_offset, Ordering::Relaxed);
                        } else {
                            block_set_next(prev, new_offset);
                        }
                        block_write(current, total, NO_BLOCK);
                    } else {
                        if prev == NO_BLOCK {
                            FREE_HEAD.store(next, Ordering::Relaxed);
                        } else {
                            block_set_next(prev, next);
                        }
                        block_write(current, size, NO_BLOCK);
                    }
                    return arena_base().add(current + BLOCK_HEADER);
                }
                prev = current;
                current = block_next(current);
            }
            if !grow_arena(total) {
                return core::ptr::null_mut();
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let base = arena_base() as usize;
        let arena_end = ARENA_END.load(Ordering::Relaxed);
        let address = ptr as usize;
        if address < base + BLOCK_HEADER || address >= base + arena_end {
            return;
        }
        let offset = address - base - BLOCK_HEADER;
        if offset & 15 != 0 || offset + BLOCK_HEADER > arena_end {
            return;
        }
        let size = block_size(offset);
        if size < MIN_BLOCK_SIZE || offset + size > arena_end {
            return;
        }

        // Find where the block belongs in address-sorted free order to catch
        // double frees before insert_free_block coalesces neighbors.
        let mut current = FREE_HEAD.load(Ordering::Relaxed);
        while current != NO_BLOCK && current < offset {
            current = block_next(current);
        }
        if current == offset {
            return; // double free: ignore rather than corrupt the list
        }
        insert_free_block(offset, size);
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: FreeListAllocator = FreeListAllocator;

static mut ASSET: [u8; ASSET_CAP] = [0; ASSET_CAP];
static mut SHARE: [u8; SHARE_CAP] = [0; SHARE_CAP];
static SHARE_LEN: AtomicUsize = AtomicUsize::new(0);
/// Copy of the loaded DTB so `linux,initrd-end` can track a repacked
/// initramfs (the board DTBs bake the original initramfs byte count).
static mut DTB_SAVE: [u8; DTB_SAVE_CAP] = [0; DTB_SAVE_CAP];
static DTB_SAVED_LEN: AtomicUsize = AtomicUsize::new(0);
static INITRAMFS_LEN: AtomicUsize = AtomicUsize::new(0);
static mut SCRATCH: [u8; SCRATCH_CAP] = [0; SCRATCH_CAP];
static mut FB: [u32; FB_W * FB_H] = [0; FB_W * FB_H];
static mut TERM: Term = Terminal::new();

static mut RUNNER: Option<Runner> = None;
/// Requested machine/guest RAM before the lazy `Runner` is constructed.
static PENDING_RAM_MB: AtomicUsize = AtomicUsize::new(DEFAULT_RAM_MB as usize);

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

fn host_fs() -> alloc::boxed::Box<dyn HostFs> {
    let len = SHARE_LEN.load(Ordering::Relaxed);
    if len > 0 {
        let data = unsafe { core::slice::from_raw_parts(addr_of!(SHARE) as *const u8, len) };
        match ArchiveFs::parse(data) {
            Ok(fs) => alloc::boxed::Box::new(fs),
            Err(_) => alloc::boxed::Box::new(DemoFs::new()),
        }
    } else {
        alloc::boxed::Box::new(DemoFs::new())
    }
}

fn new_runner() -> Runner {
    let mb = PENDING_RAM_MB.load(Ordering::Relaxed) as u32;
    let mut runner = Runner::with_9p(
        PROFILES[DEFAULT_PROFILE],
        mb as usize * MIB,
        host_fs(),
        b"share",
    );
    let _ = runner.set_ram_mb(mb);
    runner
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

fn save_dtb(bytes: &[u8]) {
    let len = bytes.len();
    if len == 0 || len > DTB_SAVE_CAP {
        DTB_SAVED_LEN.store(0, Ordering::Relaxed);
        return;
    }
    // SAFETY: bounded by DTB_SAVE_CAP and wasm32 is single-threaded.
    unsafe {
        let dst = &mut *addr_of_mut!(DTB_SAVE);
        dst[..len].copy_from_slice(bytes);
    }
    DTB_SAVED_LEN.store(len, Ordering::Relaxed);
}

/// Re-apply the loaded DTB's RAM banks and initrd handoff to match the
/// selected RAM tier and actual (possibly repacked) initramfs length.
fn apply_dtb_initrd_patch() {
    let dtb_len = DTB_SAVED_LEN.load(Ordering::Relaxed);
    if dtb_len == 0 {
        return;
    }
    let initramfs_len = INITRAMFS_LEN.load(Ordering::Relaxed);
    let start = runner().initramfs_base();
    let end = start.wrapping_add(initramfs_len as u32);
    let ram_mb = runner().ram_mb();
    let patched = unsafe {
        let dtb = core::slice::from_raw_parts_mut(addr_of_mut!(DTB_SAVE) as *mut u8, dtb_len);
        let mut patched = patch_dtb_mem(dtb, ram_mb).is_ok();
        if initramfs_len != 0 {
            patched |= patch_dtb_initrd(dtb, start, end);
        }
        patched
    };
    if patched {
        let dtb = unsafe { core::slice::from_raw_parts(addr_of!(DTB_SAVE) as *const u8, dtb_len) };
        let _ = runner().load(BlobKind::Dtb, dtb);
    }
}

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

/// Record the number of bytes JS copied into `linux_share_ptr()`. Must be
/// called before `linux_boot`; a zero length falls back to `DemoFs`.
#[no_mangle]
pub extern "C" fn linux_share_load(len: u32) -> i32 {
    let len = len as usize;
    if len > SHARE_CAP {
        return -1;
    }
    SHARE_LEN.store(len, Ordering::Relaxed);
    install_share();
    0
}

/// Set the guest physical address the initramfs is loaded at. Must be called
/// before `linux_load(2, ..)`/`linux_boot`. Returns 0 on success, -1 if the
/// address is not 4-byte aligned or would overlap the Image/DTB.
#[no_mangle]
pub extern "C" fn linux_set_initramfs_base(addr: u32) -> i32 {
    match runner().set_initramfs_base(addr) {
        Ok(()) => {
            apply_dtb_initrd_patch();
            0
        }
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
        Ok(()) => {
            if kind == BlobKind::Dtb {
                save_dtb(data);
            } else if kind == BlobKind::Initramfs {
                INITRAMFS_LEN.store(len, Ordering::Relaxed);
            }
            if kind == BlobKind::Dtb || kind == BlobKind::Initramfs {
                apply_dtb_initrd_patch();
            }
            0
        }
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

/// Select machine and guest RAM size in MiB (32..=512, multiple of 4).
///
/// Call this before other exports that lazily construct the runner (for
/// example `linux_set_time_scale` or the Brix GPU probes) so the backing wasm
/// memory is grown to the requested size. DTB memory banks, initrd bounds and
/// ATAGS are patched from this tier at load/boot time. If the runner already
/// exists, returns -1 only when `mb` is outside 32..=512, is not a multiple of
/// 4, or exceeds the already-allocated machine.
#[no_mangle]
pub extern "C" fn linux_set_ram_mb(mb: u32) -> i32 {
    if runner_opt().is_none() {
        if !(MIN_RAM_MB..=MAX_RAM_MB).contains(&mb) || mb % 4 != 0 {
            return -1;
        }
        PENDING_RAM_MB.store(mb as usize, Ordering::Relaxed);
        return 0;
    }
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
    runner().reset_brix_gpu();
}

/// Apply the ARM Linux boot protocol and reset the CPU.
#[no_mangle]
pub extern "C" fn linux_boot() -> i32 {
    prepare_boot();
    apply_dtb_initrd_patch();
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
// Brix virtual GPU display bridge ABI.
// ---------------------------------------------------------------------------

/// Pointer to the Brix virtual GPU 800x600 RGBA8888 framebuffer.
#[no_mangle]
pub extern "C" fn linux_brix_fb_ptr() -> *const u8 {
    runner().brix_gpu().fb_ptr()
}

#[no_mangle]
pub extern "C" fn linux_brix_fb_width() -> u32 {
    runner().brix_gpu().width()
}

#[no_mangle]
pub extern "C" fn linux_brix_fb_height() -> u32 {
    runner().brix_gpu().height()
}

/// Bytes per framebuffer row (800 * 4 = 3200).
#[no_mangle]
pub extern "C" fn linux_brix_fb_stride() -> u32 {
    runner().brix_gpu().stride()
}

/// Guest commit sequence, bumped after Brix completes a frame in VRAM.
#[no_mangle]
pub extern "C" fn linux_brix_fb_seq() -> u32 {
    runner().brix_gpu().seq()
}

/// Publish the JS hypervisor's wall-clock milliseconds into the virtual GPU
/// window (wrapping `u32`). The guest uses it to pace visual AI delays without
/// depending on the emulated guest clock.
#[no_mangle]
pub extern "C" fn linux_brix_host_time_ms(ms: u32) -> i32 {
    runner().brix_gpu_mut().set_host_time_ms(ms);
    0
}

/// Enqueue one 16-byte input event in the virtual GPU input ring.
/// Drops the oldest queued record if the bounded ring is full.
#[no_mangle]
pub extern "C" fn linux_brix_input_push(kind: i32, mods: i32, code: i32, x: i32, y: i32) -> i32 {
    runner().brix_gpu_mut().input_push(kind, mods, code, x, y);
    0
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

/// Install the virtio-net NIC. Call before `linux_boot`/`linux_boot_atags` so
/// the guest kernel probes the device during boot. Returns 0 on success.
#[no_mangle]
pub extern "C" fn linux_net_install() -> i32 {
    runner().install_net(GUEST_MAC);
    0
}

/// Copy the oldest Ethernet frame transmitted by the guest into the scratch
/// buffer. Returns its length, 0 when no TX frame is queued, or -1 if the frame
/// does not fit in the scratch buffer.
#[no_mangle]
pub extern "C" fn linux_net_take_tx() -> i32 {
    let Some(frame) = runner().take_net_tx_frame() else {
        return 0;
    };
    let len = frame.len();
    if len > SCRATCH_CAP {
        return -1;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), addr_of_mut!(SCRATCH) as *mut u8, len);
    }
    len as i32
}

/// Queue `len` bytes from the scratch buffer toward the guest virtio-net RX
/// path. Returns 1 when accepted, 0 when the guest has no free RX buffer, and
/// -1 for an invalid length.
#[no_mangle]
pub extern "C" fn linux_net_push_rx(len: u32) -> i32 {
    let len = len as usize;
    if len == 0 || len > SCRATCH_CAP {
        return -1;
    }
    let bytes = unsafe { core::slice::from_raw_parts(rebased_scratch(), len) };
    if runner().push_net_rx_frame(bytes) {
        1
    } else {
        0
    }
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
