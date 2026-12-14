//! End-to-end protocol tests against an in-memory filesystem.

use std::collections::BTreeMap;

use ldlt_arm9p::proto::*;
use ldlt_arm9p::wire::{Reader, Writer};
use ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Machine, Meta};

// ---------------------------------------------------------------------------
// In-memory HostFs
// ---------------------------------------------------------------------------

struct Node {
    name: Vec<u8>,
    is_dir: bool,
    data: Vec<u8>,
    mtime: u32,
    parent: Option<u32>,
    children: BTreeMap<Vec<u8>, u32>,
}

struct MemFs {
    nodes: BTreeMap<u32, Node>,
    next: u32,
    clock: u32,
}

impl MemFs {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            1,
            Node {
                name: b"/".to_vec(),
                is_dir: true,
                data: Vec::new(),
                mtime: 1000,
                parent: None,
                children: BTreeMap::new(),
            },
        );
        MemFs {
            nodes,
            next: 2,
            clock: 5000,
        }
    }

    fn add_file(&mut self, parent: u32, name: &[u8], data: &[u8]) -> u32 {
        let id = self.next;
        self.next += 1;
        self.nodes.insert(
            id,
            Node {
                name: name.to_vec(),
                is_dir: false,
                data: data.to_vec(),
                mtime: 2000,
                parent: Some(parent),
                children: BTreeMap::new(),
            },
        );
        self.nodes
            .get_mut(&parent)
            .unwrap()
            .children
            .insert(name.to_vec(), id);
        id
    }

    fn node(&self, e: Entry) -> Result<&Node, Errno> {
        self.nodes.get(&e.0).ok_or(Errno::NotFound)
    }

    fn node_mut(&mut self, e: Entry) -> Result<&mut Node, Errno> {
        self.nodes.get_mut(&e.0).ok_or(Errno::NotFound)
    }
}

impl HostFs for MemFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(Entry(1))
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        let d = self.node(dir)?;
        if !d.is_dir {
            return Err(Errno::NotDir);
        }
        d.children
            .get(name)
            .map(|id| Entry(*id))
            .ok_or(Errno::NotFound)
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        let n = self.node(entry)?;
        Ok(Meta {
            is_dir: n.is_dir,
            size: n.data.len() as u64,
            mtime_ms: n.mtime,
            mode: if n.is_dir { 0o755 } else { 0o644 },
        })
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        let n = self.node(entry)?;
        if n.is_dir {
            return Err(Errno::IsDir);
        }
        let start = offset as usize;
        if start >= n.data.len() {
            return Ok(Vec::new());
        }
        let end = std::cmp::min(start + count as usize, n.data.len());
        Ok(n.data[start..end].to_vec())
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        let clock = self.clock;
        let n = self.node_mut(entry)?;
        if n.is_dir {
            return Err(Errno::IsDir);
        }
        let off = offset as usize;
        if off > n.data.len() {
            n.data.resize(off, 0);
        }
        if off + data.len() > n.data.len() {
            n.data.resize(off + data.len(), 0);
        }
        n.data[off..off + data.len()].copy_from_slice(data);
        n.mtime = clock;
        Ok(data.len() as u32)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        let n = self.node(entry)?;
        if !n.is_dir {
            return Err(Errno::NotDir);
        }
        Ok(n.children
            .iter()
            .map(|(name, id)| DirEntry {
                name: name.clone(),
                entry: Entry(*id),
            })
            .collect())
    }

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        if !self.node(dir)?.is_dir {
            return Err(Errno::NotDir);
        }
        if self.node(dir)?.children.contains_key(name) {
            return Err(Errno::Exists);
        }
        let id = self.next;
        self.next += 1;
        self.node_mut(dir)?.children.insert(name.to_vec(), id);
        self.nodes.insert(
            id,
            Node {
                name: name.to_vec(),
                is_dir,
                data: Vec::new(),
                mtime: self.clock,
                parent: Some(dir.0),
                children: BTreeMap::new(),
            },
        );
        Ok(Entry(id))
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        let n = self.node(entry)?;
        let parent = n.parent.ok_or(Errno::Perm)?;
        let name = n.name.clone();
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.remove(&name);
        }
        self.nodes.remove(&entry.0);
        Ok(())
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        let child = *self.node(dir)?.children.get(old).ok_or(Errno::NotFound)?;
        {
            let d = self.node_mut(dir)?;
            d.children.remove(old);
            d.children.insert(new.to_vec(), child);
        }
        self.nodes.get_mut(&child).unwrap().name = new.to_vec();
        Ok(Entry(child))
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        let clock = self.clock;
        let n = self.node_mut(entry)?;
        if n.is_dir {
            return Err(Errno::IsDir);
        }
        n.data.clear();
        n.mtime = clock;
        Ok(entry)
    }

    fn now_ms(&self) -> u32 {
        self.clock
    }
}

// ---------------------------------------------------------------------------
// Frame builders / parsers
// ---------------------------------------------------------------------------

fn frame(id: u8, tag: u16, body: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32((HEADER_SIZE + body.len()) as u32);
    w.u8(id);
    w.u16(tag);
    w.bytes(body);
    w.into_vec()
}

fn tversion(msize: u32, version: &[u8]) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(msize);
    b.string(version);
    frame(TVERSION, 0xffff, &b.into_vec())
}

fn tattach(fid: u32) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.u32(u32::MAX); // afid
    b.string(b"nobody");
    b.string(b""); // aname
    b.u32(u32::MAX);
    frame(TATTACH, 1, &b.into_vec())
}

fn twalk(fid: u32, newfid: u32, names: &[&[u8]]) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.u32(newfid);
    b.u16(names.len() as u16);
    for n in names {
        b.string(n);
    }
    frame(TWALK, 2, &b.into_vec())
}

fn topen(fid: u32, mode: u8) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.u8(mode);
    frame(TOPEN, 3, &b.into_vec())
}

fn tcreate(fid: u32, name: &[u8], perm: u32, mode: u8, ext: &[u8]) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.string(name);
    b.u32(perm);
    b.u8(mode);
    b.string(ext);
    frame(TCREATE, 4, &b.into_vec())
}

fn tread(fid: u32, offset: u64, count: u32) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.u64(offset);
    b.u32(count);
    frame(TREAD, 5, &b.into_vec())
}

fn twrite(fid: u32, offset: u64, data: &[u8]) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    b.u64(offset);
    b.u32(data.len() as u32);
    b.bytes(data);
    frame(TWRITE, 6, &b.into_vec())
}

fn tclunk(fid: u32) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    frame(TCLUNK, 7, &b.into_vec())
}

fn tremove(fid: u32) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    frame(TREMOVE, 8, &b.into_vec())
}

fn tstat(fid: u32) -> Vec<u8> {
    let mut b = Writer::new();
    b.u32(fid);
    frame(TSTAT, 9, &b.into_vec())
}

fn stat_blob(name: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u16(0); // size, patched
    w.u16(0);
    w.u32(0);
    w.qid(&Qid {
        typ: 0,
        version: 0,
        path: 0,
    });
    w.u32(0o644);
    w.u32(0);
    w.u32(0);
    w.u64(0);
    w.string(name);
    w.string(b"root");
    w.string(b"root");
    w.string(b"root");
    w.string(b".u");
    w.u32(0);
    w.u32(0);
    w.u32(0);
    let mut v = w.into_vec();
    let n = (v.len() - 2) as u16;
    v[0..2].copy_from_slice(&n.to_le_bytes());
    v
}

fn twstat(fid: u32, name: &[u8]) -> Vec<u8> {
    let st = stat_blob(name);
    let mut b = Writer::new();
    b.u32(fid);
    b.u16(st.len() as u16); // message-level stat[n] length
    b.bytes(&st);
    frame(TWSTAT, 10, &b.into_vec())
}

fn parse(frame: &[u8]) -> (u8, u16, Vec<u8>) {
    let mut r = Reader::new(frame);
    let _size = r.u32().unwrap();
    let id = r.u8().unwrap();
    let tag = r.u16().unwrap();
    (id, tag, frame[r.pos()..].to_vec())
}

fn read_count(body: &[u8]) -> (u32, &[u8]) {
    let mut r = Reader::new(body);
    let n = r.u32().unwrap();
    (n, &body[r.pos()..])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn boot() -> Machine<MemFs> {
    let mut fs = MemFs::new();
    fs.add_file(1, b"hello.txt", b"hello world");
    fs.add_file(1, b"empty", b"");
    Machine::new(fs)
}

#[test]
fn version_negotiates_msize_and_proto() {
    let mut m = boot();
    let (id, tag, body) = parse(&m.handle(&tversion(65536, b"9P2000.u")));
    assert_eq!(id, RVERSION);
    assert_eq!(tag, 0xffff);

    let mut r = Reader::new(&body);
    assert_eq!(r.u32().unwrap(), MAX_MSIZE);
    assert_eq!(r.string().unwrap(), b"9P2000.u");
}

#[test]
fn version_accepts_default_9p2000_negotiation() {
    // The guest mounts with no `version=` option, so Linux sends "9P2000".
    let mut m = boot();
    let (id, _, body) = parse(&m.handle(&tversion(8192, b"9P2000")));
    assert_eq!(id, RVERSION);
    let mut r = Reader::new(&body);
    assert_eq!(r.u32().unwrap(), 8192);
    assert_eq!(r.string().unwrap(), VERSION);
}

#[test]
fn attach_walk_open_read_clunk() {
    let mut m = boot();

    let (id, _, body) = parse(&m.handle(&tattach(1)));
    assert_eq!(id, RATTACH);
    let mut r = Reader::new(&body);
    assert_eq!(r.qid().unwrap().typ & QT_DIR, QT_DIR);

    let (id, _, body) = parse(&m.handle(&twalk(1, 2, &[b"hello.txt"])));
    assert_eq!(id, RWALK);
    let mut r = Reader::new(&body);
    assert_eq!(r.u16().unwrap(), 1);
    assert_eq!(r.qid().unwrap().typ & QT_DIR, 0);

    let (id, _, _) = parse(&m.handle(&topen(2, 0)));
    assert_eq!(id, ROPEN);

    let (id, _, body) = parse(&m.handle(&tread(2, 0, 5)));
    assert_eq!(id, RREAD);
    let (n, data) = read_count(&body);
    assert_eq!(n, 5);
    assert_eq!(&data[..5], b"hello");

    let (id, _, _) = parse(&m.handle(&tclunk(2)));
    assert_eq!(id, RCLUNK);
}

#[test]
fn read_offset_and_short_read() {
    let mut m = boot();
    m.handle(&tattach(1));
    m.handle(&twalk(1, 2, &[b"hello.txt"]));
    m.handle(&topen(2, 0));

    let (_, _, body) = parse(&m.handle(&tread(2, 6, 100)));
    let (n, data) = read_count(&body);
    assert_eq!(n, 5);
    assert_eq!(&data[..5], b"world");

    // Offset past EOF is a zero-length read, not an error.
    let (id, _, body) = parse(&m.handle(&tread(2, 1000, 10)));
    assert_eq!(id, RREAD);
    assert_eq!(read_count(&body).0, 0);
}

#[test]
fn directory_read_yields_dot_dotdot_and_children() {
    let mut m = boot();
    m.handle(&tattach(1));

    let (id, _, body) = parse(&m.handle(&tread(1, 0, IOUNIT)));
    assert_eq!(id, RREAD);
    let (n, data) = read_count(&body);
    assert_eq!(n as usize, data.len());
    // The stream is a concatenation of stat blobs; names appear verbatim.
    assert!(contains(data, b"hello.txt"));
    assert!(contains(data, b"empty"));
    assert!(contains(data, b".."));
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn create_write_read_then_remove() {
    let mut m = boot();
    m.handle(&tattach(1));

    let (id, _, body) = parse(&m.handle(&tcreate(1, b"new.txt", 0o644, 0, b"")));
    assert_eq!(id, RCREATE);
    let mut r = Reader::new(&body);
    let _q = r.qid().unwrap();
    assert_eq!(r.u32().unwrap(), IOUNIT);

    let (id, _, body) = parse(&m.handle(&twrite(1, 0, b"abc")));
    assert_eq!(id, RWRITE);
    assert_eq!(Reader::new(&body).u32().unwrap(), 3);

    let (_, _, body) = parse(&m.handle(&tread(1, 0, 10)));
    let (n, data) = read_count(&body);
    assert_eq!(n, 3);
    assert_eq!(&data[..3], b"abc");

    let (id, _, _) = parse(&m.handle(&tremove(1)));
    assert_eq!(id, RREMOVE);

    // The name is gone from the parent directory.
    m.handle(&tattach(9));
    let (id, _, body) = parse(&m.handle(&twalk(9, 10, &[b"new.txt"])));
    assert_eq!(id, RWALK);
    assert_eq!(Reader::new(&body).u16().unwrap(), 0);
}

#[test]
fn rename_via_wstat() {
    let mut m = boot();
    m.handle(&tattach(1));
    m.handle(&tcreate(1, b"a.txt", 0o644, 0, b""));
    m.handle(&tclunk(1));

    let (id, _, _) = parse(&m.handle(&twstat(1, b"b.txt")));
    // fid 1 was clunked, so this must be a clean Rerror, not a panic.
    assert_eq!(id, RERROR);

    m.handle(&tattach(2));
    m.handle(&twalk(2, 3, &[b"a.txt"]));
    let (id, _, _) = parse(&m.handle(&twstat(3, b"b.txt")));
    assert_eq!(id, RWSTAT);

    let (id, _, body) = parse(&m.handle(&twalk(2, 4, &[b"b.txt"])));
    assert_eq!(id, RWALK);
    assert_eq!(Reader::new(&body).u16().unwrap(), 1);

    let (id, _, body) = parse(&m.handle(&twalk(2, 5, &[b"a.txt"])));
    assert_eq!(id, RWALK);
    assert_eq!(Reader::new(&body).u16().unwrap(), 0);
}

#[test]
fn unknown_fid_is_rerror_not_panic() {
    let mut m = boot();
    let (id, tag, body) = parse(&m.handle(&tstat(99)));
    assert_eq!(id, RERROR);
    assert_eq!(tag, 9);
    let mut r = Reader::new(&body);
    assert_eq!(r.string().unwrap(), b"No such file or directory");
    assert_eq!(r.u32().unwrap(), 2);
}

#[test]
fn truncate_on_open() {
    let mut m = boot();
    m.handle(&tattach(1));
    m.handle(&twalk(1, 2, &[b"hello.txt"]));

    let (id, _, _) = parse(&m.handle(&topen(2, O_TRUNC)));
    assert_eq!(id, ROPEN);

    let (_, _, body) = parse(&m.handle(&tread(2, 0, 100)));
    assert_eq!(read_count(&body).0, 0);
}

#[test]
fn malformed_frame_is_rerror() {
    let mut m = boot();
    let (id, tag, _) = parse(&m.handle(&[0, 1, 2]));
    assert_eq!(id, RERROR);
    assert_eq!(tag, 0);
}

#[test]
fn flush_echoes_old_tag() {
    let mut m = boot();
    let mut b = Writer::new();
    b.u16(0x1234);
    let (id, tag, _) = parse(&m.handle(&frame(TFLUSH, 9, &b.into_vec())));
    assert_eq!(id, RFLUSH);
    assert_eq!(tag, 0x1234);
}
