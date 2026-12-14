//! The 9P2000.u state machine.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cmp::min;

use crate::fs::{DirEntry, Entry, Errno, HostFs, Meta};
use crate::proto::*;
use crate::wire::{Reader, Writer};

#[derive(Clone, Debug)]
struct Fid {
    entry: Entry,
    name: Vec<u8>,
    parent: Entry,
    atime: u32,
}

pub struct Machine<H: HostFs> {
    host: H,
    msize: u32,
    fids: BTreeMap<u32, Fid>,
}

impl<H: HostFs> Machine<H> {
    pub fn new(host: H) -> Self {
        Machine {
            host,
            msize: 8192,
            fids: BTreeMap::new(),
        }
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn msize(&self) -> u32 {
        self.msize
    }

    /// Handle one complete 9P request frame and return one complete reply frame.
    ///
    /// A malformed frame yields an `Rerror`; it never panics.
    pub fn handle(&mut self, frame: &[u8]) -> Vec<u8> {
        let mut r = Reader::new(frame);
        let (id, tag) = match (r.u32(), r.u8(), r.u16()) {
            (Ok(_size), Ok(id), Ok(tag)) => (id, tag),
            _ => return build_error(0, Errno::Inval),
        };

        let result = match id {
            TVERSION => self.version(tag, &mut r),
            TAUTH => self.auth(tag, &mut r),
            TATTACH => self.attach(tag, &mut r),
            TFLUSH => self.flush(tag, &mut r),
            TWALK => self.walk(tag, &mut r),
            TOPEN => self.open(tag, &mut r),
            TCREATE => self.create(tag, &mut r),
            TREAD => self.read(tag, &mut r),
            TWRITE => self.write(tag, &mut r),
            TCLUNK => self.clunk(tag, &mut r),
            TREMOVE => self.remove(tag, &mut r),
            TSTAT => self.stat(tag, &mut r),
            TWSTAT => self.wstat(tag, &mut r),
            _ => Err(Errno::NotSupported),
        };

        match result {
            Ok(reply) => reply,
            Err(e) => build_error(tag, e),
        }
    }

    // --- request handlers -------------------------------------------------

    fn version(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let client_msize = r.u32().map_err(|_| Errno::Inval)?;
        let ver = r.string().map_err(|_| Errno::Inval)?;

        let mut w = Writer::new();
        // The guest's default mount uses "9P2000" and the JS server always
        // answers "9P2000.u"; accept both (but not 9P2000.L, whose message
        // set we do not implement).
        let supported = ver == VERSION || ver == b"9P2000".as_slice();
        if !supported {
            let msize = min(client_msize, MAX_MSIZE);
            self.msize = msize;
            w.u32(msize);
            w.string(b"unknown");
            return Ok(reply(RVERSION, tag, &w.into_vec()));
        }

        self.msize = min(client_msize, MAX_MSIZE).max((HEADER_SIZE + 1) as u32);
        self.fids.clear();
        w.u32(self.msize);
        w.string(VERSION);
        Ok(reply(RVERSION, tag, &w.into_vec()))
    }

    fn auth(&mut self, _tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        // Consume the body so malformed frames are still detected.
        let _afid = r.u32().map_err(|_| Errno::Inval)?;
        let _uname = r.string().map_err(|_| Errno::Inval)?;
        let _aname = r.string().map_err(|_| Errno::Inval)?;
        let _n_uname = r.u32().map_err(|_| Errno::Inval)?;
        Err(Errno::NotSupported)
    }

    fn attach(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let _afid = r.u32().map_err(|_| Errno::Inval)?;
        let _uname = r.string().map_err(|_| Errno::Inval)?;
        let _aname = r.string().map_err(|_| Errno::Inval)?;
        let _n_uname = r.u32().map_err(|_| Errno::Inval)?;

        let root = self.host.root()?;
        let meta = self.host.meta(root)?;
        let q = qid(root, meta);
        self.fids.insert(
            fid,
            Fid {
                entry: root,
                name: b"/".to_vec(),
                parent: root,
                atime: self.host.now_ms(),
            },
        );

        let mut w = Writer::new();
        w.qid(&q);
        Ok(reply(RATTACH, tag, &w.into_vec()))
    }

    fn flush(&mut self, _tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let oldtag = r.u16().map_err(|_| Errno::Inval)?;
        // This engine is synchronous, so there is never an in-flight request to
        // cancel. Rflush must carry the old tag.
        Ok(reply(RFLUSH, oldtag, &[]))
    }

    fn walk(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let newfid = r.u32().map_err(|_| Errno::Inval)?;
        let nwname = r.u16().map_err(|_| Errno::Inval)? as usize;
        // Bound allocations from untrusted frames. Linux's client stays far
        // below this; arbitrary frames must not force a huge allocation.
        if nwname > 256 {
            return Err(Errno::Inval);
        }

        let mut names: Vec<Vec<u8>> = Vec::with_capacity(nwname);
        for _ in 0..nwname {
            names.push(r.string().map_err(|_| Errno::Inval)?.to_vec());
        }

        let start = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;

        let mut cur = start.entry;
        let mut parent = start.parent;
        let mut cur_name = start.name.clone();
        let mut qids: Vec<Qid> = Vec::with_capacity(nwname);
        let mut complete = true;

        for name in &names {
            match self.host.lookup(cur, name) {
                Ok(e) => {
                    let meta = self.host.meta(e)?;
                    qids.push(qid(e, meta));
                    parent = cur;
                    cur = e;
                    cur_name = name.clone();
                }
                Err(_) => {
                    complete = false;
                    break;
                }
            }
        }

        if complete {
            if names.is_empty() {
                self.fids.insert(newfid, start);
            } else {
                self.fids.insert(
                    newfid,
                    Fid {
                        entry: cur,
                        name: cur_name,
                        parent,
                        atime: self.host.now_ms(),
                    },
                );
            }
        }

        let mut w = Writer::new();
        w.u16(qids.len() as u16);
        for q in &qids {
            w.qid(q);
        }
        Ok(reply(RWALK, tag, &w.into_vec()))
    }

    fn open(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let mode = r.u8().map_err(|_| Errno::Inval)?;

        let mut f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        if mode & O_TRUNC != 0 {
            f.entry = self.host.truncate(f.entry)?;
        }
        let meta = self.host.meta(f.entry)?;
        if meta.is_dir && (mode & 0x03) != 0 {
            return Err(Errno::IsDir);
        }
        let q = qid(f.entry, meta);
        f.atime = self.host.now_ms();
        self.fids.insert(fid, f);

        let mut w = Writer::new();
        w.qid(&q);
        w.u32(IOUNIT);
        Ok(reply(ROPEN, tag, &w.into_vec()))
    }

    fn create(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let name = r.string().map_err(|_| Errno::Inval)?.to_vec();
        let perm = r.u32().map_err(|_| Errno::Inval)?;
        let _mode = r.u8().map_err(|_| Errno::Inval)?;
        let _ext = r.string().map_err(|_| Errno::Inval)?;

        let parent = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        let is_dir = perm & DMDIR != 0;
        let e = self.host.create(parent.entry, &name, is_dir)?;
        let meta = self.host.meta(e)?;
        let q = qid(e, meta);
        self.fids.insert(
            fid,
            Fid {
                entry: e,
                name,
                parent: parent.entry,
                atime: self.host.now_ms(),
            },
        );

        let mut w = Writer::new();
        w.qid(&q);
        w.u32(IOUNIT);
        Ok(reply(RCREATE, tag, &w.into_vec()))
    }

    fn read(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let offset = r.u64().map_err(|_| Errno::Inval)?;
        let count = r.u32().map_err(|_| Errno::Inval)?;
        if count > self.msize {
            return Err(Errno::Inval);
        }

        let f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        let meta = self.host.meta(f.entry)?;

        let data = if meta.is_dir {
            let now = self.host.now_ms();
            let all = self.dir_stream(&f, now)?;
            window(&all, offset, count)
        } else {
            let mut d = self.host.read(f.entry, offset, count)?;
            d.truncate(count as usize);
            d
        };

        let mut w = Writer::with_capacity(4 + data.len());
        w.u32(data.len() as u32);
        w.bytes(&data);
        Ok(reply(RREAD, tag, &w.into_vec()))
    }

    fn write(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let offset = r.u64().map_err(|_| Errno::Inval)?;
        let count = r.u32().map_err(|_| Errno::Inval)?;
        if count > self.msize {
            return Err(Errno::Inval);
        }
        let data = r.bytes(count as usize).map_err(|_| Errno::Inval)?.to_vec();

        let f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        let written = self.host.write(f.entry, offset, &data)?;

        let mut w = Writer::new();
        w.u32(written);
        Ok(reply(RWRITE, tag, &w.into_vec()))
    }

    fn clunk(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        self.fids.remove(&fid);
        Ok(reply(RCLUNK, tag, &[]))
    }

    fn remove(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        self.host.remove(f.entry)?;
        self.fids.remove(&fid);
        Ok(reply(RREMOVE, tag, &[]))
    }

    fn stat(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        let meta = self.host.meta(f.entry)?;
        let q = qid(f.entry, meta);
        let st = build_stat(&f.name, meta, q, f.atime, meta.mtime_ms);

        let mut w = Writer::with_capacity(2 + st.len());
        w.u16(st.len() as u16);
        w.bytes(&st);
        Ok(reply(RSTAT, tag, &w.into_vec()))
    }

    fn wstat(&mut self, tag: u16, r: &mut Reader) -> Result<Vec<u8>, Errno> {
        let fid = r.u32().map_err(|_| Errno::Inval)?;
        let _stat_len = r.u16().map_err(|_| Errno::Inval)?;
        let _size = r.u16().map_err(|_| Errno::Inval)?;
        let _typ = r.u16().map_err(|_| Errno::Inval)?;
        let _dev = r.u32().map_err(|_| Errno::Inval)?;
        let _q = r.qid().map_err(|_| Errno::Inval)?;
        let _mode = r.u32().map_err(|_| Errno::Inval)?;
        let _atime = r.u32().map_err(|_| Errno::Inval)?;
        let _mtime = r.u32().map_err(|_| Errno::Inval)?;
        let _length = r.u64().map_err(|_| Errno::Inval)?;
        let name = r.string().map_err(|_| Errno::Inval)?.to_vec();
        let _uid = r.string().map_err(|_| Errno::Inval)?;
        let _gid = r.string().map_err(|_| Errno::Inval)?;
        let _muid = r.string().map_err(|_| Errno::Inval)?;
        let _ext = r.string().map_err(|_| Errno::Inval)?;
        let _n_uid = r.u32().map_err(|_| Errno::Inval)?;
        let _n_gid = r.u32().map_err(|_| Errno::Inval)?;
        let _n_muid = r.u32().map_err(|_| Errno::Inval)?;

        let mut f = self.fids.get(&fid).cloned().ok_or(Errno::NotFound)?;
        if !name.is_empty() && name != f.name {
            let e = self.host.rename(f.parent, &f.name, &name)?;
            f.entry = e;
            f.name = name;
            self.fids.insert(fid, f);
        }
        Ok(reply(RWSTAT, tag, &[]))
    }

    // --- helpers ----------------------------------------------------------

    fn dir_stream(&mut self, f: &Fid, now: u32) -> Result<Vec<u8>, Errno> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.stat_entry(b".", f.entry, now)?);
        out.extend_from_slice(&self.stat_entry(b"..", f.parent, now)?);
        let entries: Vec<DirEntry> = self.host.read_dir(f.entry)?;
        for de in &entries {
            out.extend_from_slice(&self.stat_entry(&de.name, de.entry, now)?);
        }
        Ok(out)
    }

    fn stat_entry(&mut self, name: &[u8], entry: Entry, atime: u32) -> Result<Vec<u8>, Errno> {
        let meta = self.host.meta(entry)?;
        let q = qid(entry, meta);
        Ok(build_stat(name, meta, q, atime, meta.mtime_ms))
    }
}

fn qid(entry: Entry, meta: Meta) -> Qid {
    Qid {
        typ: if meta.is_dir { QT_DIR } else { 0 },
        version: meta.mtime_ms,
        path: entry.0,
    }
}

fn build_stat(name: &[u8], meta: Meta, q: Qid, atime: u32, mtime: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u16(0); // size, patched below
    w.u16(0); // type
    w.u32(0); // dev
    w.qid(&q);
    let mode_bits = if meta.mode == 0 {
        if meta.is_dir {
            0o755
        } else {
            0o644
        }
    } else {
        meta.mode & 0o7777
    };
    w.u32(if meta.is_dir {
        DMDIR | mode_bits
    } else {
        mode_bits
    });
    w.u32(atime);
    w.u32(mtime);
    w.u64(if meta.is_dir { 0 } else { meta.size });
    w.string(name);
    w.string(b"root"); // uid
    w.string(b"root"); // gid
    w.string(b"root"); // muid
    w.string(b".u"); // extension
    w.u32(0); // n_uid
    w.u32(0); // n_gid
    w.u32(0); // n_muid

    let mut v = w.into_vec();
    let size = (v.len() - 2) as u16;
    v[0..2].copy_from_slice(&size.to_le_bytes());
    v
}

fn window(data: &[u8], offset: u64, count: u32) -> Vec<u8> {
    let start = match usize::try_from(offset) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    if start >= data.len() {
        return Vec::new();
    }
    let end = min(start.saturating_add(count as usize), data.len());
    data[start..end].to_vec()
}

fn reply(id: u8, tag: u16, payload: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(HEADER_SIZE + payload.len());
    w.u32((HEADER_SIZE + payload.len()) as u32);
    w.u8(id);
    w.u16(tag);
    w.bytes(payload);
    w.into_vec()
}

fn build_error(tag: u16, e: Errno) -> Vec<u8> {
    let mut p = Writer::new();
    p.string(e.message());
    p.u32(e.code());
    reply(RERROR, tag, &p.into_vec())
}
