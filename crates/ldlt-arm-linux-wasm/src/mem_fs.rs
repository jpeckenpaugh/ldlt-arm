//! Mutable in-wasm filesystem backing the virtio-9P share.
//!
//! The browser page can seed this filesystem from the packed `share.bin`
//! (`A9FS` archive) and then add files at runtime through the
//! `share_add_file` ABI.  Unlike the old read-only `ArchiveFs`, every file body
//! is owned by the `MemFs`, so uploads can overwrite and grow the tree while the
//! guest is running.
//!
//! `SharedFs` is an `Rc<RefCell<..>>` handle: the machine holds one `HostFs`
//! box and the upload ABI holds another, so both observe the same mutations
//! without reinstalling (and therefore resetting) the 9P server.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use ldlt_arm_linux::ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

const MAGIC: &[u8; 4] = b"A9FS";
const VERSION: u32 = 1;

const ROOT_INDEX: u32 = 0;
const ROOT_ENTRY: Entry = Entry(1);

const DEFAULT_FILE_MODE: u32 = 0o644;
const DEFAULT_DIR_MODE: u32 = 0o755;

const DEMO_README: &[u8] = b"\
Linux 3.19.8 on Lodolite Brix, compiled to wasm32.

This directory is exported by the browser's in-memory 9P server:
  hello.txt   a greeting from the host
  README      this file

Drop or upload files from the page header to add them here. Everything
you see was produced by the real ARM kernel and the Rust Virtio-9P device
in `ldlt-arm-devs`.
";

const DEMO_HELLO: &[u8] = b"Hello from the wasm32 host share!\n";

struct Node {
    name: Vec<u8>,
    is_dir: bool,
    mode: u32,
    data: Vec<u8>,
    children: Vec<u32>,
}

/// Owned, mutable 9P file tree.
pub struct MemFs {
    nodes: Vec<Node>,
    by_name: BTreeMap<(u32, Vec<u8>), u32>,
}

fn make_entry(idx: u32) -> Entry {
    Entry(idx + 1)
}

fn make_index(entry: Entry) -> Result<usize, Errno> {
    if entry.0 == 0 {
        return Err(Errno::NotFound);
    }
    Ok((entry.0 - 1) as usize)
}

/// Reject empty, absolute, `.`/`..`, and trailing-slash paths.
fn valid_path(path: &[u8]) -> bool {
    !path.is_empty()
        && path.first() != Some(&b'/')
        && path.last() != Some(&b'/')
        && !path
            .split(|&b| b == b'/')
            .any(|part| part.is_empty() || part == b"." || part == b"..")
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
}

impl MemFs {
    /// An empty tree containing only the root directory.
    pub fn empty() -> Self {
        Self {
            nodes: vec![Node {
                name: Vec::new(),
                is_dir: true,
                mode: DEFAULT_DIR_MODE,
                data: Vec::new(),
                children: Vec::new(),
            }],
            by_name: BTreeMap::new(),
        }
    }

    /// The built-in demo tree (`README` and `hello.txt`).
    pub fn demo() -> Self {
        let mut fs = Self::empty();
        // These cannot fail: constant, valid paths with a writable root.
        let _ = fs.add_file(b"README", DEFAULT_FILE_MODE, DEMO_README);
        let _ = fs.add_file(b"hello.txt", DEFAULT_FILE_MODE, DEMO_HELLO);
        fs
    }

    /// Parse an `A9FS` `share.bin` archive, copying every body into owned
    /// memory.  The parsed tree must not contain duplicate paths.
    pub fn from_archive(data: &[u8]) -> Result<Self, ()> {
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

        let mut fs = Self::empty();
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
            let path = r.take(plen)?;
            if !valid_path(path) {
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
            let body = if kind == 0 { r.take(size)? } else { &[][..] };
            let mode = if raw_mode == 0 {
                if kind == 1 {
                    DEFAULT_DIR_MODE
                } else {
                    DEFAULT_FILE_MODE
                }
            } else {
                raw_mode
            };

            let added = if kind == 1 {
                fs.add_dir(path, mode)
            } else {
                fs.add_file(path, mode, body)
            };
            added?;
        }
        Ok(fs)
    }

    fn index(&self, entry: Entry) -> Result<usize, Errno> {
        let idx = make_index(entry)?;
        if idx < self.nodes.len() {
            Ok(idx)
        } else {
            Err(Errno::NotFound)
        }
    }

    fn find(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.by_name.get(&(dir, name.to_vec())).copied()
    }

    fn push_node(&mut self, parent: u32, name: &[u8], is_dir: bool, mode: u32) -> u32 {
        let idx = self.nodes.len() as u32;
        self.nodes.push(Node {
            name: name.to_vec(),
            is_dir,
            mode,
            data: Vec::new(),
            children: Vec::new(),
        });
        self.nodes[parent as usize].children.push(idx);
        self.by_name.insert((parent, name.to_vec()), idx);
        idx
    }

    /// Resolve (or create) the parent directories of `path`, returning the
    /// parent index and final component.
    fn parent_of(&mut self, path: &[u8], create: bool) -> Result<(u32, Vec<u8>), ()> {
        if !valid_path(path) {
            return Err(());
        }
        let parts: Vec<&[u8]> = path.split(|&b| b == b'/').collect();
        let (dirs, name) = parts.split_at(parts.len() - 1);
        let mut parent = ROOT_INDEX;
        for part in dirs {
            parent = match self.find(parent, part) {
                Some(idx) => {
                    if !self.nodes[idx as usize].is_dir {
                        return Err(());
                    }
                    idx
                }
                None => {
                    if !create {
                        return Err(());
                    }
                    self.push_node(parent, part, true, DEFAULT_DIR_MODE)
                }
            };
        }
        Ok((parent, name[0].to_vec()))
    }

    /// Add or overwrite a file, creating intermediate directories.
    ///
    /// The mode is `0o644` when `mode` is zero.  Paths are relative to the
    /// share root and must not be empty, absolute, or contain `.`/`..`.
    pub fn add_file(&mut self, path: &[u8], mode: u32, data: &[u8]) -> Result<(), ()> {
        let (parent, name) = self.parent_of(path, true)?;
        if let Some(idx) = self.find(parent, &name) {
            let node = &mut self.nodes[idx as usize];
            if node.is_dir {
                return Err(());
            }
            node.mode = if mode == 0 { DEFAULT_FILE_MODE } else { mode };
            node.data = data.to_vec();
            return Ok(());
        }
        let idx = self.push_node(
            parent,
            &name,
            false,
            if mode == 0 { DEFAULT_FILE_MODE } else { mode },
        );
        self.nodes[idx as usize].data = data.to_vec();
        Ok(())
    }

    fn add_dir(&mut self, path: &[u8], mode: u32) -> Result<(), ()> {
        let (parent, name) = self.parent_of(path, true)?;
        if let Some(idx) = self.find(parent, &name) {
            if !self.nodes[idx as usize].is_dir {
                return Err(());
            }
            return Ok(());
        }
        self.push_node(
            parent,
            &name,
            true,
            if mode == 0 { DEFAULT_DIR_MODE } else { mode },
        );
        Ok(())
    }

    /// Remove a file or an empty directory.
    pub fn remove_path(&mut self, path: &[u8]) -> Result<(), ()> {
        let (parent, name) = self.parent_of(path, false)?;
        let idx = self.find(parent, &name).ok_or(())?;
        let node = &self.nodes[idx as usize];
        if node.is_dir && !node.children.is_empty() {
            return Err(());
        }
        self.nodes[parent as usize].children.retain(|&c| c != idx);
        self.by_name.remove(&(parent, name));
        // The node stays allocated (and its children, if any, stay reachable
        // from stale handles); 9P fids are short-lived, so leaving dead slots
        // is simpler and safer than renumbering entries.
        self.nodes[idx as usize].children.clear();
        self.nodes[idx as usize].data.clear();
        self.nodes[idx as usize].is_dir = false;
        Ok(())
    }

    /// Number of regular files in the tree.
    pub fn file_count(&self) -> u32 {
        self.nodes
            .iter()
            .skip(1)
            .filter(|node| !node.is_dir)
            .count() as u32
    }
}

impl HostFs for MemFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(ROOT_ENTRY)
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        let dir = self.index(dir)?;
        if !self.nodes[dir].is_dir {
            return Err(Errno::NotDir);
        }
        if name == b"." {
            return Ok(make_entry(dir as u32));
        }
        if name == b".." {
            // We do not track parents; callers rarely need this and the 9P
            // server resolves absolute walks itself.
            return Ok(make_entry(ROOT_INDEX));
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
            size: node.data.len() as u64,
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
        let start = (offset.min(node.data.len() as u64)) as usize;
        let end = start.saturating_add(count as usize).min(node.data.len());
        Ok(node.data[start..end].to_vec())
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        let idx = self.index(entry)?;
        let node = &mut self.nodes[idx];
        if node.is_dir {
            return Err(Errno::IsDir);
        }
        let start = offset as usize;
        if start.checked_add(data.len()).is_none() {
            return Err(Errno::NoSpace);
        }
        if node.data.len() < start {
            node.data.resize(start, 0);
        }
        let end = start + data.len();
        if end > node.data.len() {
            node.data.resize(end, 0);
        }
        node.data[start..end].copy_from_slice(data);
        Ok(data.len() as u32)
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

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        let dir = self.index(dir)?;
        if !self.nodes[dir].is_dir {
            return Err(Errno::NotDir);
        }
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return Err(Errno::Inval);
        }
        if let Some(idx) = self.find(dir as u32, name) {
            let node = &self.nodes[idx as usize];
            if node.is_dir != is_dir {
                return Err(Errno::Exists);
            }
            return Ok(make_entry(idx));
        }
        let idx = self.push_node(
            dir as u32,
            name,
            is_dir,
            if is_dir {
                DEFAULT_DIR_MODE
            } else {
                DEFAULT_FILE_MODE
            },
        );
        Ok(make_entry(idx))
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        let idx = self.index(entry)?;
        if idx == ROOT_INDEX as usize {
            return Err(Errno::Perm);
        }
        let node = &self.nodes[idx];
        if node.is_dir && !node.children.is_empty() {
            return Err(Errno::Busy);
        }
        let name = node.name.clone();
        // Find the parent by scanning children (kept small in this demo).
        let parent = self
            .nodes
            .iter()
            .position(|candidate| candidate.is_dir && candidate.children.contains(&(idx as u32)));
        let Some(parent) = parent else {
            return Err(Errno::NotFound);
        };
        self.nodes[parent].children.retain(|&c| c != idx as u32);
        self.by_name.remove(&(parent as u32, name));
        self.nodes[idx].data.clear();
        Ok(())
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        let dir = self.index(dir)?;
        if !self.nodes[dir].is_dir {
            return Err(Errno::NotDir);
        }
        if new.is_empty() || new == b"." || new == b".." || new.contains(&b'/') {
            return Err(Errno::Inval);
        }
        let idx = self.find(dir as u32, old).ok_or(Errno::NotFound)?;
        if self.find(dir as u32, new).is_some() {
            return Err(Errno::Exists);
        }
        self.by_name.remove(&(dir as u32, old.to_vec()));
        self.by_name.insert((dir as u32, new.to_vec()), idx);
        self.nodes[idx as usize].name = new.to_vec();
        Ok(make_entry(idx))
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        let idx = self.index(entry)?;
        let node = &mut self.nodes[idx];
        if node.is_dir {
            return Err(Errno::IsDir);
        }
        node.data.clear();
        Ok(make_entry(idx as u32))
    }

    fn now_ms(&self) -> u32 {
        0
    }
}

/// Shareable handle to a [`MemFs`].
///
/// Cloning keeps the same underlying tree, so the upload ABI and the running
/// machine always see each other's changes.
#[derive(Clone)]
pub struct SharedFs(Rc<RefCell<MemFs>>);

impl SharedFs {
    pub fn new(fs: MemFs) -> Self {
        Self(Rc::new(RefCell::new(fs)))
    }

    pub fn add_file(&self, path: &[u8], mode: u32, data: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().add_file(path, mode, data)
    }

    pub fn remove_path(&self, path: &[u8]) -> Result<(), ()> {
        self.0.borrow_mut().remove_path(path)
    }

    pub fn file_count(&self) -> u32 {
        self.0.borrow().file_count()
    }

    /// Replace the contents while keeping this handle (and therefore the
    /// machine's 9P backend) alive.
    pub fn reset(&self, fs: MemFs) {
        *self.0.borrow_mut() = fs;
    }
}

impl HostFs for SharedFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        self.0.borrow_mut().root()
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        self.0.borrow_mut().lookup(dir, name)
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        self.0.borrow_mut().meta(entry)
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        self.0.borrow_mut().read(entry, offset, count)
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        self.0.borrow_mut().write(entry, offset, data)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        self.0.borrow_mut().read_dir(entry)
    }

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        self.0.borrow_mut().create(dir, name, is_dir)
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        self.0.borrow_mut().remove(entry)
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        self.0.borrow_mut().rename(dir, old, new)
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        self.0.borrow_mut().truncate(entry)
    }

    fn now_ms(&self) -> u32 {
        self.0.borrow().now_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_file(fs: &mut MemFs, path: &[u8]) -> Vec<u8> {
        let (parent, name) = fs.parent_of(path, false).unwrap();
        let entry = fs.lookup(make_entry(parent), &name).unwrap();
        fs.read(entry, 0, u32::MAX).unwrap()
    }

    #[test]
    fn demo_tree_has_builtins() {
        let mut fs = MemFs::demo();
        assert_eq!(read_file(&mut fs, b"hello.txt"), DEMO_HELLO);
        assert_eq!(fs.file_count(), 2);
    }

    #[test]
    fn add_file_creates_directories_and_overwrites() {
        let mut fs = MemFs::empty();
        fs.add_file(b"bin/tool", 0o755, b"one").unwrap();
        assert_eq!(read_file(&mut fs, b"bin/tool"), b"one");
        fs.add_file(b"bin/tool", 0o644, b"two!").unwrap();
        assert_eq!(read_file(&mut fs, b"bin/tool"), b"two!");
        assert_eq!(fs.file_count(), 1);
        let root = fs.root().unwrap();
        let bin = fs.lookup(root, b"bin").unwrap();
        assert!(fs.meta(bin).unwrap().is_dir);
    }

    #[test]
    fn rejects_bad_paths() {
        let mut fs = MemFs::empty();
        for path in [
            &b""[..],
            &b"/abs"[..],
            &b"../x"[..],
            &b"a/../b"[..],
            &b"a//b"[..],
            &b"a/"[..],
            &b"./x"[..],
        ] {
            assert!(fs.add_file(path, 0o644, b"x").is_err(), "{path:?}");
        }
    }

    #[test]
    fn archive_round_trip() {
        let body = b"packed body";
        let path = b"dir/file.txt";
        let mut archive = Vec::new();
        archive.extend_from_slice(MAGIC);
        archive.extend_from_slice(&VERSION.to_le_bytes());
        archive.extend_from_slice(&1u32.to_le_bytes());
        archive.push(0);
        archive.extend_from_slice(&0o644u16.to_le_bytes());
        archive.extend_from_slice(&(path.len() as u32).to_le_bytes());
        archive.extend_from_slice(path);
        archive.extend_from_slice(&(body.len() as u64).to_le_bytes());
        archive.extend_from_slice(body);

        let mut fs = MemFs::from_archive(&archive).unwrap();
        assert_eq!(read_file(&mut fs, path), body);
    }
}
