//! **`.managed.json` is made durable once per commit, not once per new file** (lucivy 4.5.2, 30 November 2026).
//!
//! `ManagedDirectory` registers every file it creates in `.managed.json`, so that garbage collection knows which
//! files lucivy owns. It rewrote that list with `atomic_write` at every new file, and under `MmapDirectory` each
//! `atomic_write` is an `fsync`: a one-document segment is 25 files, so 25 more `fsync` per commit (measured at about
//! 8 ms per file on a rag3db index). The list is now rewritten without `fsync` at each new file
//! (`atomic_write_unsynced`) and made durable once, before the commit's `meta.json` (`persist_pending`). A killed
//! process loses nothing (the page cache keeps the write); only a power loss in the middle of a commit may leave
//! files that no list names, which the index never reads.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ld_lucivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use ld_lucivy::directory::{
    Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle, WritePtr,
};
use ld_lucivy::indexer::NoMergePolicy;
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexSettings, IndexWriter};

/// A directory that counts the durable and the deferred whole-file writes, by path.
#[derive(Clone, Debug)]
struct Counting {
    inner: MmapDirectory,
    durable: Arc<Mutex<Vec<PathBuf>>>,
    deferred: Arc<Mutex<Vec<PathBuf>>>,
}

impl Counting {
    fn durable_writes_of(&self, name: &str) -> usize {
        self.durable.lock().unwrap().iter().filter(|p| p == &Path::new(name)).count()
    }
    fn clear(&self) {
        self.durable.lock().unwrap().clear();
        self.deferred.lock().unwrap().clear();
    }
}

impl Directory for Counting {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.inner.get_file_handle(path)
    }
    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }
    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }
    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        self.inner.open_write(path)
    }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.inner.atomic_read(path)
    }
    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.durable.lock().unwrap().push(path.to_path_buf());
        self.inner.atomic_write(path, data)
    }
    fn atomic_write_unsynced(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.deferred.lock().unwrap().push(path.to_path_buf());
        self.inner.atomic_write_unsynced(path, data)
    }
    fn persist_pending(&self) -> io::Result<()> {
        self.inner.persist_pending()
    }
    fn sync_directory(&self) -> io::Result<()> {
        self.inner.sync_directory()
    }
    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.inner.acquire_lock(lock)
    }
    fn watch(&self, watch_callback: WatchCallback) -> ld_lucivy::Result<WatchHandle> {
        self.inner.watch(watch_callback)
    }
}

#[test]
fn a_one_document_commit_makes_the_managed_list_durable_once() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = Counting {
        inner: MmapDirectory::open(scratch.path()).unwrap(),
        durable: Arc::default(),
        deferred: Arc::default(),
    };
    let mut builder = Schema::builder();
    let text = builder.add_text_field("text", TEXT);
    let index = Index::create(dir.clone(), builder.build(), IndexSettings::default()).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    writer.set_merge_policy(Box::new(NoMergePolicy));
    writer.add_document(doc!(text => "the first commit")).unwrap();
    writer.commit().unwrap();

    dir.clear();
    writer.add_document(doc!(text => "one more document")).unwrap();
    writer.commit().unwrap();
    let durable = dir.durable_writes_of(".managed.json");
    assert!(durable <= 1, "a one-document commit made .managed.json durable {durable} times, not once");

    // The list made durable names every file the index reads: what garbage collection must never delete.
    let listed: std::collections::HashSet<PathBuf> =
        serde_json::from_slice(&std::fs::read(scratch.path().join(".managed.json")).unwrap()).unwrap();
    let living = index.searchable_segment_metas().unwrap().into_iter()
        .flat_map(|m| m.list_files()).collect::<Vec<_>>();
    assert!(!living.is_empty());
    for f in living {
        if scratch.path().join(&f).exists() {
            assert!(listed.contains(&f), "{f:?} is read by the index but absent from the durable .managed.json");
        }
    }
    drop(writer);
}
