//! Deterministic robustness/fuzz tests: arbitrary frames must not panic.

use ldlt_arm9p::proto::*;
use ldlt_arm9p::wire::Writer;
use ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Machine, Meta};

struct EmptyFs;

impl HostFs for EmptyFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(Entry(1))
    }
    fn lookup(&mut self, _d: Entry, _n: &[u8]) -> Result<Entry, Errno> {
        Err(Errno::NotFound)
    }
    fn meta(&mut self, _e: Entry) -> Result<Meta, Errno> {
        Ok(Meta {
            is_dir: true,
            size: 0,
            mtime_ms: 0,
            mode: 0o755,
        })
    }
    fn read(&mut self, _e: Entry, _o: u64, _c: u32) -> Result<Vec<u8>, Errno> {
        Ok(Vec::new())
    }
    fn write(&mut self, _e: Entry, _o: u64, d: &[u8]) -> Result<u32, Errno> {
        Ok(d.len() as u32)
    }
    fn read_dir(&mut self, _e: Entry) -> Result<Vec<DirEntry>, Errno> {
        Ok(Vec::new())
    }
    fn create(&mut self, _d: Entry, _n: &[u8], _i: bool) -> Result<Entry, Errno> {
        Ok(Entry(2))
    }
    fn remove(&mut self, _e: Entry) -> Result<(), Errno> {
        Ok(())
    }
    fn rename(&mut self, _d: Entry, _o: &[u8], _n: &[u8]) -> Result<Entry, Errno> {
        Ok(Entry(2))
    }
    fn truncate(&mut self, e: Entry) -> Result<Entry, Errno> {
        Ok(e)
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 32) as u32
    }
}

fn frame(id: u8, tag: u16, body: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32((HEADER_SIZE + body.len()) as u32);
    w.u8(id);
    w.u16(tag);
    w.bytes(body);
    w.into_vec()
}

fn assert_well_formed(reply: &[u8]) {
    assert!(reply.len() >= HEADER_SIZE, "short reply: {}", reply.len());
    let size = u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]) as usize;
    assert_eq!(size, reply.len(), "size field mismatch");
}

#[test]
fn arbitrary_bytes_do_not_panic() {
    let mut m = Machine::new(EmptyFs);
    let mut rng = Rng(0x1234_5678_9abc_def0);
    for _ in 0..5000 {
        let len = (rng.next() as usize) % 512;
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push((rng.next() & 0xff) as u8);
        }
        let reply = m.handle(&buf);
        assert_well_formed(&reply);
    }
}

#[test]
fn every_message_id_with_random_body_does_not_panic() {
    let mut m = Machine::new(EmptyFs);
    let mut rng = Rng(0xdead_beef_0bad_f00d);
    for id in 0u16..=255 {
        for _ in 0..64 {
            let len = (rng.next() as usize) % 96;
            let mut body = Vec::with_capacity(len);
            for _ in 0..len {
                body.push((rng.next() & 0xff) as u8);
            }
            let reply = m.handle(&frame(id as u8, (rng.next() & 0xffff) as u16, &body));
            assert_well_formed(&reply);
        }
    }
}

#[test]
fn oversized_counts_and_walk_names_are_rejected() {
    let mut m = Machine::new(EmptyFs);
    // Negotiate a small msize.
    let mut b = Writer::new();
    b.u32(8192);
    b.string(b"9P2000.u");
    m.handle(&frame(TVERSION, 1, &b.into_vec()));

    // Tread with count > msize must Rerror, not allocate.
    let mut b = Writer::new();
    b.u32(1);
    b.u64(0);
    b.u32(0xffff_ffff);
    let reply = m.handle(&frame(TREAD, 2, &b.into_vec()));
    assert_eq!(reply[4], RERROR);

    // Twalk with an absurd nwname must Rerror, not allocate a huge vector.
    let mut b = Writer::new();
    b.u32(1);
    b.u32(2);
    b.u16(0xffff);
    let reply = m.handle(&frame(TWALK, 3, &b.into_vec()));
    assert_eq!(reply[4], RERROR);
}

#[test]
fn valid_headers_with_random_fields_do_not_panic() {
    let mut m = Machine::new(EmptyFs);
    let mut rng = Rng(0x0f0f_0f0f_1234_4321);
    for _ in 0..500 {
        let mut b = Writer::new();
        b.u32(8192);
        b.string(b"9P2000.u");
        m.handle(&frame(TVERSION, 1, &b.into_vec()));

        let id = 100 + (rng.next() % 27) as u8; // 100..126
        let tag = (rng.next() & 0xffff) as u16;
        let len = (rng.next() as usize) % 128;
        let mut body = Vec::with_capacity(len);
        for _ in 0..len {
            body.push((rng.next() & 0xff) as u8);
        }
        let reply = m.handle(&frame(id, tag, &body));
        assert_well_formed(&reply);
    }
}
