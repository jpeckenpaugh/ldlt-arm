/*!
 * Brix virtual GPU display window.
 *
 * The guest Brix runner maps this window through `/dev/mem` and draws its
 * 800x600 RGBA8888 software framebuffer directly into the VRAM area. The JS
 * hypervisor reads the same bytes from wasm linear memory and presents them to
 * a `<canvas>` only when the guest bumps the commit sequence, at the same
 * 10 fps host presentation cadence used by the `ldlt-gpu` panel.
 *
 * The window is a plain byte-addressed memory-mapped device at
 * [`BRIX_GPU_BASE`]. It is deliberately not part of the 9P share: the 9P mount
 * is only for built artifacts and other guest files.
 *
 * Layout (little-endian):
 *
 * ```text
 * 0x0000  magic       u32  0x58495242 ("BRIX")
 * 0x0004  version     u32  1
 * 0x0008  width       u32  800
 * 0x000c  height      u32  600
 * 0x0010  stride      u32  3200
 * 0x0014  format      u32  1 (RGBA8888)
 * 0x0018  fb_offset   u32  0x2000
 * 0x001c  fb_size     u32  1,920,000
 * 0x0020  commit_seq  u32  guest bumps after completing a frame
 * 0x0024  host_ms     u32  host wall-clock milliseconds (JS hypervisor)
 * 0x0100  input_head  u32  guest consumer index
 * 0x0104  input_tail  u32  host producer index
 * 0x0200  input ring  64 x 16-byte host-to-guest records
 * 0x2000  VRAM        800 x 600 RGBA8888 (1,920,000 bytes)
 * ```
 *
 * The JS hypervisor is the only host-side writer of the input ring, and guest
 * code is the only writer of VRAM and `commit_seq`. Both sides run
 * single-threaded inside the wasm machine, so the shared indices do not need
 * atomics.
 */

use alloc::vec;
use alloc::vec::Vec;

/// Physical base of the memory-mapped Brix virtual GPU display window.
pub const BRIX_GPU_BASE: u32 = 0x1002_0000;
/// Size of the mapped device window (2 MiB).
pub const BRIX_GPU_SIZE: usize = 0x0020_0000;

/// Little-endian `u32` for the bytes `"BRIX"`.
pub const BRIX_GPU_MAGIC: u32 = 0x5849_5242;
/// Device ABI version.
pub const BRIX_GPU_VERSION: u32 = 1;
/// Framebuffer width in pixels.
pub const BRIX_GPU_FB_WIDTH: u32 = 800;
/// Framebuffer height in pixels.
pub const BRIX_GPU_FB_HEIGHT: u32 = 600;
/// Framebuffer row stride in bytes.
pub const BRIX_GPU_FB_STRIDE: usize = BRIX_GPU_FB_WIDTH as usize * 4;
/// Framebuffer byte length.
pub const BRIX_GPU_FB_SIZE: usize = BRIX_GPU_FB_STRIDE * BRIX_GPU_FB_HEIGHT as usize;
/// Pixel format tag: tightly packed RGBA8888.
pub const BRIX_GPU_FORMAT_RGBA8888: u32 = 1;

const MAGIC_OFFSET: usize = 0x0000;
const VERSION_OFFSET: usize = 0x0004;
const WIDTH_OFFSET: usize = 0x0008;
const HEIGHT_OFFSET: usize = 0x000c;
const STRIDE_OFFSET: usize = 0x0010;
const FORMAT_OFFSET: usize = 0x0014;
const FB_OFFSET_FIELD: usize = 0x0018;
const FB_SIZE_FIELD: usize = 0x001c;
const COMMIT_SEQ_OFFSET: usize = 0x0020;
const HOST_TIME_OFFSET: usize = 0x0024;
const INPUT_HEAD_OFFSET: usize = 0x0100;
const INPUT_TAIL_OFFSET: usize = 0x0104;
const INPUT_RING_OFFSET: usize = 0x0200;

/// Offset of the RGBA8888 VRAM within the device window.
pub const BRIX_GPU_FB_OFFSET: usize = 0x2000;
/// Maximum queued host-to-guest input records.
pub const BRIX_GPU_INPUT_CAP: usize = 64;
/// Encoded input record length in bytes.
pub const BRIX_GPU_INPUT_RECORD_LEN: usize = 16;

/// The Brix virtual GPU display device.
pub struct BrixGpu {
    data: Vec<u8>,
}

impl Default for BrixGpu {
    fn default() -> Self {
        Self::new()
    }
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) {
    if let Some(slot) = data.get_mut(offset..offset.saturating_add(4)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn get_u32(data: &[u8], offset: usize) -> u32 {
    match data.get(offset..offset.saturating_add(4)) {
        Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        None => 0,
    }
}

impl BrixGpu {
    /// Allocate a zeroed device window and write its static header fields.
    pub fn new() -> Self {
        let mut data = vec![0u8; BRIX_GPU_SIZE];
        Self::write_header(&mut data);
        Self { data }
    }

    fn write_header(data: &mut [u8]) {
        put_u32(data, MAGIC_OFFSET, BRIX_GPU_MAGIC);
        put_u32(data, VERSION_OFFSET, BRIX_GPU_VERSION);
        put_u32(data, WIDTH_OFFSET, BRIX_GPU_FB_WIDTH);
        put_u32(data, HEIGHT_OFFSET, BRIX_GPU_FB_HEIGHT);
        put_u32(data, STRIDE_OFFSET, BRIX_GPU_FB_STRIDE as u32);
        put_u32(data, FORMAT_OFFSET, BRIX_GPU_FORMAT_RGBA8888);
        put_u32(data, FB_OFFSET_FIELD, BRIX_GPU_FB_OFFSET as u32);
        put_u32(data, FB_SIZE_FIELD, BRIX_GPU_FB_SIZE as u32);
    }

    /// Clear VRAM, commit sequence and input ring, restoring the static header.
    /// Called before a new guest boot starts.
    pub fn reset(&mut self) {
        self.data.fill(0);
        Self::write_header(&mut self.data);
    }

    /// Stable base pointer of the device window in wasm linear memory.
    pub fn as_ptr(&self) -> *const u8 {
        self.data.as_ptr()
    }

    /// Stable pointer to the visible RGBA8888 framebuffer.
    pub fn fb_ptr(&self) -> *const u8 {
        self.data.as_ptr().wrapping_add(BRIX_GPU_FB_OFFSET)
    }

    /// Framebuffer width in pixels.
    pub const fn width(&self) -> u32 {
        BRIX_GPU_FB_WIDTH
    }

    /// Framebuffer height in pixels.
    pub const fn height(&self) -> u32 {
        BRIX_GPU_FB_HEIGHT
    }

    /// Framebuffer row stride in bytes.
    pub const fn stride(&self) -> u32 {
        BRIX_GPU_FB_STRIDE as u32
    }

    /// Current guest commit sequence.
    pub fn seq(&self) -> u32 {
        get_u32(&self.data, COMMIT_SEQ_OFFSET)
    }

    /// Host wall-clock milliseconds, written by the JS hypervisor so the
    /// guest can pace visual delays independent of the emulated guest clock.
    pub fn host_time_ms(&self) -> u32 {
        get_u32(&self.data, HOST_TIME_OFFSET)
    }

    /// Update the host wall-clock milliseconds field.
    pub fn set_host_time_ms(&mut self, ms: u32) {
        put_u32(&mut self.data, HOST_TIME_OFFSET, ms);
    }

    /// Enqueue one 16-byte input record for the guest. If the ring is full the
    /// oldest record is dropped by advancing the guest head index.
    pub fn input_push(&mut self, kind: i32, mods: i32, code: i32, x: i32, y: i32) {
        let mut record = [0u8; BRIX_GPU_INPUT_RECORD_LEN];
        record[0] = kind as u8;
        record[1] = mods as u8;
        record[2..4].copy_from_slice(&(code as i16).to_le_bytes());
        record[4..8].copy_from_slice(&x.to_le_bytes());
        record[8..12].copy_from_slice(&y.to_le_bytes());

        let head = get_u32(&self.data, INPUT_HEAD_OFFSET);
        let mut tail = get_u32(&self.data, INPUT_TAIL_OFFSET);
        if tail.wrapping_sub(head) >= BRIX_GPU_INPUT_CAP as u32 {
            let new_head = tail.wrapping_sub(BRIX_GPU_INPUT_CAP as u32 - 1);
            put_u32(&mut self.data, INPUT_HEAD_OFFSET, new_head);
        }
        let slot = (tail as usize) % BRIX_GPU_INPUT_CAP;
        let offset = INPUT_RING_OFFSET + slot * BRIX_GPU_INPUT_RECORD_LEN;
        if let Some(slot) = self
            .data
            .get_mut(offset..offset + BRIX_GPU_INPUT_RECORD_LEN)
        {
            slot.copy_from_slice(&record);
        }
        tail = tail.wrapping_add(1);
        put_u32(&mut self.data, INPUT_TAIL_OFFSET, tail);
    }

    /// Byte read for guest CPU accesses to the mapped window.
    pub fn read_u8(&self, offset: usize) -> u8 {
        self.data.get(offset).copied().unwrap_or(0)
    }

    /// Byte write for guest CPU accesses to the mapped window.
    pub fn write_u8(&mut self, offset: usize, value: u8) {
        if let Some(slot) = self.data.get_mut(offset) {
            *slot = value;
        }
    }

    /// Halfword read for guest CPU accesses to the mapped window.
    pub fn read_u16(&self, offset: usize) -> u16 {
        match self.data.get(offset..offset.saturating_add(2)) {
            Some(b) => u16::from_le_bytes([b[0], b[1]]),
            None => 0,
        }
    }

    /// Halfword write for guest CPU accesses to the mapped window.
    pub fn write_u16(&mut self, offset: usize, value: u16) {
        if let Some(slot) = self.data.get_mut(offset..offset.saturating_add(2)) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
    }

    /// Word read for guest CPU accesses to the mapped window.
    pub fn read_u32(&self, offset: usize) -> u32 {
        get_u32(&self.data, offset)
    }

    /// Word write for guest CPU accesses to the mapped window.
    pub fn write_u32(&mut self, offset: usize, value: u32) {
        put_u32(&mut self.data, offset, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_reset_are_stable() {
        let mut gpu = BrixGpu::new();
        assert_eq!(gpu.width(), 800);
        assert_eq!(gpu.height(), 600);
        assert_eq!(gpu.stride(), 3200);
        assert_eq!(gpu.read_u32(MAGIC_OFFSET), BRIX_GPU_MAGIC);
        assert_eq!(gpu.read_u32(VERSION_OFFSET), BRIX_GPU_VERSION);
        assert_eq!(gpu.read_u32(FORMAT_OFFSET), BRIX_GPU_FORMAT_RGBA8888);
        assert_eq!(gpu.read_u32(FB_OFFSET_FIELD), BRIX_GPU_FB_OFFSET as u32);
        assert_eq!(gpu.read_u32(FB_SIZE_FIELD), BRIX_GPU_FB_SIZE as u32);
        assert_eq!(gpu.seq(), 0);
        assert_eq!(gpu.host_time_ms(), 0);

        gpu.write_u32(COMMIT_SEQ_OFFSET, 7);
        gpu.set_host_time_ms(1234);
        gpu.write_u32(BRIX_GPU_FB_OFFSET, 0x1122_3344);
        assert_eq!(gpu.seq(), 7);
        assert_eq!(gpu.host_time_ms(), 1234);
        gpu.reset();
        assert_eq!(gpu.seq(), 0);
        assert_eq!(gpu.host_time_ms(), 0);
        assert_eq!(gpu.read_u32(BRIX_GPU_FB_OFFSET), 0);
        assert_eq!(gpu.read_u32(MAGIC_OFFSET), BRIX_GPU_MAGIC);
    }

    #[test]
    fn width_accesses_round_trip() {
        let mut gpu = BrixGpu::new();
        let base = BRIX_GPU_FB_OFFSET + 4;
        gpu.write_u8(base, 0xaa);
        assert_eq!(gpu.read_u8(base), 0xaa);
        gpu.write_u16(base + 2, 0x1234);
        assert_eq!(gpu.read_u16(base + 2), 0x1234);
        gpu.write_u32(base + 4, 0xdead_beef);
        assert_eq!(gpu.read_u32(base + 4), 0xdead_beef);
    }

    #[test]
    fn input_ring_round_trips_and_drops_oldest() {
        let mut gpu = BrixGpu::new();
        gpu.input_push(3, 1, 44, 22, 18);
        let head = gpu.read_u32(INPUT_HEAD_OFFSET);
        let tail = gpu.read_u32(INPUT_TAIL_OFFSET);
        assert_eq!(head, 0);
        assert_eq!(tail, 1);
        let rec = INPUT_RING_OFFSET;
        assert_eq!(gpu.read_u8(rec), 3);
        assert_eq!(gpu.read_u8(rec + 1), 1);
        assert_eq!(gpu.read_u16(rec + 2), 44);
        assert_eq!(gpu.read_u32(rec + 4), 22);
        assert_eq!(gpu.read_u32(rec + 8), 18);

        for i in 0..BRIX_GPU_INPUT_CAP as i32 {
            gpu.input_push(2, 0, 0, i, i);
        }
        let head = gpu.read_u32(INPUT_HEAD_OFFSET);
        let tail = gpu.read_u32(INPUT_TAIL_OFFSET);
        assert_eq!(tail.wrapping_sub(head), BRIX_GPU_INPUT_CAP as u32);
        let tail_slot = (tail as usize - 1) % BRIX_GPU_INPUT_CAP;
        let offset = INPUT_RING_OFFSET + tail_slot * BRIX_GPU_INPUT_RECORD_LEN;
        assert_eq!(gpu.read_u32(offset + 4), BRIX_GPU_INPUT_CAP as u32 - 1);
    }
}
