//! **Deferred syncs** (lucivy 4.7.0, `commit_visible`). Between two durable points of an index, a caller may ask its
//! directories not to sync: the files are written, renamed and read as usual, but no `fsync` is made. What was not
//! synced is remembered, per index root, and synced at the next durable point ([`sync_pending`]).
//!
//! Two safeguards keep a durable point durable:
//! - the files written without a sync are listed in memory; [`sync_pending`] syncs them, then their directories, before
//!   the durable point names them;
//! - a process may die with files not synced, and the next process does not know them. A marker file at the index root
//!   ([`UNSYNCED_MARKER`]) is written, and synced, before the first deferred write; [`sync_pending`] removes it once
//!   everything is synced. A writer that opens an index finding the marker calls [`sync_everything_under`] first.
//!
//! The registry is keyed by canonical index root; a directory defers when one of its ancestors (itself included) is a
//! root in deferral.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The marker of an index root whose deferred writes are not all synced.
pub const UNSYNCED_MARKER: &str = "_unsynced";

#[derive(Default)]
struct Root {
    /// How many callers defer syncs under this root now.
    depth: usize,
    files: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
    marked: bool,
}

fn registry() -> &'static Mutex<BTreeMap<PathBuf, Root>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<PathBuf, Root>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn canonical(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        OpenOptions::new().read(true).open(dir)?.sync_data()?;
    }
    #[cfg(windows)]
    {
        let _ = dir;
    }
    Ok(())
}

/// Syncs are deferred under `root` until the matching [`end`].
pub fn begin(root: &Path) {
    let root = canonical(root);
    registry().lock().unwrap_or_else(|e| e.into_inner()).entry(root).or_default().depth += 1;
}

/// The end of a [`begin`]: later writes sync again; what was deferred stays pending until [`sync_pending`].
pub fn end(root: &Path) {
    let root = canonical(root);
    if let Some(r) = registry().lock().unwrap_or_else(|e| e.into_inner()).get_mut(&root) {
        r.depth = r.depth.saturating_sub(1);
    }
}

/// The root in deferral that holds `path`, if any.
fn deferring_root(map: &BTreeMap<PathBuf, Root>, path: &Path) -> Option<PathBuf> {
    map.iter().find(|(root, r)| r.depth > 0 && path.starts_with(root)).map(|(root, _)| root.clone())
}

/// Whether a write under `path` defers its sync now (a root that holds it is between a [`begin`] and its [`end`]):
/// a meta written there is not durable, and says so to an older lucivy (`index::tagged_mark`). Only that index: one
/// that defers beside it changes nothing here.
pub fn defers_under(path: &Path) -> bool {
    deferring_root(&registry().lock().unwrap_or_else(|e| e.into_inner()), path).is_some()
}

/// Whether a write at `path` defers its sync now; if so, it is remembered (the file, and its directory).
pub fn defer_file(path: &Path) -> io::Result<bool> {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    let Some(root) = deferring_root(&map, path) else { return Ok(false) };
    let r = map.get_mut(&root).expect("the root just found");
    if !r.marked {
        // Durable before anything is deferred: a death from now on leaves the marker.
        let marker = root.join(UNSYNCED_MARKER);
        File::create(&marker)?.sync_data()?;
        sync_dir(&root)?;
        r.marked = true;
    }
    r.files.insert(path.to_path_buf());
    if let Some(parent) = path.parent() {
        r.dirs.insert(parent.to_path_buf());
    }
    Ok(true)
}

/// Whether a sync of the directory `dir` is deferred now; if so, it is remembered.
pub(crate) fn defer_dir(dir: &Path) -> bool {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    let Some(root) = deferring_root(&map, dir) else { return false };
    map.get_mut(&root).expect("the root just found").dirs.insert(dir.to_path_buf());
    true
}

/// How many files under `root` wait for a sync.
pub fn pending(root: &Path) -> usize {
    let root = canonical(root);
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(&root).map(|r| r.files.len()).unwrap_or(0)
}

/// **Syncs what was deferred under `root`**: the files that still exist (a merge or a collection may have removed
/// some), then their directories, then removes the marker. Returns how many files were synced.
pub fn sync_pending(root: &Path) -> io::Result<usize> {
    let key = canonical(root);
    let (files, dirs, marked) = {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(&key) {
            Some(r) => (std::mem::take(&mut r.files), std::mem::take(&mut r.dirs), std::mem::replace(&mut r.marked, false)),
            None => return Ok(0),
        }
    };
    let mut synced = 0;
    for file in &files {
        match File::open(file) {
            Ok(f) => {
                f.sync_data()?;
                synced += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    for dir in &dirs {
        match sync_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if marked || key.join(UNSYNCED_MARKER).exists() {
        match std::fs::remove_file(key.join(UNSYNCED_MARKER)) {
            Ok(()) => sync_dir(&key)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(synced)
}

/// **Syncs every file and directory under `root`**, then removes the marker: what a writer does at the opening of an
/// index left with the marker by a process that died between a deferred write and the next durable point.
pub fn sync_everything_under(root: &Path) -> io::Result<usize> {
    let mut synced = 0;
    let mut stack = vec![root.to_path_buf()];
    let mut dirs = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n != UNSYNCED_MARKER) {
                File::open(&path)?.sync_data()?;
                synced += 1;
            }
        }
        dirs.push(dir);
    }
    for dir in dirs.iter().rev() {
        sync_dir(dir)?;
    }
    match std::fs::remove_file(root.join(UNSYNCED_MARKER)) {
        Ok(()) => sync_dir(root)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(synced)
}
