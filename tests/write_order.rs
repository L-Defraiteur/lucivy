//! **Every file a `meta.json` names is written before it, and deleted only after a later `meta.json` no longer names
//! it** (25 December 2026).
//!
//! A store that carries out the directory's operations in the order it receives them must never be left with a
//! `meta.json` that names a file gone, or not there yet, whenever the process dies. Three paths decide that order:
//!
//! 1. the pair a segment minted in the shard dictionary (`<segment>.<field>.minted.sfx` and `.minted.termtexts`,
//!    `dictionary::pair_file_names`) is written with the segment, before the commit's `meta.json` names it pending;
//! 2. a pair a fold consumed is deleted by `delete_consumed_pairs`, after the `save_metas` that no longer names it;
//! 3. a segment a merge replaced is deleted by the collection (`garbage_collect_files`), after the `save_metas` that no
//!    longer names it.
//!
//! The witness wraps a `RamDirectory` in a directory that journals, in the order they complete, every file written
//! (`atomic_write`, and `open_write` at its `terminate`) and every file deleted, with the bytes of each `meta.json`.
//! The journal is then replayed one operation at a time, keeping the files present and the last `meta.json`; the
//! first test fails at any operation where that `meta.json` names a file absent, and says which.
//!
//! The second test is its contrary: the same journal through a make-believe store that holds the writes until its
//! next flush and lets the deletions through at once. Its process dying before a flush leaves an older `meta.json`
//! naming a consumed pair and a merged segment it already deleted, and the same replay sees both: the check of the
//! first test is not green by construction.

use std::collections::{BTreeSet, HashSet};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ld_lucivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use ld_lucivy::directory::{
    AntiCallToken, Directory, DirectoryLock, FileHandle, Lock, RamDirectory, TerminatingWrite, WatchCallback,
    WatchHandle, WritePtr,
};
use ld_lucivy::index::SfxDictionaryMeta;
use ld_lucivy::indexer::NoMergePolicy;
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::suffix_fst::dictionary::{LEGACY_MINTED_SFX_EXT, LEGACY_MINTED_TEXTS_EXT, MINTED_SFX_EXT, MINTED_TEXTS_EXT};
use ld_lucivy::{doc, Index, IndexSettings, IndexWriter};

const META: &str = "meta.json";

/// One operation of the directory, as it completed.
#[derive(Clone, Debug)]
enum Op {
    /// A file written whole: `bytes` kept for `meta.json` only.
    Write { path: String, bytes: Option<Vec<u8>> },
    /// A file deleted (a deletion of a file that did not exist is not journaled: nothing changed).
    Delete { path: String },
    /// A step of the scenario ended: where a store that holds its writes would flush them.
    Mark { step: &'static str },
}

type Journal = Arc<Mutex<Vec<Op>>>;

/// A `RamDirectory` that journals what it writes and deletes. The journal's lock is held through the operation, so
/// that the journal's order is the order in which the operations took effect. Locks go straight to the inner
/// directory, unjournaled: they are no file of the index.
#[derive(Clone)]
struct Journaling {
    inner: RamDirectory,
    journal: Journal,
}

impl std::fmt::Debug for Journaling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Journaling")
    }
}

impl Journaling {
    fn new() -> Self {
        Journaling { inner: RamDirectory::create(), journal: Arc::default() }
    }
    fn mark(&self, step: &'static str) {
        self.journal.lock().unwrap().push(Op::Mark { step });
    }
    fn ops(&self) -> Vec<Op> {
        self.journal.lock().unwrap().clone()
    }
}

fn name_of(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

/// The writer of `open_write`: the file counts as written at its `terminate`, or at its drop without one.
struct JournaledWrite {
    inner: WritePtr,
    path: String,
    journal: Journal,
    recorded: bool,
}

impl Write for JournaledWrite {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl TerminatingWrite for JournaledWrite {
    fn terminate_ref(&mut self, token: AntiCallToken) -> io::Result<()> {
        let mut journal = self.journal.lock().unwrap();
        self.inner.terminate_ref(token)?;
        journal.push(Op::Write { path: self.path.clone(), bytes: None });
        self.recorded = true;
        Ok(())
    }
}

impl Drop for JournaledWrite {
    fn drop(&mut self) {
        if !self.recorded {
            let mut journal = self.journal.lock().unwrap();
            let _ = self.inner.flush();
            journal.push(Op::Write { path: self.path.clone(), bytes: None });
        }
    }
}

impl Directory for Journaling {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.inner.get_file_handle(path)
    }
    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        let mut journal = self.journal.lock().unwrap();
        self.inner.delete(path)?;
        journal.push(Op::Delete { path: name_of(path) });
        Ok(())
    }
    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }
    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        let inner = self.inner.open_write(path)?;
        let writer: Box<dyn TerminatingWrite> = Box::new(JournaledWrite {
            inner,
            path: name_of(path),
            journal: self.journal.clone(),
            recorded: false,
        });
        Ok(BufWriter::new(writer))
    }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.inner.atomic_read(path)
    }
    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut journal = self.journal.lock().unwrap();
        self.inner.atomic_write(path, data)?;
        let name = name_of(path);
        let bytes = (name == META).then(|| data.to_vec());
        journal.push(Op::Write { path: name, bytes });
        Ok(())
    }
    fn atomic_write_unsynced(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut journal = self.journal.lock().unwrap();
        self.inner.atomic_write_unsynced(path, data)?;
        let name = name_of(path);
        let bytes = (name == META).then(|| data.to_vec());
        journal.push(Op::Write { path: name, bytes });
        Ok(())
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

/// What one `meta.json` names, read from its bytes.
#[derive(Clone, Debug)]
struct MetaView {
    /// The segments, `(uuid as in file names, opstamp of its deletes)`.
    segments: Vec<(String, Option<u64>)>,
    /// The dictionary's files: its live generations and its pending pairs.
    dictionary_files: HashSet<PathBuf>,
    pending: Vec<String>,
}

fn read_meta(bytes: &[u8]) -> MetaView {
    let value: serde_json::Value = serde_json::from_slice(bytes).expect("meta.json is JSON");
    let segments = value["segments"].as_array().cloned().unwrap_or_default().iter().map(|s| {
        let id = s["segment_id"].as_str().expect("a segment_id").replace('-', "").to_lowercase();
        (id, s["deletes"]["opstamp"].as_u64())
    }).collect();
    let dictionary: Option<SfxDictionaryMeta> = value.get("sfx_dictionary").filter(|d| !d.is_null())
        .map(|d| serde_json::from_value(d.clone()).expect("sfx_dictionary is a dictionary meta"));
    MetaView {
        segments,
        dictionary_files: dictionary.as_ref().map(|d| d.files().into_iter().collect()).unwrap_or_default(),
        pending: dictionary.map(|d| d.pending_segments).unwrap_or_default(),
    }
}

fn is_pair_file(name: &str) -> bool {
    [MINTED_SFX_EXT, MINTED_TEXTS_EXT, LEGACY_MINTED_SFX_EXT, LEGACY_MINTED_TEXTS_EXT]
        .iter().any(|ext| name.ends_with(&format!(".{ext}")))
}

impl MetaView {
    /// Whether this meta names `name`: a file of one of its segments (its pair aside, and its `.del` of the opstamp it
    /// names only), a file of a live generation, or a file of a pending pair.
    fn names(&self, name: &str) -> bool {
        if name == META {
            return false;
        }
        if self.dictionary_files.contains(Path::new(name)) {
            return true;
        }
        // A pair not pending was folded away, and a generation not live is garbage: neither is named.
        if is_pair_file(name) || name.starts_with("dict-") {
            return false;
        }
        self.segments.iter().any(|(uuid, deletes)| {
            let Some(rest) = name.strip_prefix(uuid.as_str()).and_then(|r| r.strip_prefix('.')) else { return false };
            if rest == "store.temp" {
                return false;
            }
            if rest.ends_with(".del") {
                return deletes.is_some_and(|o| rest == format!("{o}.del"));
            }
            true
        })
    }
    fn names_segment_of(&self, name: &str) -> bool {
        self.segments.iter().any(|(uuid, _)| name.starts_with(&format!("{uuid}.")))
    }
}

/// A place in the sequence where the last `meta.json` names a file absent.
#[derive(Clone, Debug)]
struct Gap {
    at: usize,
    file: String,
    why: &'static str,
}

impl Gap {
    fn is_pair(&self) -> bool {
        is_pair_file(&self.file)
    }
    fn is_segment_file(&self) -> bool {
        is_segment_file(&self.file)
    }
}

/// A file of a segment: neither `meta.json`, nor a pair, nor a dictionary generation, nor the managed list.
fn is_segment_file(name: &str) -> bool {
    name != META && !is_pair_file(name) && !name.starts_with("dict-") && !name.starts_with('.')
}

/// The state a store is left with after `ops`: the files present and the last `meta.json`.
struct Replay {
    present: BTreeSet<String>,
    meta: Option<MetaView>,
    gaps: Vec<Gap>,
}

/// Replay `ops` one at a time, as a store that carries them out in that order: after each, the last `meta.json` must
/// name no file deleted and no file not yet written. Files never written in the whole sequence are left aside (a name
/// a formula gives that this index never makes, a legacy pair name).
fn replay(ops: &[Op]) -> Replay {
    let ever_written: BTreeSet<String> = ops.iter().filter_map(|op| match op {
        Op::Write { path, .. } => Some(path.clone()),
        _ => None,
    }).collect();
    let mut seen_written: BTreeSet<String> = BTreeSet::new();
    let mut state = Replay { present: BTreeSet::new(), meta: None, gaps: Vec::new() };
    for (at, op) in ops.iter().enumerate() {
        match op {
            Op::Mark { .. } => {}
            Op::Write { path, bytes } => {
                if path == META {
                    let meta = read_meta(bytes.as_deref().expect("the bytes of meta.json are journaled"));
                    for file in ever_written.iter().filter(|f| meta.names(f) && !state.present.contains(*f)) {
                        let why = if seen_written.contains(file) {
                            "meta.json written naming a file already deleted"
                        } else {
                            "meta.json written naming a file not yet written"
                        };
                        state.gaps.push(Gap { at, file: file.clone(), why });
                    }
                    state.meta = Some(meta);
                }
                state.present.insert(path.clone());
                seen_written.insert(path.clone());
            }
            Op::Delete { path } => {
                if state.meta.as_ref().is_some_and(|m| m.names(path)) {
                    state.gaps.push(Gap { at, file: path.clone(), why: "deleted while the last meta.json names it" });
                }
                state.present.remove(path);
            }
        }
    }
    state
}

fn describe(ops: &[Op], gap: &Gap) -> String {
    let around: Vec<String> = ops[gap.at.saturating_sub(4)..(gap.at + 2).min(ops.len())].iter().map(|op| match op {
        Op::Write { path, .. } => format!("write {path}"),
        Op::Delete { path } => format!("delete {path}"),
        Op::Mark { step } => format!("-- {step} --"),
    }).collect();
    format!("operation {}: {} — {} (around it: {})", gap.at, gap.why, gap.file, around.join(", "))
}

/// Wait until the `meta.json` on disk names none of `pending` (a fold consumed them) and the fold's write is settled.
fn wait_folded(index: &Index, pending: &[String]) -> ld_lucivy::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        index.dictionary_fold().wait_settled();
        let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
        if on_disk.pending_segments.iter().all(|u| !pending.contains(u)) {
            index.dictionary_fold().wait_settled();
            return Ok(());
        }
        assert!(std::time::Instant::now() < deadline, "the fold did not land: {on_disk:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A dictionary index on a journaling directory: a commit whose pair stays pending, a commit whose fold consumes it,
/// one more commit, then a merge of every segment and a collection. Returns the journal.
fn journal_of_a_fold_and_a_merge() -> ld_lucivy::Result<Vec<Op>> {
    // The first commit holds the fold slot so that its pair stays pending: a synchronous fold would wait on it forever.
    assert!(std::env::var("LUCIVY_DICT_SYNC_FOLD").map_or(true, |v| v == "0"),
        "this witness needs the background fold: run it without LUCIVY_DICT_SYNC_FOLD (or with =0)");
    let dir = Journaling::new();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = IndexSettings { sfx_version: 4, ..Default::default() };
    let index = Index::create(dir.clone(), schema_builder.build(), settings)?;
    assert!(index.sfx_dictionary().is_some(), "a dictionary index");
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.set_merge_policy(Box::new(NoMergePolicy));
    dir.mark("created");

    // 1. The fold slot held through the first commit: its pair stays pending in meta.json.
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => "a lantern swings above the quay"))?;
    writer.commit()?;
    index.dictionary_fold().finish();
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert!(!pending.is_empty(), "meta.json names the first commit's pair as pending");
    dir.mark("first commit, its pair pending");

    // 2. The next commit starts the fold, which consumes both pairs and writes the meta.json of its generation.
    writer.add_document(doc!(text => "copper kettles hang in the scullery"))?;
    writer.commit()?;
    wait_folded(&index, &pending)?;
    dir.mark("second commit and its fold");

    // 3. One more commit: it deletes what a busy meta lock may have kept at the fold.
    writer.add_document(doc!(text => "the ferryman counts his oars twice"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    dir.mark("third commit");

    // 4. A merge of every segment, and the collection of the merged ones.
    let ids = index.searchable_segment_ids()?;
    assert!(ids.len() >= 2, "segments to merge: {ids:?}");
    writer.merge(&ids)?;
    index.dictionary_fold().wait_settled();
    writer.garbage_collect_files()?;
    dir.mark("merge and collection");

    // 5. A last commit and its collection.
    writer.add_document(doc!(text => "moths gather where the porch light hums"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    writer.garbage_collect_files()?;
    writer.wait_merging_threads()?;
    dir.mark("end");
    Ok(dir.ops())
}

/// The journal went through every path the witness is about, or its green proves nothing.
fn assert_the_journal_covers_the_three_paths(ops: &[Op]) {
    let metas: Vec<MetaView> = ops.iter().filter_map(|op| match op {
        Op::Write { path, bytes: Some(b) } if path == META => Some(read_meta(b)),
        _ => None,
    }).collect();
    let written: BTreeSet<&str> = ops.iter().filter_map(|op| match op {
        Op::Write { path, .. } => Some(path.as_str()),
        _ => None,
    }).collect();
    let deleted: Vec<&str> = ops.iter().filter_map(|op| match op {
        Op::Delete { path } => Some(path.as_str()),
        _ => None,
    }).collect();
    let named_pair_written = metas.iter().any(|m| !m.pending.is_empty()
        && written.iter().any(|w| is_pair_file(w) && m.names(w)));
    assert!(named_pair_written, "no meta.json named a pair written: the scenario left the pending pairs untried");
    let pair_deleted = deleted.iter().any(|d| is_pair_file(d) && metas.iter().any(|m| m.names(d)));
    assert!(pair_deleted, "no pair a meta.json named was deleted: the consumed pairs were never deleted; deleted: {deleted:?}");
    let segment_deleted = deleted.iter().any(|d| is_segment_file(d) && metas.iter().any(|m| m.names_segment_of(d) && m.names(d)));
    assert!(segment_deleted, "no file of a segment a meta.json named was deleted: the merged segments were never collected; deleted: {deleted:?}");
}

/// **Lucivy writes before the `meta.json` that names, and deletes after the one that no longer names**: replayed in
/// the order lucivy did them, no operation leaves the last `meta.json` naming a file absent — not a pending pair, not
/// a consumed pair, not a merged segment.
#[test]
fn every_file_a_meta_names_is_written_before_it_and_deleted_only_after_a_meta_that_no_longer_names_it() -> ld_lucivy::Result<()> {
    let ops = journal_of_a_fold_and_a_merge()?;
    assert_the_journal_covers_the_three_paths(&ops);
    let replayed = replay(&ops);
    eprintln!("{} operations journaled, {} gap(s)", ops.len(), replayed.gaps.len());
    if let Some(first) = replayed.gaps.first() {
        let all: Vec<String> = replayed.gaps.iter().map(|g| describe(&ops, g)).collect();
        panic!("a store that runs lucivy's operations in order can be left with a meta.json naming a file absent: {}\nall gaps:\n{}",
            describe(&ops, first), all.join("\n"));
    }
    Ok(())
}

/// What a store that holds its writes until a flush and lets the deletions through at once makes durable, in order,
/// from `ops`; and, for each flush, how many of those operations precede it (a death right before that flush).
fn through_a_store_that_holds_writes(ops: &[Op]) -> (Vec<Op>, Vec<(&'static str, usize)>) {
    let mut durable: Vec<Op> = Vec::new();
    let mut held: Vec<Op> = Vec::new();
    let mut flushes = Vec::new();
    for op in ops {
        match op {
            Op::Write { .. } => held.push(op.clone()),
            Op::Delete { path } => {
                // A file held and deleted before the flush never reaches the store.
                held.retain(|h| !matches!(h, Op::Write { path: p, .. } if p == path));
                durable.push(op.clone());
            }
            Op::Mark { step } => {
                flushes.push((*step, durable.len()));
                durable.append(&mut held);
                durable.push(op.clone());
            }
        }
    }
    flushes.push(("never flushed", durable.len()));
    durable.append(&mut held);
    (durable, flushes)
}

/// **The contrary: a store that holds the writes and lets the deletions through is left, at a death before its
/// flush, with a `meta.json` that names a deleted pair and a deleted merged segment**, and the replay of the first
/// test sees both. The same journal as the first test; only the store's order differs.
#[test]
fn a_store_that_holds_writes_and_lets_deletions_through_is_left_with_a_meta_naming_deleted_files() -> ld_lucivy::Result<()> {
    let ops = journal_of_a_fold_and_a_merge()?;
    assert_the_journal_covers_the_three_paths(&ops);
    let (durable, flushes) = through_a_store_that_holds_writes(&ops);

    // A death right before each flush: what the store holds then.
    let mut dead_pair = None;
    let mut dead_segment = None;
    for &(step, before) in &flushes {
        let left = replay(&durable[..before]);
        let Some(meta) = left.meta.as_ref() else { continue };
        let written: BTreeSet<String> = durable[..before].iter().filter_map(|op| match op {
            Op::Write { path, .. } => Some(path.clone()),
            _ => None,
        }).collect();
        for file in written.iter().filter(|f| meta.names(f) && !left.present.contains(*f)) {
            if is_pair_file(file) {
                dead_pair.get_or_insert((step, file.clone()));
            } else if is_segment_file(file) && meta.names_segment_of(file) {
                dead_segment.get_or_insert((step, file.clone()));
            }
        }
    }
    eprintln!("a death before the flush of the step: {dead_pair:?} (pair), {dead_segment:?} (merged segment)");
    let (step, pair) = dead_pair.expect("a death before a flush leaves a meta.json naming a deleted pair");
    eprintln!("dead before the flush of '{step}': its meta.json names the deleted pair {pair}");
    let (step, segment) = dead_segment.expect("a death before a flush leaves a meta.json naming a deleted merged segment");
    eprintln!("dead before the flush of '{step}': its meta.json names the deleted file {segment}");

    // The replay of the first test, over the store's order, sees both.
    let replayed = replay(&durable);
    for g in &replayed.gaps {
        eprintln!("{}", describe(&durable, g));
    }
    assert!(replayed.gaps.iter().any(|g| g.is_pair()), "the replay sees the deleted pair");
    assert!(replayed.gaps.iter().any(|g| g.is_segment_file()), "the replay sees the deleted merged segment");
    Ok(())
}
