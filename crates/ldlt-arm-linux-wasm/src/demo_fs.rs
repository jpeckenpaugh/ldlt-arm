//! A tiny read-only 9P share for the browser demo.
//!
//! The 3.19 `/init` always mounts the virtio-9P `share` tag at `/mnt/share`. Rather than
//! let that mount fail with `no channels available`, expose a couple of
//! fixed files so `ls /mnt/share` and `cat /mnt/share/hello.txt` work in the browser.

use alloc::vec;
use alloc::vec::Vec;

use ldlt_arm_linux::ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

const ROOT: Entry = Entry(1);
const README: Entry = Entry(2);
const HELLO: Entry = Entry(3);

const README_BYTES: &[u8] = b"\
Linux 3.19.8 on Lodolite Brix, compiled to wasm32.

This directory is exported by the browser's in-memory 9P server:
  hello.txt   a greeting from the host
  README      this file

Everything you see was produced by the real ARM kernel and the Rust
Virtio-9P device in `ldlt-arm-devs`.
";

const HELLO_BYTES: &[u8] = b"Hello from the wasm32 host share!\n";

pub struct DemoFs;

impl DemoFs {
    pub const fn new() -> Self {
        Self
    }
}

fn file_bytes(entry: Entry) -> Option<&'static [u8]> {
    match entry {
        README => Some(README_BYTES),
        HELLO => Some(HELLO_BYTES),
        _ => None,
    }
}

impl HostFs for DemoFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(ROOT)
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        if dir != ROOT {
            return Err(if file_bytes(dir).is_some() {
                Errno::NotDir
            } else {
                Errno::NotFound
            });
        }
        match name {
            b"." | b".." => Ok(ROOT),
            b"README" => Ok(README),
            b"hello.txt" => Ok(HELLO),
            _ => Err(Errno::NotFound),
        }
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        if entry == ROOT {
            return Ok(Meta {
                is_dir: true,
                size: 0,
                mtime_ms: 0,
                mode: 0o755,
            });
        }
        let data = file_bytes(entry).ok_or(Errno::NotFound)?;
        Ok(Meta {
            is_dir: false,
            size: data.len() as u64,
            mtime_ms: 0,
            mode: 0o644,
        })
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        let data = file_bytes(entry).ok_or(if entry == ROOT {
            Errno::IsDir
        } else {
            Errno::NotFound
        })?;
        let start = (offset as usize).min(data.len());
        let end = start.saturating_add(count as usize).min(data.len());
        Ok(data[start..end].to_vec())
    }

    fn write(&mut self, _entry: Entry, _offset: u64, _data: &[u8]) -> Result<u32, Errno> {
        Err(Errno::NotSupported)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        if entry != ROOT {
            return Err(Errno::NotDir);
        }
        Ok(vec![
            DirEntry {
                name: b"README".to_vec(),
                entry: README,
            },
            DirEntry {
                name: b"hello.txt".to_vec(),
                entry: HELLO,
            },
        ])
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

    fn now_ms(&self) -> u32 {
        0
    }
}
