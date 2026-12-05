//! **The garbage collection never waits for the meta lock** (lucivy 4.6.1, 5 December 2026).
//!
//! The collection runs on a scheduler thread (the segment updater actor) and took `META_LOCK` blocking. A reader
//! reloading holds that lock while it waits for its segment readers, opened as scheduler tasks
//! (`InnerIndexReader::open_segment_readers`). With two scheduler threads — one in the collection, waiting for the lock;
//! the other in a merge, waiting for the managed list the collection held — no thread was left for the reader, and
//! everything stopped: the core CI of lucivy's PR 74 froze six hours on `test_merge_drops_dead_ids`, reproduced on
//! luciepc pinned to two cores, stacks read under GDB. The collection now tries the lock and skips its turn when a
//! reader holds it; the next one collects. Here the test holds the lock as a reloading reader would.

use std::sync::mpsc;
use std::time::Duration;

use ld_lucivy::directory::{Directory, META_LOCK};
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter};

#[test]
fn the_collection_skips_its_turn_while_a_reader_holds_the_meta_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Schema::builder();
    let text = builder.add_text_field("text", TEXT);
    let index = Index::create_in_dir(dir.path(), builder.build()).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    for i in 0..3 {
        writer.add_document(doc!(text => format!("document {i}"))).unwrap();
        writer.commit().unwrap();
    }
    writer.wait_pending_merges().unwrap();

    let held = index.directory().acquire_lock(&META_LOCK).expect("a reader's meta lock");
    let (tx, rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        let r = writer.garbage_collect_files();
        let _ = tx.send(r.map(|g| g.deleted_files.len()));
        writer
    });
    let answered = rx.recv_timeout(Duration::from_secs(20));
    drop(held);
    let collected = answered.expect("the collection waited for the meta lock a reader holds (it must skip its turn)");
    assert!(collected.is_ok(), "a busy meta lock is not an error: {collected:?}");

    // The lock released, the next collection collects as before.
    let writer = writer.join().unwrap();
    writer.garbage_collect_files().expect("a collection with the lock free");
}
