/*!
 * `std`-backed [`arm9p::HostFs`] over a host directory.
 *
 * This is the native counterpart to the browser/Node `ShareFs` in
 * `misc/rust9p.js`. It exports one host directory tree as the 9P share root.
 *
 * Semantics deliberately mirror `ShareFs`:
 *
 * - The root is canonicalized once, at construction, and created if missing.
 * - Entry ids are stable `u32` handles. `lookup` and `read_dir` reuse the same
 *   id for the same path; `remove` drops the id.
 * - Names are single path components. `.` and `..` are accepted only while the
 *   result stays inside the root; `..` at the root is rejected.
 * - `lookup` follows symlinks but requires the canonical target to remain
 *   under the root, so a link (or a `..`) cannot escape the share.
 * - All failures are reported as [`arm9p::Errno`]; guest-controlled names and
 *   offsets never panic.
 */
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ldlt_arm9p::{DirEntry, Entry, Errno, HostFs, Meta};

/// A synchronous [`HostFs`] backed by a real host directory.
pub struct StdHostFs {
    /// Canonical, absolute share root.
    root: PathBuf,
    /// Stable id for [`StdHostFs::root`].
    root_id: u32,
    /// id -> lexical path.
    by_id: HashMap<u32, PathBuf>,
    /// lexical path -> id.
    by_path: HashMap<PathBuf, u32>,
    next: u32,
}

impl StdHostFs {
    /// Open (and, if necessary, create) `root` as the share root.
    ///
    /// The directory is canonicalized so `..` and symlink containment checks
    /// compare absolute paths.
    pub fn new(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        if !fs::metadata(&root)?.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("9p share is not a directory: {}", root.display()),
            ));
        }

        let root_id = 1;
        let mut by_id = HashMap::new();
        let mut by_path = HashMap::new();
        by_id.insert(root_id, root.clone());
        by_path.insert(root.clone(), root_id);

        Ok(StdHostFs {
            root,
            root_id,
            by_id,
            by_path,
            next: 2,
        })
    }

    /// The canonical share root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    // --- path + id helpers -------------------------------------------------

    fn path_of(&self, entry: Entry) -> Result<PathBuf, Errno> {
        self.by_id.get(&entry.0).cloned().ok_or(Errno::NotFound)
    }

    /// Return the stable id for `path`, allocating one if needed.
    fn id_for(&mut self, path: PathBuf) -> Entry {
        if let Some(&id) = self.by_path.get(&path) {
            return Entry(id);
        }
        let id = self.next;
        // `u32` ids wrap eventually; skip 0 so it can never be mistaken for
        // "unset" by callers. Collisions after 2^32 entries are not a concern
        // for a single share, but avoid a hard panic.
        self.next = self.next.wrapping_add(1);
        if self.next == 0 {
            self.next = 1;
        }
        self.by_path.insert(path.clone(), id);
        self.by_id.insert(id, path);
        Entry(id)
    }

    /// Drop the id mappings for `path`, if present.
    fn forget(&mut self, path: &Path) {
        if let Some(id) = self.by_path.remove(path) {
            self.by_id.remove(&id);
        }
    }

    /// Validate one 9P path component.
    fn validate_name(name: &[u8]) -> Result<(), Errno> {
        if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
            return Err(Errno::Inval);
        }
        Ok(())
    }

    /// Join a validated single-component `name` onto `dir`, guaranteeing the
    /// lexical result stays under the root.
    fn join_checked(&self, dir: Entry, name: &[u8]) -> Result<PathBuf, Errno> {
        let base = self.path_of(dir)?;
        Self::validate_name(name)?;

        let joined = if name == b"." {
            base
        } else if name == b".." {
            base.parent().ok_or(Errno::Perm)?.to_path_buf()
        } else {
            base.join(os_name(name)?)
        };

        if !joined.starts_with(&self.root) {
            return Err(Errno::Perm);
        }
        Ok(joined)
    }

    /// Resolve an entry to its canonical path and require that it stays under
    /// the root. Used by operations that follow symlinks.
    fn existing_path(&self, entry: Entry) -> Result<PathBuf, Errno> {
        let path = self.path_of(entry)?;
        let canon = fs::canonicalize(&path).map_err(map_io)?;
        if !canon.starts_with(&self.root) {
            return Err(Errno::Perm);
        }
        Ok(canon)
    }
}

impl HostFs for StdHostFs {
    fn root(&mut self) -> Result<Entry, Errno> {
        Ok(Entry(self.root_id))
    }

    fn lookup(&mut self, dir: Entry, name: &[u8]) -> Result<Entry, Errno> {
        let path = self.join_checked(dir, name)?;
        // `metadata` follows symlinks and requires the target to exist.
        fs::metadata(&path).map_err(map_io)?;
        // Containment uses the symlink-resolved target.
        let canon = fs::canonicalize(&path).map_err(map_io)?;
        if !canon.starts_with(&self.root) {
            return Err(Errno::Perm);
        }
        Ok(self.id_for(path))
    }

    fn meta(&mut self, entry: Entry) -> Result<Meta, Errno> {
        let path = self.existing_path(entry)?;
        let md = fs::metadata(&path).map_err(map_io)?;
        let mtime_ms = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
            .unwrap_or(0);
        Ok(Meta {
            is_dir: md.is_dir(),
            size: md.len(),
            mtime_ms,
            mode: mode_of(&md),
        })
    }

    fn read(&mut self, entry: Entry, offset: u64, count: u32) -> Result<Vec<u8>, Errno> {
        let path = self.existing_path(entry)?;
        let md = fs::metadata(&path).map_err(map_io)?;
        if md.is_dir() {
            return Err(Errno::IsDir);
        }
        if count == 0 || offset >= md.len() {
            return Ok(Vec::new());
        }

        let mut file = fs::File::open(&path).map_err(map_io)?;
        file.seek(SeekFrom::Start(offset)).map_err(map_io)?;
        let want = (md.len() - offset).min(count as u64);
        let mut buf = Vec::new();
        file.take(want).read_to_end(&mut buf).map_err(map_io)?;
        Ok(buf)
    }

    fn write(&mut self, entry: Entry, offset: u64, data: &[u8]) -> Result<u32, Errno> {
        let path = self.existing_path(entry)?;
        let md = fs::metadata(&path).map_err(map_io)?;
        if md.is_dir() {
            return Err(Errno::IsDir);
        }
        let len = u32::try_from(data.len()).map_err(|_| Errno::Inval)?;

        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(map_io)?;
        // Extend with zeros when the write starts past EOF (sparse is fine on
        // the platforms this backend targets; `set_len` zero-fills logically).
        if offset > md.len() {
            file.set_len(offset).map_err(map_io)?;
        }
        file.seek(SeekFrom::Start(offset)).map_err(map_io)?;
        file.write_all(data).map_err(map_io)?;
        Ok(len)
    }

    fn read_dir(&mut self, entry: Entry) -> Result<Vec<DirEntry>, Errno> {
        let path = self.existing_path(entry)?;
        let mut names: Vec<Vec<u8>> = Vec::new();
        for item in fs::read_dir(&path).map_err(map_io)? {
            let item = item.map_err(map_io)?;
            names.push(os_name_bytes(&item.file_name()));
        }
        // Stable ordering so repeated reads and id allocation are stable.
        names.sort();

        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let child = path.join(os_name(&name)?);
            let entry = self.id_for(child);
            out.push(DirEntry { name, entry });
        }
        Ok(out)
    }

    fn create(&mut self, dir: Entry, name: &[u8], is_dir: bool) -> Result<Entry, Errno> {
        let path = self.join_checked(dir, name)?;
        if fs::symlink_metadata(&path).is_ok() {
            return Err(Errno::Exists);
        }
        if is_dir {
            create_dir(&path).map_err(map_io)?;
        } else {
            create_file(&path).map_err(map_io)?;
        }
        Ok(self.id_for(path))
    }

    fn remove(&mut self, entry: Entry) -> Result<(), Errno> {
        if entry.0 == self.root_id {
            return Err(Errno::Perm);
        }
        let path = self.path_of(entry)?;
        if !path.starts_with(&self.root) {
            return Err(Errno::Perm);
        }
        // lstat so a symlink is removed as a link, not its target.
        let md = fs::symlink_metadata(&path).map_err(map_io)?;
        if md.is_dir() {
            // Host `rmdir` semantics: only empty directories are removed.
            fs::remove_dir(&path).map_err(map_io)?;
        } else {
            fs::remove_file(&path).map_err(map_io)?;
        }
        self.forget(&path);
        Ok(())
    }

    fn rename(&mut self, dir: Entry, old: &[u8], new: &[u8]) -> Result<Entry, Errno> {
        let old_path = self.join_checked(dir, old)?;
        let new_path = self.join_checked(dir, new)?;
        fs::symlink_metadata(&old_path).map_err(map_io)?;

        let id = match self.by_path.get(&old_path) {
            Some(&id) => id,
            None => self.id_for(old_path.clone()).0,
        };
        fs::rename(&old_path, &new_path).map_err(map_io)?;

        self.by_path.remove(&old_path);
        self.by_path.insert(new_path.clone(), id);
        self.by_id.insert(id, new_path);
        Ok(Entry(id))
    }

    fn truncate(&mut self, entry: Entry) -> Result<Entry, Errno> {
        let path = self.existing_path(entry)?;
        let md = fs::metadata(&path).map_err(map_io)?;
        if md.is_dir() {
            return Err(Errno::IsDir);
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(map_io)?;
        file.set_len(0).map_err(map_io)?;
        Ok(entry)
    }

    fn now_ms(&self) -> u32 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
            .unwrap_or(0)
    }
}

// --- platform helpers ------------------------------------------------------

#[cfg(unix)]
fn os_name(name: &[u8]) -> Result<std::ffi::OsString, Errno> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::OsStr::from_bytes(name).to_os_string())
}

#[cfg(not(unix))]
fn os_name(name: &[u8]) -> Result<std::ffi::OsString, Errno> {
    let s = std::str::from_utf8(name).map_err(|_| Errno::Inval)?;
    Ok(std::ffi::OsString::from(s))
}

#[cfg(unix)]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}

#[cfg(unix)]
fn mode_of(md: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_of(_md: &fs::Metadata) -> u32 {
    0
}

#[cfg(unix)]
fn create_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)
}

#[cfg(not(unix))]
fn create_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn create_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o755).create(path)
}

#[cfg(not(unix))]
fn create_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)
}

fn map_io(e: std::io::Error) -> Errno {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => Errno::NotFound,
        ErrorKind::PermissionDenied => Errno::Perm,
        ErrorKind::AlreadyExists => Errno::Exists,
        ErrorKind::IsADirectory => Errno::IsDir,
        ErrorKind::NotADirectory => Errno::NotDir,
        ErrorKind::InvalidInput => Errno::Inval,
        ErrorKind::Unsupported => Errno::NotSupported,
        _ => match e.raw_os_error() {
            Some(n) if n > 0 => Errno::Other(n as u32),
            _ => Errno::Io,
        },
    }
}

// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "arm9p-native-{}-{}-{}",
                std::process::id(),
                nanos,
                n
            ));
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }

        fn canon(&self) -> PathBuf {
            fs::canonicalize(&self.path).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn root_of(h: &mut StdHostFs) -> Entry {
        HostFs::root(h).unwrap()
    }

    #[test]
    fn root_lookup_meta_read_dir() {
        let tmp = TempDir::new();
        fs::write(tmp.path.join("hello.txt"), b"hello").unwrap();
        fs::create_dir(tmp.path.join("sub")).unwrap();

        let mut h = StdHostFs::new(&tmp.path).unwrap();
        assert_eq!(h.root(), tmp.canon().as_path());

        let root = root_of(&mut h);
        assert_eq!(HostFs::root(&mut h).unwrap(), root);

        let rm = h.meta(root).unwrap();
        assert!(rm.is_dir);

        let f = h.lookup(root, b"hello.txt").unwrap();
        let fm = h.meta(f).unwrap();
        assert!(!fm.is_dir);
        assert_eq!(fm.size, 5);

        let d = h.lookup(root, b"sub").unwrap();
        assert!(h.meta(d).unwrap().is_dir);

        let entries = h.read_dir(root).unwrap();
        let names: Vec<Vec<u8>> = entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec![b"hello.txt".to_vec(), b"sub".to_vec()]);

        // Ids are stable across repeated listings and lookups.
        let again = h.read_dir(root).unwrap();
        for (a, b) in entries.iter().zip(again.iter()) {
            assert_eq!(a.entry, b.entry);
        }
        assert_eq!(h.lookup(root, b"hello.txt").unwrap(), f);
        assert_eq!(h.lookup(root, b"sub").unwrap(), d);
    }

    #[test]
    fn create_write_hole_read() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        let e = h.create(root, b"f.bin", false).unwrap();
        assert_eq!(h.write(e, 0, b"abc").unwrap(), 3);
        assert_eq!(h.write(e, 6, b"XY").unwrap(), 2);

        let m = h.meta(e).unwrap();
        assert!(!m.is_dir);
        assert_eq!(m.size, 8);
        assert_eq!(h.read(e, 0, 100).unwrap(), b"abc\0\0\0XY");

        // Bounded and short reads.
        assert_eq!(h.read(e, 2, 2).unwrap(), b"c\0");
        assert_eq!(h.read(e, 100, 10).unwrap(), b"");
        assert_eq!(h.read(e, 0, 0).unwrap(), b"");

        // Contents survive on the host.
        assert_eq!(fs::read(tmp.path.join("f.bin")).unwrap(), b"abc\0\0\0XY");
    }

    #[test]
    fn truncate_to_zero() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        let e = h.create(root, b"t.txt", false).unwrap();
        h.write(e, 0, b"some data").unwrap();
        assert_eq!(h.meta(e).unwrap().size, 9);

        let same = h.truncate(e).unwrap();
        assert_eq!(same, e);
        assert_eq!(h.meta(e).unwrap().size, 0);
        assert_eq!(h.read(e, 0, 16).unwrap(), b"");
    }

    #[test]
    fn rename_and_remove() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        let a = h.create(root, b"a.txt", false).unwrap();
        h.write(a, 0, b"payload").unwrap();

        let b = h.rename(root, b"a.txt", b"b.txt").unwrap();
        assert_eq!(b, a, "rename keeps the entry id");
        assert!(matches!(h.lookup(root, b"a.txt"), Err(Errno::NotFound)));
        assert_eq!(h.lookup(root, b"b.txt").unwrap(), a);
        assert_eq!(h.read(a, 0, 32).unwrap(), b"payload");

        h.remove(a).unwrap();
        assert!(matches!(h.lookup(root, b"b.txt"), Err(Errno::NotFound)));
        assert!(matches!(h.meta(a), Err(Errno::NotFound)));

        // Empty directory removal works; non-empty is refused.
        let d = h.create(root, b"dir", true).unwrap();
        h.remove(d).unwrap();
        assert!(matches!(h.lookup(root, b"dir"), Err(Errno::NotFound)));

        let d2 = h.create(root, b"dir2", true).unwrap();
        h.create(d2, b"child", false).unwrap();
        assert!(h.remove(d2).is_err());
        assert!(h.meta(d2).unwrap().is_dir);
    }

    #[test]
    fn rejects_escapes_and_bad_names() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        // Lexical `..` escape at the root.
        assert!(matches!(h.lookup(root, b".."), Err(Errno::Perm)));
        assert!(matches!(h.create(root, b"..", false), Err(Errno::Perm)));

        // Bad components.
        assert!(matches!(h.lookup(root, b""), Err(Errno::Inval)));
        assert!(matches!(h.lookup(root, b"a/b"), Err(Errno::Inval)));
        assert!(matches!(h.lookup(root, b"x\0y"), Err(Errno::Inval)));

        // Missing but in-root names are simply NotFound.
        assert!(matches!(
            h.lookup(root, b"does-not-exist"),
            Err(Errno::NotFound)
        ));

        #[cfg(unix)]
        {
            // A symlink inside the share that points outside must be rejected.
            let outside = TempDir::new();
            std::os::unix::fs::symlink(outside.canon(), tmp.path.join("escape-link")).unwrap();
            assert!(matches!(
                h.lookup(root, b"escape-link"),
                Err(Errno::Perm) | Err(Errno::NotFound)
            ));

            // A symlink that stays inside is fine and resolves to its target.
            fs::write(tmp.path.join("inside.txt"), b"ok").unwrap();
            std::os::unix::fs::symlink(tmp.path.join("inside.txt"), tmp.path.join("inside-link"))
                .unwrap();
            let e = h.lookup(root, b"inside-link").unwrap();
            assert_eq!(h.read(e, 0, 8).unwrap(), b"ok");
        }
    }

    #[test]
    fn errno_mapping() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        // Unknown entry ids.
        assert!(matches!(h.meta(Entry(9999)), Err(Errno::NotFound)));
        assert!(matches!(h.read(Entry(9999), 0, 1), Err(Errno::NotFound)));
        assert!(matches!(
            h.write(Entry(9999), 0, b"x"),
            Err(Errno::NotFound)
        ));

        // Create over an existing name.
        fs::write(tmp.path.join("exists"), b"").unwrap();
        assert!(matches!(
            h.create(root, b"exists", false),
            Err(Errno::Exists)
        ));
        assert!(matches!(
            h.create(root, b"exists", true),
            Err(Errno::Exists)
        ));

        // Unknown entry on read_dir/truncate/remove/rename-derived paths.
        assert!(matches!(h.read_dir(Entry(9999)), Err(Errno::NotFound)));
        assert!(matches!(h.truncate(Entry(9999)), Err(Errno::NotFound)));
        assert!(matches!(h.remove(Entry(9999)), Err(Errno::NotFound)));

        // Rename of a missing source.
        assert!(matches!(
            h.rename(root, b"nope", b"other"),
            Err(Errno::NotFound)
        ));

        // Root cannot be removed.
        assert!(matches!(h.remove(root), Err(Errno::Perm)));
    }

    #[test]
    fn directory_read_write_errors() {
        let tmp = TempDir::new();
        let mut h = StdHostFs::new(&tmp.path).unwrap();
        let root = root_of(&mut h);

        let d = h.create(root, b"d", true).unwrap();
        assert!(matches!(h.read(d, 0, 16), Err(Errno::IsDir)));
        assert!(matches!(h.write(d, 0, b"x"), Err(Errno::IsDir)));
        assert!(matches!(h.truncate(d), Err(Errno::IsDir)));

        // write() on a directory path (the root) also fails.
        assert!(matches!(h.write(root, 0, b"x"), Err(Errno::IsDir)));

        // A regular file is fine.
        let f = h.create(root, b"f", false).unwrap();
        h.write(f, 0, b"ok").unwrap();
        assert_eq!(h.read(f, 0, 8).unwrap(), b"ok");
    }

    #[test]
    fn mode_bits_round_trip() {
        let tmp = TempDir::new();
        let path = tmp.path.join("script.sh");
        fs::write(&path, b"#!/bin/sh\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();

            let mut h = StdHostFs::new(&tmp.path).unwrap();
            let root = root_of(&mut h);
            let e = h.lookup(root, b"script.sh").unwrap();
            let m = h.meta(e).unwrap();
            assert_eq!(m.mode & 0o7777, 0o755);
            assert!(!m.is_dir);
        }
    }
}
