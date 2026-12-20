/*!
 * Legacy virtio-mmio transport for a virtio-net NIC (device id 1).
 *
 * This models the device Linux 3.19's `virtio_mmio` + `virtio_net` drivers
 * expect:
 *
 * ```text
 * MagicValue       0x000  0x74726976 ("virt")
 * Version          0x004  1
 * DeviceID         0x008  1 (network card)
 * VendorID         0x00c  0xffffffff
 * HostFeatures     0x010  word 0: VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS
 * ConfigSpace      0x100  u8 mac[6], u16 status (link up)
 * Queue 0                 RX (device writes frames into guest buffers)
 * Queue 1                 TX (device reads frames from guest buffers)
 * IRQ                     GIC SPI 16 => hwirq 48
 * ```
 *
 * No checksum/GSO/multiqueue/mergeable-buffer offloads are advertised, so
 * every guest buffer is a plain 10-byte legacy `virtio_net_hdr` followed by
 * the Ethernet frame.  All ring and buffer accesses go through [`Ram`]'s
 * bounds-checked accessors; malformed guest rings are dropped, never panic.
 */

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use crate::ram::Ram;

/// GIC interrupt id (SPI 16 -> 32 + 16) used by the virtio-net device.
pub const VIRTIO_NET_IRQ: u32 = 48;
/// Legacy `virtio_net_hdr` length (without mergeable RX buffers).
pub const VIRTIO_NET_HDR_LEN: usize = 10;
/// Largest Ethernet frame accepted from or delivered to the guest.
pub const MAX_FRAME_LEN: usize = 65536;

const MAGIC: u32 = 0x7472_6976; // "virt" little-endian
const VERSION: u32 = 1;
const DEVICE_ID: u32 = 1;
const VENDOR_ID: u32 = 0xffff_ffff;
const QUEUE_MAX: u32 = 256;
const DEFAULT_PAGE_SIZE: u32 = 4096;
const MAX_CHAIN: u32 = 256;

/// VIRTIO_NET_F_MAC (bit 5) and VIRTIO_NET_F_STATUS (bit 16).
const FEATURE_MAC: u32 = 1 << 5;
const FEATURE_STATUS: u32 = 1 << 16;
const HOST_FEATURES: u32 = FEATURE_MAC | FEATURE_STATUS;

/// Link-up status reported in config space when VIRTIO_NET_F_STATUS is used.
const LINK_UP: u16 = 1;

const RX_QUEUE: usize = 0;
const TX_QUEUE: usize = 1;

/// Bound pending host-side TX frames so a non-draining guest cannot grow
/// memory without limit.
const MAX_TX_FRAMES: usize = 64;
const MAX_TX_QUEUED_BYTES: usize = 1 << 20;

// Legacy virtqueue register offsets.
const R_MAGIC: u32 = 0x000;
const R_VERSION: u32 = 0x004;
const R_DEVICE_ID: u32 = 0x008;
const R_VENDOR_ID: u32 = 0x00c;
const R_HOST_FEATURES: u32 = 0x010;
const R_HOST_FEATURES_SEL: u32 = 0x014;
const R_GUEST_FEATURES: u32 = 0x020;
const R_GUEST_FEATURES_SEL: u32 = 0x024;
const R_GUEST_PAGE_SIZE: u32 = 0x028;
const R_QUEUE_SEL: u32 = 0x030;
const R_QUEUE_NUM_MAX: u32 = 0x034;
const R_QUEUE_NUM: u32 = 0x038;
const R_QUEUE_ALIGN: u32 = 0x03c;
const R_QUEUE_PFN: u32 = 0x040;
const R_QUEUE_NOTIFY: u32 = 0x050;
const R_INTERRUPT_STATUS: u32 = 0x060;
const R_INTERRUPT_ACK: u32 = 0x064;
const R_STATUS: u32 = 0x070;
const R_CONFIG: u32 = 0x100;

// Descriptor flags.
const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[derive(Clone, Copy, Default)]
struct Queue {
    num: u32,
    align: u32,
    pfn: u32,
    /// Next available-ring index the device has consumed.
    last_avail: u16,
}

/// A legacy virtio-mmio network device with RX (queue 0) and TX (queue 1).
pub struct VirtioNet {
    mac: [u8; 6],

    host_features_sel: u32,
    guest_features: u32,
    guest_features_sel: u32,
    guest_page_size: u32,
    queue_sel: u32,
    queues: [Queue; 2],
    status: u32,
    interrupt_status: u32,
    irq_pending: bool,

    tx_frames: VecDeque<Vec<u8>>,
    tx_queued_bytes: usize,
}

impl VirtioNet {
    /// Build a device with the given persistent MAC address.
    pub fn new(mac: [u8; 6]) -> Self {
        VirtioNet {
            mac,
            host_features_sel: 0,
            guest_features: 0,
            guest_features_sel: 0,
            guest_page_size: 0,
            queue_sel: 0,
            queues: [Queue::default(); 2],
            status: 0,
            interrupt_status: 0,
            irq_pending: false,
            tx_frames: VecDeque::new(),
            tx_queued_bytes: 0,
        }
    }

    /// Reset all transport state (guest writes 0 to `Status`).  The MAC and
    /// config-space identity persist across reset.
    pub fn reset(&mut self) {
        self.host_features_sel = 0;
        self.guest_features = 0;
        self.guest_features_sel = 0;
        self.guest_page_size = 0;
        self.queue_sel = 0;
        self.queues = [Queue::default(); 2];
        self.status = 0;
        self.interrupt_status = 0;
        self.irq_pending = false;
        self.tx_frames.clear();
        self.tx_queued_bytes = 0;
    }

    /// Read a word-aligned register.  Unknown offsets read as zero.
    /// `ram` is unused today but kept symmetric with [`VirtioNet::write_reg`].
    pub fn read_reg(&mut self, offset: u32, _ram: &Ram) -> u32 {
        let offset = offset & !3;
        match offset {
            R_MAGIC => MAGIC,
            R_VERSION => VERSION,
            R_DEVICE_ID => DEVICE_ID,
            R_VENDOR_ID => VENDOR_ID,
            R_HOST_FEATURES => {
                if self.host_features_sel == 0 {
                    HOST_FEATURES
                } else {
                    0
                }
            }
            R_HOST_FEATURES_SEL => self.host_features_sel,
            R_GUEST_FEATURES => {
                if self.guest_features_sel == 0 {
                    self.guest_features
                } else {
                    0
                }
            }
            R_GUEST_FEATURES_SEL => self.guest_features_sel,
            R_GUEST_PAGE_SIZE => self.guest_page_size,
            R_QUEUE_SEL => self.queue_sel,
            R_QUEUE_NUM_MAX => {
                if (self.queue_sel as usize) < self.queues.len() {
                    QUEUE_MAX
                } else {
                    0
                }
            }
            R_QUEUE_NUM => self.selected_queue().map(|q| q.num).unwrap_or(0),
            R_QUEUE_ALIGN => self.selected_queue().map(|q| q.align).unwrap_or(0),
            R_QUEUE_PFN => self.selected_queue().map(|q| q.pfn).unwrap_or(0),
            R_INTERRUPT_STATUS => self.interrupt_status,
            R_STATUS => self.status,
            _ if (R_CONFIG..R_CONFIG + 0x100).contains(&offset) => {
                self.config_word(offset - R_CONFIG)
            }
            _ => 0,
        }
    }

    /// Write a word-aligned register.  `ram` supplies the guest rings and
    /// buffers.
    pub fn write_reg(&mut self, offset: u32, value: u32, ram: &mut Ram) {
        let offset = offset & !3;
        match offset {
            R_HOST_FEATURES_SEL => self.host_features_sel = value,
            R_GUEST_FEATURES => {
                if self.guest_features_sel == 0 {
                    self.guest_features = value;
                }
            }
            R_GUEST_FEATURES_SEL => self.guest_features_sel = value,
            R_GUEST_PAGE_SIZE => self.guest_page_size = value,
            R_QUEUE_SEL => self.queue_sel = value,
            R_QUEUE_NUM => {
                if let Some(q) = self.selected_queue_mut() {
                    q.num = value;
                }
            }
            R_QUEUE_ALIGN => {
                if let Some(q) = self.selected_queue_mut() {
                    q.align = value;
                }
            }
            R_QUEUE_PFN => {
                if let Some(q) = self.selected_queue_mut() {
                    q.pfn = value;
                }
            }
            R_QUEUE_NOTIFY => match value as usize {
                TX_QUEUE => self.process_tx_queue(ram),
                // RX buffers wait until the host injects a frame; an RX kick is
                // a no-op, and unknown queue indices are ignored.
                RX_QUEUE => {}
                _ => {}
            },
            R_INTERRUPT_ACK => self.interrupt_status &= !value,
            R_STATUS => {
                if value == 0 {
                    self.reset();
                } else {
                    self.status = value;
                }
            }
            _ => {}
        }
    }

    /// True once after a completion raised the device interrupt.  The caller
    /// is responsible for raising [`VIRTIO_NET_IRQ`].
    pub fn take_irq(&mut self) -> bool {
        let pending = self.irq_pending;
        self.irq_pending = false;
        pending
    }

    /// Take all TX Ethernet frames queued by the guest (virtio net headers
    /// already stripped).
    pub fn drain_tx_frames(&mut self) -> Vec<Vec<u8>> {
        self.tx_queued_bytes = 0;
        self.tx_frames.drain(..).collect()
    }

    /// Take the oldest TX Ethernet frame queued by the guest, if any.
    pub fn take_tx_frame(&mut self) -> Option<Vec<u8>> {
        let frame = self.tx_frames.pop_front();
        if let Some(ref f) = frame {
            self.tx_queued_bytes = self.tx_queued_bytes.saturating_sub(f.len());
        }
        frame
    }

    /// Inject one host Ethernet frame into an available guest RX buffer.
    ///
    /// Writes the 10-byte zeroed legacy `virtio_net_hdr` followed by `frame`,
    /// advances the used ring, and raises the device interrupt.  Returns false
    /// (dropping the frame) when no RX buffer is available or the frame/ring is
    /// unusable.
    pub fn push_rx_frame(&mut self, ram: &mut Ram, frame: &[u8]) -> bool {
        if frame.len() > MAX_FRAME_LEN {
            return false;
        }
        let q = self.queues[RX_QUEUE];
        let num = clamp_num(q.num);
        if num == 0 || q.pfn == 0 {
            return false;
        }
        let base = match queue_base(q.pfn, self.page_size()) {
            Some(v) => v,
            None => return false,
        };
        let avail = match base.checked_add(u32::from(num) * 16) {
            Some(v) => v,
            None => return false,
        };
        let avail_idx = match ram.read_u16(match avail.checked_add(2) {
            Some(v) => v,
            None => return false,
        }) {
            Ok(v) => v,
            Err(_) => return false,
        };

        let needed = VIRTIO_NET_HDR_LEN + frame.len();
        let mut processed = 0u32;
        while self.queues[RX_QUEUE].last_avail != avail_idx && processed < u32::from(num) {
            processed += 1;
            let last = self.queues[RX_QUEUE].last_avail;
            let slot = last % num;
            let ring_off = match avail.checked_add(4 + u32::from(slot) * 2) {
                Some(v) => v,
                None => return false,
            };
            let head = match ram.read_u16(ring_off) {
                Ok(v) => v,
                Err(_) => return false,
            };
            self.queues[RX_QUEUE].last_avail = last.wrapping_add(1);

            let (_readable, writable) = match parse_chain(ram, base, num, head) {
                Some(chain) => chain,
                None => continue,
            };
            if stream_len(&writable) < needed {
                // Too small to hold the frame: recycle it with zero length so
                // the guest does not wait forever, then try the next buffer.
                self.complete(ram, RX_QUEUE, base, num, head, 0);
                continue;
            }

            let mut buf = vec![0u8; needed];
            buf[VIRTIO_NET_HDR_LEN..].copy_from_slice(frame);
            if write_stream(ram, &writable, &buf).is_none() {
                // Buffer address escaped RAM; drop this descriptor and keep
                // looking for another usable one.
                continue;
            }
            self.complete(ram, RX_QUEUE, base, num, head, needed as u32);
            return true;
        }
        false
    }

    // --- config space -----------------------------------------------------

    fn config_byte(&self, index: u32) -> u8 {
        match index {
            0..=5 => self.mac[index as usize],
            6 => (LINK_UP & 0xff) as u8,
            7 => (LINK_UP >> 8) as u8,
            _ => 0,
        }
    }

    fn config_word(&self, offset: u32) -> u32 {
        let mut word = 0u32;
        for i in 0..4 {
            word |= u32::from(self.config_byte(offset + i)) << (8 * i);
        }
        word
    }

    // --- virtqueue --------------------------------------------------------

    fn page_size(&self) -> u32 {
        if self.guest_page_size == 0 {
            DEFAULT_PAGE_SIZE
        } else {
            self.guest_page_size
        }
    }

    fn selected_queue(&self) -> Option<&Queue> {
        self.queues.get(self.queue_sel as usize)
    }

    fn selected_queue_mut(&mut self) -> Option<&mut Queue> {
        self.queues.get_mut(self.queue_sel as usize)
    }

    fn queue_tx_frame(&mut self, frame: Vec<u8>) {
        if self.tx_frames.len() >= MAX_TX_FRAMES
            || self.tx_queued_bytes.saturating_add(frame.len()) > MAX_TX_QUEUED_BYTES
        {
            return;
        }
        self.tx_queued_bytes += frame.len();
        self.tx_frames.push_back(frame);
    }

    fn process_tx_queue(&mut self, ram: &mut Ram) {
        let q = self.queues[TX_QUEUE];
        let num = clamp_num(q.num);
        if num == 0 || q.pfn == 0 {
            return;
        }
        let base = match queue_base(q.pfn, self.page_size()) {
            Some(v) => v,
            None => return,
        };
        let avail = match base.checked_add(u32::from(num) * 16) {
            Some(v) => v,
            None => return,
        };
        let avail_idx = match ram.read_u16(match avail.checked_add(2) {
            Some(v) => v,
            None => return,
        }) {
            Ok(v) => v,
            Err(_) => return,
        };

        // One ring's worth per notification bounds hostile input; a correct
        // guest never has more than `num` outstanding descriptors.
        let mut processed = 0u32;
        while self.queues[TX_QUEUE].last_avail != avail_idx && processed < u32::from(num) {
            processed += 1;
            let last = self.queues[TX_QUEUE].last_avail;
            let slot = last % num;
            let ring_off = match avail.checked_add(4 + u32::from(slot) * 2) {
                Some(v) => v,
                None => return,
            };
            let head = match ram.read_u16(ring_off) {
                Ok(v) => v,
                Err(_) => return,
            };
            self.queues[TX_QUEUE].last_avail = last.wrapping_add(1);
            self.handle_tx_head(ram, base, num, head);
        }
    }

    fn handle_tx_head(&mut self, ram: &mut Ram, base: u32, num: u16, head: u16) {
        let (readable, _writable) = match parse_chain(ram, base, num, head) {
            Some(chain) => chain,
            None => return,
        };
        let total = stream_len(&readable);
        if !(VIRTIO_NET_HDR_LEN..=VIRTIO_NET_HDR_LEN + MAX_FRAME_LEN).contains(&total) {
            return;
        }
        let mut buf = match gather(ram, &readable, 0, total) {
            Some(b) if b.len() == total => b,
            _ => return,
        };
        if buf.len() < VIRTIO_NET_HDR_LEN {
            return;
        }
        let frame = buf.split_off(VIRTIO_NET_HDR_LEN);
        self.queue_tx_frame(frame);
        self.complete(ram, TX_QUEUE, base, num, head, total as u32);
    }

    fn complete(
        &mut self,
        ram: &mut Ram,
        queue_idx: usize,
        base: u32,
        num: u16,
        head: u16,
        len: u32,
    ) {
        let align = self.queues[queue_idx].align;
        let used = match used_addr(base, num, align) {
            Some(v) => v,
            None => return,
        };
        let idx_addr = match used.checked_add(2) {
            Some(v) => v,
            None => return,
        };
        let idx = match ram.read_u16(idx_addr) {
            Ok(v) => v,
            Err(_) => return,
        };
        let slot = match used.checked_add(4 + u32::from(idx % num) * 8) {
            Some(v) => v,
            None => return,
        };
        if ram.write_u32(slot, u32::from(head)).is_err() {
            return;
        }
        let len_addr = match slot.checked_add(4) {
            Some(v) => v,
            None => return,
        };
        if ram.write_u32(len_addr, len).is_err() {
            return;
        }
        if ram.write_u16(idx_addr, idx.wrapping_add(1)).is_err() {
            return;
        }
        self.interrupt_status |= 1;
        self.irq_pending = true;
    }
}

fn clamp_num(n: u32) -> u16 {
    if n > QUEUE_MAX {
        QUEUE_MAX as u16
    } else {
        n as u16
    }
}

fn queue_base(pfn: u32, page_size: u32) -> Option<u32> {
    let size = u64::from(page_size);
    let base = u64::from(pfn).checked_mul(size)?;
    u32::try_from(base).ok()
}

fn read_desc(ram: &Ram, base: u32, index: u16, num: u16) -> Option<Desc> {
    if index >= num {
        return None;
    }
    let addr = base.checked_add(u32::from(index) * 16)?;
    let lo = ram.read_u32(addr).ok()?;
    let hi = ram.read_u32(addr.checked_add(4)?).ok()?;
    let len = ram.read_u32(addr.checked_add(8)?).ok()?;
    let flags = ram.read_u16(addr.checked_add(12)?).ok()?;
    let next = ram.read_u16(addr.checked_add(14)?).ok()?;
    Some(Desc {
        addr: (u64::from(hi) << 32) | u64::from(lo),
        len,
        flags,
        next,
    })
}

/// Walk a descriptor chain, splitting readable and writable descriptors.
/// Returns `None` if the head is out of range, a link is invalid, or the chain
/// loops without terminating within `MAX_CHAIN` entries.
fn parse_chain(ram: &Ram, base: u32, num: u16, head: u16) -> Option<(Vec<Desc>, Vec<Desc>)> {
    if head >= num {
        return None;
    }
    let mut readable = Vec::new();
    let mut writable = Vec::new();
    let mut idx = head;
    let mut terminated = false;
    for _ in 0..MAX_CHAIN {
        let desc = read_desc(ram, base, idx, num)?;
        if desc.flags & DESC_F_WRITE != 0 {
            writable.push(desc);
        } else {
            readable.push(desc);
        }
        if desc.flags & DESC_F_NEXT == 0 {
            terminated = true;
            break;
        }
        idx = desc.next;
    }
    if !terminated {
        return None;
    }
    Some((readable, writable))
}

fn stream_len(descs: &[Desc]) -> usize {
    descs
        .iter()
        .fold(0usize, |acc, d| acc.saturating_add(d.len as usize))
}

/// Gather `n` bytes at stream offset `off` from the readable descriptors.
fn gather(ram: &Ram, descs: &[Desc], off: usize, n: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(n);
    let mut skip = off;
    for d in descs {
        if out.len() >= n {
            break;
        }
        let len = d.len as usize;
        if skip >= len {
            skip -= len;
            continue;
        }
        let take = core::cmp::min(n - out.len(), len - skip);
        for j in 0..take {
            let a = d.addr.checked_add((skip + j) as u64)?;
            let a = u32::try_from(a).ok()?;
            out.push(ram.read_u8(a).ok()?);
        }
        skip = 0;
    }
    Some(out)
}

/// Scatter `data` across the writable descriptors.
fn write_stream(ram: &mut Ram, descs: &[Desc], data: &[u8]) -> Option<()> {
    let mut pos = 0usize;
    for d in descs {
        if pos >= data.len() {
            break;
        }
        let take = core::cmp::min(d.len as usize, data.len() - pos);
        for j in 0..take {
            let a = d.addr.checked_add(j as u64)?;
            let a = u32::try_from(a).ok()?;
            ram.write_u8(a, data[pos + j]).ok()?;
        }
        pos += take;
    }
    if pos == data.len() {
        Some(())
    } else {
        None
    }
}

/// Byte address of the used ring: after the avail ring, rounded up to
/// `QueueAlign` (no padding when the guest leaves alignment at 0/1).
fn used_addr(base: u32, num: u16, align: u32) -> Option<u32> {
    let avail = base.checked_add(u32::from(num) * 16)?;
    let end = avail.checked_add(6u32.checked_add(u32::from(num) * 2)?)?;
    if align > 1 {
        let a = u64::from(align);
        let e = u64::from(end);
        let aligned = ((e + a - 1) / a) * a;
        u32::try_from(aligned).ok()
    } else {
        Some(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u32 = 4096;
    const NUM: u16 = 8;
    const RX_PFN: u32 = 1;
    const TX_PFN: u32 = 3;
    const RX_BASE: u32 = RX_PFN * PAGE;
    const TX_BASE: u32 = TX_PFN * PAGE;
    const RX_BUF: u32 = 0x5000;
    const TX_BUF: u32 = 0x6000;
    const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

    struct Harness {
        dev: VirtioNet,
        ram: Ram,
        rx_avail_idx: u16,
        tx_avail_idx: u16,
    }

    impl Harness {
        fn new() -> Self {
            let mut dev = VirtioNet::new(MAC);
            let mut ram = Ram::new(128 * 1024);
            dev.write_reg(R_GUEST_PAGE_SIZE, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_SEL, RX_QUEUE as u32, &mut ram);
            dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
            dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_PFN, RX_PFN, &mut ram);
            dev.write_reg(R_QUEUE_SEL, TX_QUEUE as u32, &mut ram);
            dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
            dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_PFN, TX_PFN, &mut ram);
            Harness {
                dev,
                ram,
                rx_avail_idx: 0,
                tx_avail_idx: 0,
            }
        }

        fn rx_avail(&self) -> u32 {
            RX_BASE + u32::from(NUM) * 16
        }

        fn tx_avail(&self) -> u32 {
            TX_BASE + u32::from(NUM) * 16
        }

        fn rx_used(&self) -> u32 {
            used_addr(RX_BASE, NUM, PAGE).unwrap()
        }

        fn tx_used(&self) -> u32 {
            used_addr(TX_BASE, NUM, PAGE).unwrap()
        }

        fn add_rx_buffer(&mut self, desc: u16, addr: u32, len: u32) {
            write_desc(&mut self.ram, RX_BASE, desc, addr, len, DESC_F_WRITE, 0);
            let avail = self.rx_avail();
            let slot = u32::from(self.rx_avail_idx % NUM);
            self.ram.write_u16(avail + 4 + slot * 2, desc).unwrap();
            self.rx_avail_idx = self.rx_avail_idx.wrapping_add(1);
            self.ram.write_u16(avail + 2, self.rx_avail_idx).unwrap();
        }

        fn submit_tx(&mut self, buf: &[u8]) {
            self.ram.load(TX_BUF, buf).unwrap();
            write_desc(&mut self.ram, TX_BASE, 0, TX_BUF, buf.len() as u32, 0, 0);
            let avail = self.tx_avail();
            let slot = u32::from(self.tx_avail_idx % NUM);
            self.ram.write_u16(avail + 4 + slot * 2, 0).unwrap();
            self.tx_avail_idx = self.tx_avail_idx.wrapping_add(1);
            self.ram.write_u16(avail + 2, self.tx_avail_idx).unwrap();
            self.dev
                .write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut self.ram);
        }
    }

    fn write_desc(
        ram: &mut Ram,
        base: u32,
        index: u16,
        addr: u32,
        len: u32,
        flags: u16,
        next: u16,
    ) {
        let d = base + u32::from(index) * 16;
        ram.write_u32(d, addr).unwrap();
        ram.write_u32(d + 4, 0).unwrap();
        ram.write_u32(d + 8, len).unwrap();
        ram.write_u16(d + 12, flags).unwrap();
        ram.write_u16(d + 14, next).unwrap();
    }

    fn test_frame() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&[0xff; 6]); // broadcast destination
        f.extend_from_slice(&MAC); // source
        f.extend_from_slice(&[0x08, 0x06]); // ethertype
        f.extend_from_slice(b"payload");
        f
    }

    #[test]
    fn registers_config_and_reset() {
        let mut dev = VirtioNet::new(MAC);
        let mut ram = Ram::new(16);
        assert_eq!(dev.read_reg(0x000, &ram), 0x7472_6976);
        assert_eq!(dev.read_reg(0x004, &ram), 1);
        assert_eq!(dev.read_reg(0x008, &ram), 1);
        assert_eq!(dev.read_reg(0x00c, &ram), 0xffff_ffff);

        // Host features word 0 advertises MAC and STATUS; word 1 is zero.
        assert_eq!(dev.read_reg(0x010, &ram), 0x0001_0020);
        assert_eq!(dev.read_reg(0x014, &ram), 0);
        dev.write_reg(0x014, 1, &mut ram);
        assert_eq!(dev.read_reg(0x010, &ram), 0);
        assert_eq!(dev.read_reg(0x014, &ram), 1);
        dev.write_reg(0x014, 0, &mut ram);

        // Config space: MAC bytes then link-up status.
        assert_eq!(dev.read_reg(0x100, &ram), 0x1200_5452);
        assert_eq!(dev.read_reg(0x104, &ram), 0x0001_5634);
        assert_eq!(dev.read_reg(0x108, &ram), 0);

        // Both queues exist and report the maximum size; queue 2 does not.
        for sel in 0..2u32 {
            dev.write_reg(R_QUEUE_SEL, sel, &mut ram);
            assert_eq!(dev.read_reg(R_QUEUE_NUM_MAX, &ram), 256);
            dev.write_reg(R_QUEUE_NUM, 16, &mut ram);
            dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_PFN, RX_PFN + sel, &mut ram);
            assert_eq!(dev.read_reg(R_QUEUE_NUM, &ram), 16);
            assert_eq!(dev.read_reg(R_QUEUE_ALIGN, &ram), PAGE);
            assert_eq!(dev.read_reg(R_QUEUE_PFN, &ram), RX_PFN + sel);
        }
        dev.write_reg(R_QUEUE_SEL, 2, &mut ram);
        assert_eq!(dev.read_reg(R_QUEUE_NUM_MAX, &ram), 0);
        assert_eq!(dev.read_reg(R_QUEUE_NUM, &ram), 0);

        // Status write/read, then reset to zero clears transport state but
        // leaves the MAC identity intact.
        dev.write_reg(R_STATUS, 7, &mut ram);
        assert_eq!(dev.read_reg(R_STATUS, &ram), 7);
        dev.write_reg(R_STATUS, 0, &mut ram);
        assert_eq!(dev.read_reg(R_STATUS, &ram), 0);
        assert_eq!(dev.read_reg(R_QUEUE_SEL, &ram), 0);
        assert_eq!(dev.read_reg(R_QUEUE_NUM, &ram), 0);
        assert_eq!(dev.read_reg(R_QUEUE_PFN, &ram), 0);
        assert_eq!(dev.read_reg(0x100, &ram), 0x1200_5452);

        // Guest feature bits store per feature word.
        dev.write_reg(R_GUEST_FEATURES_SEL, 0, &mut ram);
        dev.write_reg(R_GUEST_FEATURES, 0x20, &mut ram);
        assert_eq!(dev.read_reg(R_GUEST_FEATURES, &ram), 0x20);
        dev.write_reg(R_GUEST_FEATURES_SEL, 1, &mut ram);
        dev.write_reg(R_GUEST_FEATURES, 0xdead, &mut ram);
        assert_eq!(dev.read_reg(R_GUEST_FEATURES, &ram), 0);

        // Unknown offsets are total.
        dev.write_reg(0xffc, 0xdead_beef, &mut ram);
        assert_eq!(dev.read_reg(0xffc, &ram), 0);
    }

    #[test]
    fn tx_extracts_frame_and_strips_header() {
        let mut h = Harness::new();
        let frame = test_frame();
        let mut pkt = vec![0u8; VIRTIO_NET_HDR_LEN];
        pkt[0] = 0; // flags
        pkt.extend_from_slice(&frame);

        h.submit_tx(&pkt);
        assert!(h.dev.take_irq());
        assert!(!h.dev.take_irq());
        assert_eq!(h.dev.read_reg(R_INTERRUPT_STATUS, &h.ram), 1);

        let used = h.tx_used();
        assert_eq!(h.ram.read_u16(used + 2).unwrap(), 1);
        assert_eq!(h.ram.read_u32(used + 4).unwrap(), 0);
        assert_eq!(h.ram.read_u32(used + 8).unwrap(), pkt.len() as u32);

        assert_eq!(h.dev.drain_tx_frames(), vec![frame]);
        assert!(h.dev.drain_tx_frames().is_empty());
        assert!(h.dev.take_tx_frame().is_none());

        h.dev.write_reg(R_INTERRUPT_ACK, 1, &mut h.ram);
        assert_eq!(h.dev.read_reg(R_INTERRUPT_STATUS, &h.ram), 0);
    }

    #[test]
    fn tx_gathers_scattered_descriptors() {
        let mut h = Harness::new();
        let frame = test_frame();
        let header = [0u8; VIRTIO_NET_HDR_LEN];
        h.ram.load(TX_BUF, &header).unwrap();
        h.ram.load(TX_BUF + 32, &frame).unwrap();
        write_desc(
            &mut h.ram,
            TX_BASE,
            0,
            TX_BUF,
            VIRTIO_NET_HDR_LEN as u32,
            DESC_F_NEXT,
            1,
        );
        write_desc(
            &mut h.ram,
            TX_BASE,
            1,
            TX_BUF + 32,
            frame.len() as u32,
            0,
            0,
        );
        let avail = h.tx_avail();
        h.ram.write_u16(avail + 4, 0).unwrap();
        h.ram.write_u16(avail + 2, 1).unwrap();
        h.tx_avail_idx = 1;
        h.dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut h.ram);

        assert_eq!(h.dev.take_tx_frame(), Some(frame));
        assert!(h.dev.take_irq());
    }

    #[test]
    fn rx_delivers_frame_and_drops_without_buffer() {
        let mut h = Harness::new();
        let frame = test_frame();

        // No RX buffer posted: frame is dropped, no completion/IRQ.
        assert!(!h.dev.push_rx_frame(&mut h.ram, &frame));
        assert!(!h.dev.take_irq());
        assert_eq!(h.ram.read_u16(h.rx_used() + 2).unwrap(), 0);

        // Post one writable buffer and inject.
        h.add_rx_buffer(0, RX_BUF, 2048);
        assert!(h.dev.push_rx_frame(&mut h.ram, &frame));
        assert!(h.dev.take_irq());
        assert_eq!(h.dev.read_reg(R_INTERRUPT_STATUS, &h.ram), 1);

        let used = h.rx_used();
        assert_eq!(h.ram.read_u16(used + 2).unwrap(), 1);
        assert_eq!(h.ram.read_u32(used + 4).unwrap(), 0);
        let len = h.ram.read_u32(used + 8).unwrap() as usize;
        assert_eq!(len, VIRTIO_NET_HDR_LEN + frame.len());
        let data = h.ram.as_slice()[RX_BUF as usize..RX_BUF as usize + len].to_vec();
        assert_eq!(&data[..VIRTIO_NET_HDR_LEN], &[0u8; VIRTIO_NET_HDR_LEN]);
        assert_eq!(&data[VIRTIO_NET_HDR_LEN..], frame.as_slice());

        // Buffer consumed; a second injection has nowhere to go.
        assert!(!h.dev.push_rx_frame(&mut h.ram, &frame));
        assert_eq!(h.ram.read_u16(used + 2).unwrap(), 1);
    }

    #[test]
    fn rx_tiny_buffer_is_recycled_and_next_buffer_delivered() {
        let mut h = Harness::new();
        let frame = test_frame();

        // Descriptor 0 can only hold 4 bytes: recycled with length 0.
        h.add_rx_buffer(0, RX_BUF, 4);
        // Descriptor 1 is large enough.
        h.add_rx_buffer(1, RX_BUF + 0x100, 2048);
        assert!(h.dev.push_rx_frame(&mut h.ram, &frame));

        let used = h.rx_used();
        assert_eq!(h.ram.read_u16(used + 2).unwrap(), 2);
        assert_eq!(h.ram.read_u32(used + 4).unwrap(), 0);
        assert_eq!(h.ram.read_u32(used + 8).unwrap(), 0);
        assert_eq!(h.ram.read_u32(used + 12).unwrap(), 1);
        let len = h.ram.read_u32(used + 16).unwrap() as usize;
        assert_eq!(len, VIRTIO_NET_HDR_LEN + frame.len());
        let buf = (RX_BUF + 0x100) as usize;
        assert_eq!(
            &h.ram.as_slice()[buf + VIRTIO_NET_HDR_LEN..buf + len],
            frame.as_slice()
        );
    }

    #[test]
    fn malformed_and_unconfigured_rings_do_not_panic() {
        let mut dev = VirtioNet::new(MAC);
        let mut ram = Ram::new(64 * 1024);

        // Unconfigured queues: notifies and RX injection are harmless.
        dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut ram);
        assert!(!dev.take_irq());
        assert!(!dev.push_rx_frame(&mut ram, b"x"));
        assert!(dev.take_tx_frame().is_none());

        // Configure queues but point them out of range; malformed ring reads
        // must drop quietly.
        dev.write_reg(R_GUEST_PAGE_SIZE, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_SEL, 0, &mut ram);
        dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
        dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_PFN, 0xffff, &mut ram);
        dev.write_reg(R_QUEUE_SEL, 1, &mut ram);
        dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
        dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_PFN, 0xffff, &mut ram);
        dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut ram);
        assert!(!dev.push_rx_frame(&mut ram, b"x"));
        assert!(!dev.take_irq());

        // Zero queue num / pfn zero never touch low RAM.
        dev.write_reg(R_QUEUE_SEL, 1, &mut ram);
        dev.write_reg(R_QUEUE_NUM, 0, &mut ram);
        dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut ram);
        dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
        dev.write_reg(R_QUEUE_PFN, 0, &mut ram);
        dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut ram);
        assert!(dev.take_tx_frame().is_none());
    }

    #[test]
    fn invalid_descriptor_chain_is_dropped_on_tx() {
        let mut h = Harness::new();
        // Descriptor 0 points to descriptor 1 and back: a cycle.
        write_desc(&mut h.ram, TX_BASE, 0, TX_BUF, 32, DESC_F_NEXT, 1);
        write_desc(&mut h.ram, TX_BASE, 1, TX_BUF, 32, DESC_F_NEXT, 0);
        let avail = h.tx_avail();
        h.ram.write_u16(avail + 4, 0).unwrap();
        h.ram.write_u16(avail + 2, 1).unwrap();
        h.dev.write_reg(R_QUEUE_NOTIFY, TX_QUEUE as u32, &mut h.ram);
        assert!(!h.dev.take_irq());
        assert!(h.dev.take_tx_frame().is_none());
    }
}
