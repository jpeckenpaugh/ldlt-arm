/*!
 * Legacy virtio-mmio transport for a single 9P2000.u virtqueue.
 *
 * This is the Rust port of the JS oracle in `js/virtio.js`
 * (`VirtioMMIO` + `VirtioVring` + the `Virtio9P` request path), backed by the
 * `ldlt_arm9p` engine instead of `js/9p.js`.  It exposes exactly the device the
 * Linux 3.10 `v9fs` driver expects:
 *
 * ```text
 * MagicValue       0x000  0x74726976 ("virt")
 * Version          0x004  1
 * DeviceID         0x008  9 (9P transport)
 * VendorID         0x00c  0xffffffff
 * HostFeatures     0x010  bit 0 = VIRTIO_9P_MOUNT_TAG
 * ConfigSpace      0x100  u16 tag length + tag bytes
 * IRQ                    GIC SPI 47
 * ```
 *
 * Only queue 0 is modelled.  Descriptor/avail/used rings live in guest RAM and
 * are accessed exclusively through [`Ram`]'s bounds-checked accessors, so a
 * malformed guest ring can only drop a request, never panic.
 */

use alloc::boxed::Box;
use alloc::vec::Vec;

use ldlt_arm9p::{HostFs, Machine};

use crate::ram::Ram;

/// GIC SPI used by the virtio-mmio device.
pub const VIRTIO_IRQ: u32 = 47;

const MAGIC: u32 = 0x7472_6976; // "virt" little-endian
const VERSION: u32 = 1;
const DEVICE_ID: u32 = 9;
const VENDOR_ID: u32 = 0xffff_ffff;
const QUEUE_MAX: u32 = 256;
const DEFAULT_PAGE_SIZE: u32 = 4096;
const MAX_CHAIN: u32 = 256;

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

// 9P TWRITE request id (payload carried separately from the header).
const TWRITE: u8 = 118;

#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// A single legacy virtio-mmio 9P device.
pub struct Virtio9p {
    engine: Machine<Box<dyn HostFs>>,
    tag: Vec<u8>,

    host_features_sel: u32,
    guest_features: u32,
    guest_features_sel: u32,
    guest_page_size: u32,
    queue_sel: u32,
    queue_num: u32,
    queue_align: u32,
    queue_pfn: u32,
    status: u32,
    interrupt_status: u32,

    /// Next available-ring index the device has consumed.
    last_avail: u16,
    irq_pending: bool,
}

impl Virtio9p {
    /// Build a device exporting `host` under the 9P mount `tag`.
    pub fn new(host: Box<dyn HostFs>, tag: &[u8]) -> Self {
        // The virtio 9P config tag is a fixed 32-byte field; never let a
        // longer tag leak past it.
        let mut stored = tag.to_vec();
        stored.truncate(32);
        Virtio9p {
            engine: Machine::new(host),
            tag: stored,
            host_features_sel: 0,
            guest_features: 0,
            guest_features_sel: 0,
            guest_page_size: 0,
            queue_sel: 0,
            queue_num: 0,
            queue_align: 0,
            queue_pfn: 0,
            status: 0,
            interrupt_status: 0,
            last_avail: 0,
            irq_pending: false,
        }
    }

    /// Reset all transport state (the guest writes 0 to `Status`).  The host
    /// engine is retained; Linux re-runs `Tversion` after a reset, which
    /// clears the fid table.
    pub fn reset(&mut self) {
        self.host_features_sel = 0;
        self.guest_features = 0;
        self.guest_features_sel = 0;
        self.guest_page_size = 0;
        self.queue_sel = 0;
        self.queue_num = 0;
        self.queue_align = 0;
        self.queue_pfn = 0;
        self.status = 0;
        self.interrupt_status = 0;
        self.last_avail = 0;
        self.irq_pending = false;
    }

    /// Read a word-aligned register.  Unknown offsets read as zero.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        let offset = offset & !3;
        match offset {
            R_MAGIC => MAGIC,
            R_VERSION => VERSION,
            R_DEVICE_ID => DEVICE_ID,
            R_VENDOR_ID => VENDOR_ID,
            R_HOST_FEATURES => {
                // Word 0 carries VIRTIO_9P_MOUNT_TAG; other words are zero.
                if self.host_features_sel == 0 {
                    1
                } else {
                    0
                }
            }
            R_HOST_FEATURES_SEL => self.host_features_sel,
            R_GUEST_FEATURES => self.guest_features,
            R_GUEST_FEATURES_SEL => self.guest_features_sel,
            R_GUEST_PAGE_SIZE => self.guest_page_size,
            R_QUEUE_SEL => self.queue_sel,
            R_QUEUE_NUM_MAX => QUEUE_MAX,
            R_QUEUE_NUM => self.queue_num,
            R_QUEUE_ALIGN => self.queue_align,
            R_QUEUE_PFN => self.queue_pfn,
            R_INTERRUPT_STATUS => self.interrupt_status,
            R_STATUS => self.status,
            _ if (R_CONFIG..R_CONFIG + 0x100).contains(&offset) => {
                self.config_word(offset - R_CONFIG)
            }
            _ => 0,
        }
    }

    /// Write a word-aligned register.  `ram` supplies the guest rings.
    pub fn write_reg(&mut self, offset: u32, value: u32, ram: &mut Ram) {
        let offset = offset & !3;
        match offset {
            R_HOST_FEATURES_SEL => self.host_features_sel = value,
            R_GUEST_FEATURES => self.guest_features = value,
            R_GUEST_FEATURES_SEL => self.guest_features_sel = value,
            R_GUEST_PAGE_SIZE => self.guest_page_size = value,
            R_QUEUE_SEL => self.queue_sel = value,
            R_QUEUE_NUM => self.queue_num = value,
            R_QUEUE_ALIGN => self.queue_align = value,
            R_QUEUE_PFN => self.queue_pfn = value,
            R_QUEUE_NOTIFY => {
                // Legacy devices have a single queue; the notified index is
                // informational only.
                self.process_queue(ram);
            }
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

    /// True once after a queue notification produced completions.  The caller
    /// is responsible for raising [`VIRTIO_IRQ`].
    pub fn take_irq(&mut self) -> bool {
        let pending = self.irq_pending;
        self.irq_pending = false;
        pending
    }

    // --- config space -----------------------------------------------------

    fn config_byte(&self, index: u32) -> u8 {
        match index {
            0 => (self.tag.len() & 0xff) as u8,
            1 => ((self.tag.len() >> 8) & 0xff) as u8,
            n => self.tag.get((n - 2) as usize).copied().unwrap_or(0),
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

    fn queue_num_clamped(&self) -> u16 {
        let n = if self.queue_num > QUEUE_MAX {
            QUEUE_MAX
        } else {
            self.queue_num
        };
        n as u16
    }

    fn process_queue(&mut self, ram: &mut Ram) {
        let num = self.queue_num_clamped();
        if num == 0 {
            return;
        }
        let base = self.queue_pfn.wrapping_mul(self.page_size());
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
        while self.last_avail != avail_idx && processed < u32::from(num) {
            processed += 1;
            let slot = self.last_avail % num;
            let ring_off = match avail.checked_add(4 + u32::from(slot) * 2) {
                Some(v) => v,
                None => return,
            };
            let head = match ram.read_u16(ring_off) {
                Ok(v) => v,
                Err(_) => return,
            };
            self.last_avail = self.last_avail.wrapping_add(1);
            self.handle_head(ram, base, num, head);
        }
    }

    fn handle_head(&mut self, ram: &mut Ram, base: u32, num: u16, head: u16) {
        let mut readable: Vec<Desc> = Vec::new();
        let mut writable: Vec<Desc> = Vec::new();

        let mut idx = head;
        for _ in 0..MAX_CHAIN {
            let desc = match read_desc(ram, base, idx, num) {
                Some(d) => d,
                None => return,
            };
            if desc.flags & DESC_F_WRITE != 0 {
                writable.push(desc);
            } else if writable.is_empty() {
                readable.push(desc);
            }
            if desc.flags & DESC_F_NEXT == 0 {
                break;
            }
            idx = desc.next;
        }

        let total_readable = stream_len(&readable);
        if total_readable < 7 {
            return;
        }

        let header = match gather(ram, &readable, 0, 7) {
            Some(h) if h.len() == 7 => h,
            _ => return,
        };
        let size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let id = header[4];

        // TWRITE carries its payload in the readable chain; the 9P `size`
        // field may cover only the 23-byte header, so use the count at offset
        // 19 to size the reconstructed frame.
        let mut needed = size as usize;
        if id == TWRITE {
            if let Some(count_bytes) = gather(ram, &readable, 19, 4) {
                if count_bytes.len() == 4 {
                    let count = u32::from_le_bytes([
                        count_bytes[0],
                        count_bytes[1],
                        count_bytes[2],
                        count_bytes[3],
                    ]);
                    needed = 23usize.saturating_add(count as usize);
                }
            }
        }
        if needed < 7 {
            needed = 7;
        }
        if needed > total_readable {
            needed = total_readable;
        }

        let mut frame = match gather(ram, &readable, 0, needed) {
            Some(f) => f,
            None => return,
        };
        frame.resize(needed, 0);
        // Patch the 9P size field so the engine sees a complete message.
        frame[0..4].copy_from_slice(&(needed as u32).to_le_bytes());

        let reply = self.engine.handle(&frame);

        // A reply that does not fit the writable chain is dropped rather than
        // corrupting guest memory.
        if reply.len() > stream_len(&writable) {
            return;
        }
        if write_stream(ram, &writable, &reply).is_none() {
            return;
        }

        self.consume(ram, base, num, head, reply.len() as u32);
    }

    fn consume(&mut self, ram: &mut Ram, base: u32, num: u16, head: u16, len: u32) {
        let used = match used_addr(base, num, self.queue_align) {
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
        // KI-8: the used ring holds only `num` elements, so index it modulo
        // the queue size.  The raw used index is only 16 bits and wraps.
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
    use alloc::collections::BTreeMap;

    use ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

    // --- in-memory HostFs -------------------------------------------------

    struct Node {
        name: Vec<u8>,
        parent: u32,
        is_dir: bool,
        data: Vec<u8>,
    }

    struct MockFs {
        nodes: BTreeMap<u32, Node>,
        next: u32,
    }

    impl MockFs {
        fn new() -> Self {
            let mut nodes = BTreeMap::new();
            nodes.insert(
                1,
                Node {
                    name: Vec::new(),
                    parent: 1,
                    is_dir: true,
                    data: Vec::new(),
                },
            );
            let mut fs = MockFs { nodes, next: 2 };
            fs.add_file(1, b"hello", b"hi there");
            fs.add_file(1, b"empty", b"");
            fs
        }

        fn add_file(&mut self, parent: u32, name: &[u8], data: &[u8]) -> u32 {
            let id = self.next;
            self.next += 1;
            self.nodes.insert(
                id,
                Node {
                    name: name.to_vec(),
                    parent,
                    is_dir: false,
                    data: data.to_vec(),
                },
            );
            id
        }

        fn child(&self, dir: u32, name: &[u8]) -> Option<u32> {
            self.nodes
                .iter()
                .find(|(_, n)| n.parent == dir && n.name == name && n.name != b"/")
                .map(|(id, _)| *id)
        }
    }

    impl HostFs for MockFs {
        fn root(&mut self) -> Result<Entry, Errno> {
            Ok(Entry(1))
        }

        fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
            self.child(dir.0, name).map(Entry).ok_or(Errno::NotFound)
        }

        fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
            let n = self.nodes.get(&entry.0).ok_or(Errno::NotFound)?;
            Ok(Meta {
                is_dir: n.is_dir,
                size: n.data.len() as u64,
                mtime_ms: 0,
                mode: 0,
            })
        }

        fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
            let n = self.nodes.get(&entry.0).ok_or(Errno::NotFound)?;
            let start = usize::try_from(offset).map_err(|_| Errno::Inval)?;
            if start >= n.data.len() {
                return Ok(Vec::new());
            }
            let end = core::cmp::min(start + count as usize, n.data.len());
            Ok(n.data[start..end].to_vec())
        }

        fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
            let n = self.nodes.get_mut(&entry.0).ok_or(Errno::NotFound)?;
            let start = usize::try_from(offset).map_err(|_| Errno::Inval)?;
            let end = start + data.len();
            if n.data.len() < end {
                n.data.resize(end, 0);
            }
            n.data[start..end].copy_from_slice(data);
            Ok(data.len() as u32)
        }

        fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
            let mut out = Vec::new();
            for (id, n) in &self.nodes {
                if n.parent == entry.0 && n.name != b"/" && *id != entry.0 {
                    out.push(DirEntry {
                        name: n.name.clone(),
                        entry: Entry(*id),
                    });
                }
            }
            Ok(out)
        }

        fn create(&mut self, _dir: Entry, _name: &[u8], _is_dir: bool) -> Result<Entry, Errno> {
            Err(Errno::NotSupported)
        }

        fn remove(&mut self, _entry: Entry) -> Result<(), Errno> {
            Err(Errno::NotSupported)
        }

        fn rename(&mut self, _dir: Entry, _old: &[u8], _new: &[u8]) -> Result<Entry, Errno> {
            Err(Errno::NotSupported)
        }

        fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
            let n = self.nodes.get_mut(&entry.0).ok_or(Errno::NotFound)?;
            n.data.clear();
            Ok(entry)
        }
    }

    // --- vring helpers ----------------------------------------------------

    const PAGE: u32 = 4096;
    const BASE: u32 = PAGE; // QueuePFN = 1
    const NUM: u16 = 8;
    const REQ_ADDR: u32 = 0x3000;
    const REP_ADDR: u32 = 0x5000;
    const REP_CAP: u32 = 4096;

    struct Harness {
        dev: Virtio9p,
        ram: Ram,
        avail_idx: u16,
    }

    impl Harness {
        fn new(fs: MockFs) -> Self {
            let mut dev = Virtio9p::new(Box::new(fs), b"share");
            let mut ram = Ram::new(64 * 1024);
            dev.write_reg(R_GUEST_PAGE_SIZE, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
            dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
            dev.write_reg(R_QUEUE_PFN, BASE / PAGE, &mut ram);
            Harness {
                dev,
                ram,
                avail_idx: 0,
            }
        }

        fn avail_addr(&self) -> u32 {
            BASE + u32::from(NUM) * 16
        }

        fn used_addr(&self) -> u32 {
            used_addr(BASE, NUM, PAGE).unwrap()
        }

        /// Enqueue one request head and notify; returns the reply bytes.
        fn submit(&mut self, req: &[u8]) -> Vec<u8> {
            self.ram.load(REQ_ADDR, req).unwrap();

            // Descriptor 0: readable request.  Descriptor 1: writable reply.
            write_desc(&mut self.ram, 0, REQ_ADDR, req.len() as u32, DESC_F_NEXT, 1);
            write_desc(&mut self.ram, 1, REP_ADDR, REP_CAP, DESC_F_WRITE, 0);

            let avail = self.avail_addr();
            let slot = u32::from(self.avail_idx % NUM);
            self.ram.write_u16(avail + 4 + slot * 2, 0).unwrap();
            self.avail_idx = self.avail_idx.wrapping_add(1);
            self.ram.write_u16(avail + 2, self.avail_idx).unwrap();

            self.dev.write_reg(R_QUEUE_NOTIFY, 0, &mut self.ram);
            assert_eq!(
                self.dev.read_reg(R_INTERRUPT_STATUS) & 1,
                1,
                "device raised no interrupt"
            );

            let used = self.used_addr();
            let idx = self.ram.read_u16(used + 2).unwrap();
            assert_eq!(idx, self.avail_idx, "used index must track completions");
            let elem = used + 4 + u32::from((idx - 1) % NUM) * 8;
            assert_eq!(self.ram.read_u32(elem).unwrap(), 0, "used elem id");
            let len = self.ram.read_u32(elem + 4).unwrap() as usize;

            self.ram.as_slice()[REP_ADDR as usize..REP_ADDR as usize + len].to_vec()
        }
    }

    fn write_desc(ram: &mut Ram, index: u32, addr: u32, len: u32, flags: u16, next: u16) {
        let d = BASE + index * 16;
        ram.write_u32(d, addr).unwrap();
        ram.write_u32(d + 4, 0).unwrap();
        ram.write_u32(d + 8, len).unwrap();
        ram.write_u16(d + 12, flags).unwrap();
        ram.write_u16(d + 14, next).unwrap();
    }

    fn le16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }

    fn tversion(tag: u16, msize: u32) -> Vec<u8> {
        let mut v = Vec::new();
        let body = b"9P2000";
        let size = 7 + 4 + 2 + body.len();
        v.extend_from_slice(&(size as u32).to_le_bytes());
        v.push(100);
        v.extend_from_slice(&le16(tag));
        v.extend_from_slice(&msize.to_le_bytes());
        v.extend_from_slice(&le16(body.len() as u16));
        v.extend_from_slice(body);
        v
    }

    fn tattach(tag: u16, fid: u32) -> Vec<u8> {
        let mut v = Vec::new();
        let uname = b"";
        let aname = b"";
        let size = 7 + 4 + 4 + 2 + uname.len() + 2 + aname.len() + 4;
        v.extend_from_slice(&(size as u32).to_le_bytes());
        v.push(104);
        v.extend_from_slice(&le16(tag));
        v.extend_from_slice(&fid.to_le_bytes());
        v.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // afid
        v.extend_from_slice(&le16(uname.len() as u16));
        v.extend_from_slice(uname);
        v.extend_from_slice(&le16(aname.len() as u16));
        v.extend_from_slice(aname);
        v.extend_from_slice(&0u32.to_le_bytes()); // n_uname
        v
    }

    fn twalk(tag: u16, fid: u32, newfid: u32, name: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        let size = 7 + 4 + 4 + 2 + 2 + name.len();
        v.extend_from_slice(&(size as u32).to_le_bytes());
        v.push(110);
        v.extend_from_slice(&le16(tag));
        v.extend_from_slice(&fid.to_le_bytes());
        v.extend_from_slice(&newfid.to_le_bytes());
        v.extend_from_slice(&le16(1));
        v.extend_from_slice(&le16(name.len() as u16));
        v.extend_from_slice(name);
        v
    }

    fn tread(tag: u16, fid: u32, offset: u64, count: u32) -> Vec<u8> {
        let mut v = Vec::new();
        let size = 7 + 4 + 8 + 4;
        v.extend_from_slice(&(size as u32).to_le_bytes());
        v.push(116);
        v.extend_from_slice(&le16(tag));
        v.extend_from_slice(&fid.to_le_bytes());
        v.extend_from_slice(&offset.to_le_bytes());
        v.extend_from_slice(&count.to_le_bytes());
        v
    }

    // --- tests ------------------------------------------------------------

    #[test]
    fn registers_and_config_tag() {
        let mut dev = Virtio9p::new(Box::new(MockFs::new()), b"share");
        assert_eq!(dev.read_reg(0x000), 0x7472_6976);
        assert_eq!(dev.read_reg(0x004), 1);
        assert_eq!(dev.read_reg(0x008), 9);
        assert_eq!(dev.read_reg(0x00c), 0xffff_ffff);
        assert_eq!(dev.read_reg(0x010), 1);
        assert_eq!(dev.read_reg(0x014), 0);
        dev.write_reg(0x014, 1, &mut Ram::new(16));
        assert_eq!(dev.read_reg(0x010), 0);
        assert_eq!(dev.read_reg(0x034), 256);

        // Config: u16 length then bytes, little-endian.
        assert_eq!(dev.read_reg(0x100), 0x6873_0005); // 's','h', len=5
                                                      // Bytes 4..8: 'a', 'r', 'e', 0.
        assert_eq!(dev.read_reg(0x104), 0x0065_7261);
        // Out-of-tag config reads are zero.
        assert_eq!(dev.read_reg(0x120), 0);

        dev.reset();
        assert_eq!(dev.read_reg(0x010), 1); // host feature bit persists
        assert_eq!(dev.read_reg(0x100), 0x6873_0005); // tag persists
        assert_eq!(dev.read_reg(0x038), 0);
        assert_eq!(dev.read_reg(0x040), 0);
    }

    #[test]
    fn tversion_roundtrip_and_irq() {
        let mut h = Harness::new(MockFs::new());
        let reply = h.submit(&tversion(0x1234, 8192));

        assert!(reply.len() >= 7);
        assert_eq!(reply[4], 101, "Rversion");
        assert_eq!(u16::from_le_bytes([reply[5], reply[6]]), 0x1234);
        assert_eq!(
            u32::from_le_bytes([reply[7], reply[8], reply[9], reply[10]]),
            8192
        );
        assert!(h.dev.take_irq());
        assert!(!h.dev.take_irq());
        assert_eq!(h.dev.read_reg(R_INTERRUPT_STATUS), 1);
        h.dev.write_reg(R_INTERRUPT_ACK, 1, &mut h.ram);
        assert_eq!(h.dev.read_reg(R_INTERRUPT_STATUS), 0);
    }

    #[test]
    fn attach_walk_read_file() {
        let mut h = Harness::new(MockFs::new());
        h.submit(&tversion(1, 8192));

        let r = h.submit(&tattach(2, 0));
        assert_eq!(r[4], 105, "Rattach");

        let r = h.submit(&twalk(3, 0, 1, b"hello"));
        assert_eq!(r[4], 111, "Rwalk");
        assert_eq!(u16::from_le_bytes([r[7], r[8]]), 1, "one qid");

        let r = h.submit(&tread(4, 1, 0, 64));
        assert_eq!(r[4], 117, "Rread");
        let n = u32::from_le_bytes([r[7], r[8], r[9], r[10]]) as usize;
        assert_eq!(&r[11..11 + n], b"hi there");
    }

    #[test]
    fn used_ring_index_wraps_modulo_queue_num() {
        let mut h = Harness::new(MockFs::new());
        let used = h.used_addr();
        let after_ring = used + 4 + u32::from(NUM) * 8;

        // 300 completions > QueueNum: used idx is 300 and slot 300 % 8 = 4.
        for i in 0..300u16 {
            let reply = h.submit(&tversion(i, 8192));
            assert_eq!(reply[4], 101);
        }
        assert_eq!(h.ram.read_u16(used + 2).unwrap(), 300);
        let slot = used + 4 + u32::from(300u16 % NUM) * 8;
        assert_eq!(h.ram.read_u32(slot).unwrap(), 0);
        assert!(h.ram.read_u32(slot + 4).unwrap() > 0);

        // Nothing written past the used element array.
        for addr in after_ring..after_ring + 16 {
            assert_eq!(h.ram.read_u8(addr).unwrap(), 0, "write past used ring");
        }
    }

    #[test]
    fn empty_and_unconfigured_queue_do_not_panic() {
        let mut dev = Virtio9p::new(Box::new(MockFs::new()), b"share");
        let mut ram = Ram::new(64 * 1024);
        // No queue configured.
        dev.write_reg(R_QUEUE_NOTIFY, 0, &mut ram);
        assert!(!dev.take_irq());

        // Queue configured but avail index zero / null head.
        dev.write_reg(R_GUEST_PAGE_SIZE, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
        dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_PFN, 1, &mut ram);
        dev.write_reg(R_QUEUE_NOTIFY, 0, &mut ram);
        assert!(!dev.take_irq());

        // Avail index advertises a descriptor that is not a valid chain.
        let avail = BASE + u32::from(NUM) * 16;
        ram.write_u16(avail + 4, 0xffff).unwrap();
        ram.write_u16(avail + 2, 1).unwrap();
        dev.write_reg(R_QUEUE_NOTIFY, 0, &mut ram);

        // Out-of-range writes / reads are total.
        dev.write_reg(0xffc, 0xdead_beef, &mut ram);
        assert_eq!(dev.read_reg(0xffc), 0);
    }

    #[test]
    fn small_reply_buffer_is_dropped_without_panic() {
        let mut dev = Virtio9p::new(Box::new(MockFs::new()), b"share");
        let mut ram = Ram::new(64 * 1024);
        dev.write_reg(R_GUEST_PAGE_SIZE, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_NUM, u32::from(NUM), &mut ram);
        dev.write_reg(R_QUEUE_ALIGN, PAGE, &mut ram);
        dev.write_reg(R_QUEUE_PFN, 1, &mut ram);

        let req = tversion(1, 8192);
        ram.load(REQ_ADDR, &req).unwrap();
        write_desc(&mut ram, 0, REQ_ADDR, req.len() as u32, DESC_F_NEXT, 1);
        write_desc(&mut ram, 1, REP_ADDR, 4, DESC_F_WRITE, 0); // too small
        let avail = BASE + u32::from(NUM) * 16;
        ram.write_u16(avail + 4, 0).unwrap();
        ram.write_u16(avail + 2, 1).unwrap();
        dev.write_reg(R_QUEUE_NOTIFY, 0, &mut ram);
        // Dropped: no completion, no IRQ, no panic.
        assert!(!dev.take_irq());
        assert_eq!(
            ram.read_u16(used_addr(BASE, NUM, PAGE).unwrap() + 2)
                .unwrap(),
            0
        );
    }

    #[test]
    fn twrite_count_sizes_scattered_frame() {
        // A Twrite whose 9P size field covers only the 23-byte header while the
        // payload lives in a second readable descriptor.
        let mut h = Harness::new(MockFs::new());
        h.submit(&tversion(1, 8192));
        h.submit(&tattach(2, 0));

        // Open fid 1 for write first (walk to hello, open O_WRONLY).
        h.submit(&twalk(3, 0, 1, b"hello"));
        let mut open = Vec::new();
        open.extend_from_slice(&(7u32 + 4 + 1).to_le_bytes());
        open.push(112);
        open.extend_from_slice(&1u16.to_le_bytes());
        open.extend_from_slice(&1u32.to_le_bytes());
        open.push(1); // O_WRONLY
        let r = h.submit(&open);
        assert_eq!(r[4], 113, "Ropen");

        let payload = b"written!";
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&(23u32).to_le_bytes());
        hdr.push(TWRITE);
        hdr.extend_from_slice(&4u16.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes()); // fid
        hdr.extend_from_slice(&0u64.to_le_bytes()); // offset
        hdr.extend_from_slice(&(payload.len() as u32).to_le_bytes()); // count

        // Two readable descriptors: header (23 bytes) then payload.
        h.ram.load(REQ_ADDR, &hdr).unwrap();
        h.ram.load(REQ_ADDR + 64, payload).unwrap();
        write_desc(&mut h.ram, 0, REQ_ADDR, hdr.len() as u32, DESC_F_NEXT, 1);
        write_desc(
            &mut h.ram,
            1,
            REQ_ADDR + 64,
            payload.len() as u32,
            DESC_F_NEXT,
            2,
        );
        write_desc(&mut h.ram, 2, REP_ADDR, REP_CAP, DESC_F_WRITE, 0);
        let avail = h.avail_addr();
        let slot = u32::from(h.avail_idx % NUM);
        h.ram.write_u16(avail + 4 + slot * 2, 0).unwrap();
        h.avail_idx = h.avail_idx.wrapping_add(1);
        h.ram.write_u16(avail + 2, h.avail_idx).unwrap();
        h.dev.write_reg(R_QUEUE_NOTIFY, 0, &mut h.ram);

        let used = h.used_addr();
        let idx = h.ram.read_u16(used + 2).unwrap();
        assert_eq!(idx, h.avail_idx);
        let len = h
            .ram
            .read_u32(used + 4 + u32::from((idx - 1) % NUM) * 8 + 4)
            .unwrap() as usize;
        let reply = h.ram.as_slice()[REP_ADDR as usize..REP_ADDR as usize + len].to_vec();
        assert_eq!(reply[4], 119, "Rwrite");
        assert_eq!(
            u32::from_le_bytes([reply[7], reply[8], reply[9], reply[10]]),
            payload.len() as u32
        );
    }
}
