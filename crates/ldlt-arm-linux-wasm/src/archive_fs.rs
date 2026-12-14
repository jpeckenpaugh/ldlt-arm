//! Read-only 9P host backed by the `share.bin` archive.
//!
//! The browser page fetches `share.bin` (packed from the host `share/` by
//! `make linux-wasm`) into the static `SHARE` buffer and calls
//! `linux_share_load`.  `ArchiveFs` parses that archive once and serves it to
//! the guest as a plain file tree.  Symlinks are dereferenced by the packer;
//! writes are not supported.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use ldlt_arm_linux::ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

const MAGIC: &[u8; 4] = b"A9FS";
const VERSION: u32 = 1;

struct Node {
    name: Vec<u8>,
    is_dir: bool,
    mode: u32,
    offset: usize,
    len: usize,
    children: Vec<u32>,
}

pub struct ArchiveFs {
    data: &'static [u8],
    nodes: Vec<Node>,
    by_name: BTreeMap<(u32, Vec<u8>), u32>,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ()> {
        let end = self.pos.checked_add(n).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, ()> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ()> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, ()> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, ()> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn skip(&mut self, n: usize) -> Result<(), ()> {
        self.take(n).map(|_| ())
    }
}

fn make_entry(idx: u32) -> Entry {
    Entry(idx + 1)
}

impl ArchiveFs {
    pub fn parse(data: &'static [u8]) -> Result<Self, ()> {
        let mut r = Reader::new(data);
        if r.take(4)? != MAGIC {
            return Err(());
        }
        if r.u32()? != VERSION {
            return Err(());
        }
        let count = r.u32()? as usize;
        if count > 1_000_000 {
            return Err(());
        }

        let mut nodes = vec![Node {
            name: Vec::new(),
            is_dir: true,
            mode: 0o755,
            offset: 0,
            len: 0,
            children: Vec::new(),
        }];
        let mut by_name = BTreeMap::new();
        let mut by_path: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
        by_path.insert(Vec::new(), 0);

        for _ in 0..count {
            let kind = r.u8()?;
            if kind > 1 {
                return Err(());
            }
            let raw_mode = r.u16()? as u32;
            let plen = r.u32()? as usize;
            if plen == 0 {
                return Err(());
            }
            let path = r.take(plen)?.to_vec();
            if path.first() == Some(&b'/') || path.last() == Some(&b'/') {
                return Err(());
            }
            if path
                .split(|&b| b == b'/')
                .any(|p| p.is_empty() || p == b"..")
            {
                return Err(());
            }

            let size = if kind == 0 {
                let n = r.u64()? as usize;
                if n > r.data.len() {
                    return Err(());
                }
                n
            } else {
                0
            };
            let offset = r.pos;
            if kind == 0 {
                r.skip(size)?;
            }

            let (parent_path, name) = match path.iter().rposition(|&b| b == b'/') {
                Some(i) => (&path[..i], path[i + 1..].to_vec()),
                None => (&path[..0], path.clone()),
            };
            let parent = *by_path.get(parent_path).ok_or(())?;
            if by_path.contains_key(&path) {
                return Err(());
            }

            let mode = if raw_mode == 0 {
                if kind == 1 {
                    0o755
                } else {
                    0o644
                }
            } else {
                raw_mode
            };
            let idx = nodes.len() as u32;
            nodes.push(Node {
                name: name.clone(),
                is_dir: kind == 1,
                mode,
                offset,
                len: size,
                children: Vec::new(),
            });
            nodes[parent as usize].children.push(idx);
            by_name.insert((parent, name), idx);
            by_path.insert(path, idx);
        }

        Ok(Self {
            data,
            nodes,
            by_name,
        })
    }

    fn index(&self, entry: Entry) -> Result<usize, Errno> {
        if entry.0 == 0 {
            return Err(Errno::NotFound);
        }
        let idx = (entry.0 - 1) as usize;
        if idx < self.nodes.len() {
            Ok(idx)
        } else {
            Err(Errno::NotFound)
        }
    }
}

impl HostFs for ArchiveFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(make_entry(0))
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        let dir = self.index(dir)?;
        if !self.nodes[dir].is_dir {
            return Err(Errno::NotDir);
        }
        self.by_name
            .get(&(dir as u32, name.to_vec()))
            .copied()
            .map(make_entry)
            .ok_or(Errno::NotFound)
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        let idx = self.index(entry)?;
        let node = &self.nodes[idx];
        Ok(Meta {
            is_dir: node.is_dir,
            size: node.len as u64,
            mtime_ms: 0,
            mode: node.mode,
        })
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        let idx = self.index(entry)?;
        let node = &self.nodes[idx];
        if node.is_dir {
            return Err(Errno::IsDir);
        }
        let start = (offset.min(node.len as u64)) as usize;
        let end = start.saturating_add(count as usize).min(node.len);
        let from = node.offset.saturating_add(start);
        let to = node.offset.saturating_add(end);
        if to > self.data.len() {
            return Err(Errno::Io);
        }
        Ok(self.data[from..to].to_vec())
    }

    fn write(&mut self, _entry: Entry, _offset: u64, _data: &[u8]) -> Result<u32, Errno> {
        Err(Errno::NotSupported)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        let idx = self.index(entry)?;
        let node = &self.nodes[idx];
        if !node.is_dir {
            return Err(Errno::NotDir);
        }
        Ok(node
            .children
            .iter()
            .map(|&child| DirEntry {
                name: self.nodes[child as usize].name.clone(),
                entry: make_entry(child),
            })
            .collect())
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

    fn truncate(&mut self, _entry: Entry) -> Result<Entry, Errno> {
        Err(Errno::NotSupported)
    }
}
