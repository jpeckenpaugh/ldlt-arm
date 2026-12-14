//! Host filesystem interface.
//!
//! `Entry` is an opaque handle owned by the host. This slice assumes handles
//! fit in 32 bits (also used as the QID path). A browser backend can map a
//! `FileSystemHandle`/OPFS entry to a slot index; a native backend can use an
//! inode or a table index.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    pub size: u64,
    /// Milliseconds since the Unix epoch, matching js/utils.js `getCurrentTime`.
    pub mtime_ms: u32,
    /// Unix permission bits (0o7777). 0 means "use the default".
    pub mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub entry: Entry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Errno {
    Perm,
    NotFound,
    Io,
    Busy,
    Exists,
    NotDir,
    IsDir,
    Inval,
    NoSpace,
    NotSupported,
    Other(u32),
}

impl Errno {
    pub fn code(self) -> u32 {
        match self {
            Errno::Perm => 1,
            Errno::NotFound => 2,
            Errno::Io => 5,
            Errno::Busy => 16,
            Errno::Exists => 17,
            Errno::NotDir => 20,
            Errno::IsDir => 21,
            Errno::Inval => 22,
            Errno::NoSpace => 28,
            Errno::NotSupported => 95,
            Errno::Other(n) => n,
        }
    }

    pub fn message(self) -> &'static [u8] {
        match self {
            Errno::Perm => b"Permission denied",
            Errno::NotFound => b"No such file or directory",
            Errno::Io => b"I/O error",
            Errno::Busy => b"Device or resource busy",
            Errno::Exists => b"File exists",
            Errno::NotDir => b"Not a directory",
            Errno::IsDir => b"Is a directory",
            Errno::Inval => b"Invalid argument",
            Errno::NoSpace => b"No space left on device",
            Errno::NotSupported => b"Operation not supported",
            Errno::Other(_) => b"Error",
        }
    }
}

/// Synchronous host filesystem. See the crate docs for why this is sync and
/// how to lift it to an async event loop later.
pub trait HostFs {
    fn root(&mut self) -> Result<Entry, Errno>;
    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno>;
    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno>;
    /// Read at most `count` bytes at `offset`. Short reads are normal.
    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno>;
    /// Write at `offset`; may extend the file. Returns bytes written.
    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno>;
    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno>;
    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno>;
    fn remove(&mut self, entry: Entry) -> Result<(), Errno>;
    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno>;
    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno>;
    /// Wall clock used for atime, in ms. Hosts may return a fixed value in
    /// tests for determinism.
    fn now_ms(&self) -> u32 {
        0
    }
}

/// Forward every operation through a boxed host.
///
/// This lets `Machine<Box<dyn HostFs>>` drive a type-erased backend (native
/// `fs`, a browser OPFS slot table, or a test map) without knowing its
/// concrete type.
impl<T: HostFs + ?Sized> HostFs for alloc::boxed::Box<T> {
    fn root(&mut self) -> Result<Entry, Errno> {
        (**self).root()
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        (**self).lookup(dir, name)
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        (**self).meta(entry)
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        (**self).read(entry, offset, count)
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        (**self).write(entry, offset, data)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        (**self).read_dir(entry)
    }

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        (**self).create(dir, name, is_dir)
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        (**self).remove(entry)
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        (**self).rename(dir, old, new)
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        (**self).truncate(entry)
    }

    fn now_ms(&self) -> u32 {
        (**self).now_ms()
    }
}
