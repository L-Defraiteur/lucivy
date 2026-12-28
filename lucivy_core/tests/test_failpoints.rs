//! **The engine's test doors, through `lucivy_core`** (feature `failpoints`, run by hand:
//! `cargo test -p lucivy-core --features failpoints --test test_failpoints`).
#![cfg(feature = "failpoints")]

mod common;
#[path = "common/views.rs"]
mod views;

use lucivy_core::maintenance::MaintenanceRequest;
use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;
use std::path::Path;

/// What luciole says waits on what: in the message of a witness that gave up waiting (24 December 2026).
fn wait_graph() -> String {
    format!("luciole wait graph:\n{}", luciole::scheduler::dump_wait_graph_text())
}

/// The release of a door, bounded: 30 s at most, then the door lets go and says what waits on what, so that a witness
/// fails instead of freezing a pass.
fn bounded_release(rx: &std::sync::Mutex<std::sync::mpsc::Receiver<()>>) {
    allow_stacks();
    if rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).is_err() {
        eprintln!("a door held 30 s lets go: {}", wait_graph());
    }
}

/// Let another session of the same user take this process's stacks (`ptrace_scope=1`).
fn allow_stacks() {
    #[cfg(target_os = "linux")]
    {
        // A stack can be taken by `eu-stack -p` from another session.
        unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY); }
    }
}


/// **`maintain` names the segment of a text cited again after its reprieve** (19 November 2026). A
/// compaction that does not see a segment (the door hides one) puts its texts in reprieve; the next
/// `maintain` takes them back and says so in its report: shard, field, id and the segment that cites
/// them. That name is what rag3weaver keeps in its maintenance note, to find why a compaction missed a
/// segment on the host.
#[test]
fn maintain_names_the_segment_of_a_text_back_from_its_reprieve() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("revived");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }],
        "shards": 1
    }))
    .unwrap();
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn seenword alpha" })).unwrap();
    index.commit().unwrap();
    index.add_document_json(2, &serde_json::json!({ "content": "fn hiddenword beta" })).unwrap();
    index.commit().unwrap();

    fail::cfg("compact_dictionary::hide_segments", "1*return").unwrap();
    let first = index.maintain(&MaintenanceRequest { compact: true, ..Default::default() }).unwrap();
    fail::remove("compact_dictionary::hide_segments");
    assert!(first.dictionary_revived.is_empty(), "{:?}", first.dictionary_revived);

    let second = index.maintain(&MaintenanceRequest { compact: true, ..Default::default() }).unwrap();
    assert!(!second.dictionary_revived.is_empty(), "the second maintain names what came back");
    assert!(
        second.dictionary_revived.iter().all(|r| r.starts_with("shard_0: field ") && r.contains(", segment ")),
        "{:?}",
        second.dictionary_revived
    );
    assert!(second.summary().contains("cited again after their reprieve"), "{}", second.summary());
    let check = index.check_dictionary().unwrap();
    assert_eq!(check.fields.iter().map(|f| f.unknown).sum::<u64>(), 0, "{check:?}");
    index.close().unwrap();
}

/// **A revert is all or nothing** (lucivy 4.4.0): a failure injected on the third shard leaves the four at their
/// former generation.
#[test]
fn revert_to_is_all_or_nothing() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("tagged-atomic");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 4 })).unwrap();
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    for (g, n) in [(1u64, 40u64), (2, 80)] {
        for i in 0..n {
            index.add_document_json(g * 1_000 + i, &serde_json::json!({ "content": format!("doc {g} {i}") })).unwrap();
        }
        index.commit_tagged(g).unwrap();
    }
    let docs = index.num_docs();
    fail::cfg("tagged::revert_shard", "2*off->1*return").unwrap();
    assert!(index.revert_to(1).is_err(), "the third shard fails");
    fail::remove("tagged::revert_shard");
    assert_eq!(index.num_docs(), docs, "the four shards stay at generation 2");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2], 2));
}

/// **A tagged commit dies after a shard wrote its `meta.<g>.json` and before the root names `g`** (lucivy 4.6, 30
/// November 2026). A real death: a child process builds generations 1 and 2, writes what generation 2 answers, then
/// dies in `commit_tagged(3)` at the door, by `abort` (no destructor, no `close`). Reopened by the parent, the index
/// says that a shard is ahead, comes back to 2 bit for bit; the next `commit_tagged(3)`, taken by another shard, does
/// not read the orphan, nor does any revert after it.
#[test]
fn a_tagged_commit_cut_before_the_root_comes_back_bit_for_bit() {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 4
    })).unwrap();
    let snap = |index: &ShardedHandle| -> Vec<(u64, u32)> {
        let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "common" })).unwrap();
        let results = index.search(&q, 100, None).unwrap();
        let mut r: Vec<(u64, u32)> = index.node_ids_of(&results).unwrap().into_iter().zip(results.iter().map(|r| r.score.to_bits())).collect();
        r.sort();
        r
    };

    // The doors are process-wide: the parent holds the scenario too, or another test's door fires in its commits.
    let _scenario = fail::FailScenario::setup();
    if let Ok(path) = std::env::var("LUCIVY_TEST_CUT_CHILD") {
        let index = ShardedHandle::create(&path, &config).unwrap();
        for i in 0..8u64 {
            index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha {i}") })).unwrap();
        }
        index.commit_tagged(1).unwrap();
        index.add_document_json(101, &serde_json::json!({ "content": "common beta" })).unwrap();
        index.commit_tagged(2).unwrap();
        std::fs::write(format!("{path}.at_2.json"), serde_json::to_vec(&snap(&index)).unwrap()).unwrap();
        index.add_document_json(102, &serde_json::json!({ "content": "common gamma cut" })).unwrap();
        fail::cfg("tagged::before_root", "return").unwrap();
        assert!(index.commit_tagged(3).is_err(), "the injected death");
        std::process::abort();
    }

    let dir = common::scratch("floors-cut");
    let path = dir.path().join("index").to_str().unwrap().to_string();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["a_tagged_commit_cut_before_the_root_comes_back_bit_for_bit", "--exact", "--nocapture", "--test-threads", "1"])
        .env("LUCIVY_TEST_CUT_CHILD", &path)
        .status().unwrap();
    assert!(!child.success(), "the child dies at the door");
    let at_2: Vec<(u64, u32)> = serde_json::from_slice(&std::fs::read(format!("{path}.at_2.json")).unwrap()).unwrap();
    let orphan_shard = (0..4).find(|i| Path::new(&path).join(format!("shard_{i}/meta.3.json")).exists()).expect("a shard wrote meta.3.json");

    // Reopened as the caller does after a death: a shard is ahead of the root, the index goes back.
    let index = ShardedHandle::open(&path).unwrap();
    assert!(index.tagged_generations().is_err(), "a shard says 3, the root 2: seen");
    index.revert_to(2).unwrap();
    assert_eq!(snap(&index), at_2, "back at 2, bit for bit");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2], 2));

    // Generation 3 again, taken by another shard: a delete of a document that lives elsewhere.
    let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "alpha" })).unwrap();
    let results = index.search(&q, 100, None).unwrap();
    let ids = index.node_ids_of(&results).unwrap();
    let elsewhere = ids.iter().zip(results.iter()).find(|(_, r)| r.shard_id != orphan_shard).map(|(id, _)| *id).expect("a document in another shard");
    index.delete_by_node_id(elsewhere).unwrap();
    index.commit_tagged(3).unwrap();
    let at_3 = snap(&index);
    assert!(!at_3.iter().any(|(id, _)| *id == 102), "the cut document is gone for good");
    assert!(!at_3.iter().any(|(id, _)| *id == elsewhere), "the delete of the new 3 holds");
    let read = ShardedHandle::open_read_only_at(&path, 3).unwrap();
    assert_eq!(snap(&read), at_3, "open_read_only_at(3) reads the new 3, not the orphan");
    index.revert_to(2).unwrap();
    assert_eq!(snap(&index), at_2, "revert_to(2) after the new 3");
}

/// **A tagged commit that fails, then the caller brings the index back before closing** (lucivy 4.6, rag3weaver's
/// `flush_blob_store`): failed before the shards commit (`tagged::before_commit`), `discard_uncommitted` then
/// `revert_to`; failed after (`tagged::before_root`), `revert_to` alone. Either way, closed and reopened, the failed
/// document is gone and the generation answers bit for bit.
#[test]
fn a_failed_tagged_commit_is_brought_back_before_the_close() {
    let _scenario = fail::FailScenario::setup();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 4
    })).unwrap();
    let snap = |index: &ShardedHandle| -> Vec<(u64, u32)> {
        let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "common" })).unwrap();
        let results = index.search(&q, 100, None).unwrap();
        let mut r: Vec<(u64, u32)> = index.node_ids_of(&results).unwrap().into_iter().zip(results.iter().map(|r| r.score.to_bits())).collect();
        r.sort();
        r
    };
    for door in ["tagged::before_commit", "tagged::before_root"] {
        let dir = common::scratch("failed-tagged");
        let path = dir.path().to_str().unwrap().to_string();
        let index = ShardedHandle::create(&path, &config).unwrap();
        for i in 0..8u64 {
            index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha {i}") })).unwrap();
        }
        index.commit_tagged(1).unwrap();
        let at_1 = snap(&index);
        index.add_document_json(102, &serde_json::json!({ "content": "common gamma failed" })).unwrap();
        fail::cfg(door, "return").unwrap();
        assert!(index.commit_tagged(2).is_err(), "{door}: the injected failure");
        fail::remove(door);
        if door == "tagged::before_commit" {
            assert!(index.revert_to(1).is_err(), "{door}: a revert refuses uncommitted documents");
            index.discard_uncommitted().unwrap();
        }
        index.revert_to(1).unwrap();
        assert_eq!(snap(&index), at_1, "{door}: back at 1, bit for bit");
        index.close().unwrap();
        drop(index);
        let index = ShardedHandle::open(&path).unwrap();
        assert_eq!(index.tagged_generations().unwrap(), (vec![1], 1), "{door}");
        assert_eq!(snap(&index), at_1, "{door}: reopened, the failed document is gone");
        index.add_document_json(103, &serde_json::json!({ "content": "common delta after" })).unwrap();
        index.commit_tagged(2).unwrap();
        let after = snap(&index);
        assert!(after.iter().any(|(id, _)| *id == 103) && !after.iter().any(|(id, _)| *id == 102), "{door}: {after:?}");
    }
}

/// **A close after a tagged commit cut before the root leaves the shard ahead, as a death would** (lucivy 4.6.3,
/// ticket of 30 November 2026). `commit_tagged(2)` fails at `tagged::before_root`: a shard committed generation 2, the
/// root still says 1. The caller closes without `revert_to`. `close` used to commit every shard under the current
/// generation, 1: the shard holding the failed document then said 1, `tagged_generations` saw nothing wrong, and the
/// document stayed served under a generation the caller never validated with it. Now the shard is left as it is,
/// `close` says so, and the reopened index says it until `revert_to(1)` brings it back.
#[test]
fn a_close_after_a_tagged_commit_cut_before_the_root_leaves_the_shard_ahead() {
    let _scenario = fail::FailScenario::setup();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 4
    })).unwrap();
    let snap = |index: &ShardedHandle| -> Vec<u64> {
        let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "common" })).unwrap();
        let results = index.search(&q, 100, None).unwrap();
        let mut ids = index.node_ids_of(&results).unwrap();
        ids.sort();
        ids
    };
    let dir = common::scratch("close-after-cut");
    let path = dir.path().to_str().unwrap().to_string();
    let index = ShardedHandle::create(&path, &config).unwrap();
    for i in 0..8u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha {i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    let at_1 = snap(&index);
    index.add_document_json(102, &serde_json::json!({ "content": "common gamma failed" })).unwrap();
    fail::cfg("tagged::before_root", "return").unwrap();
    assert!(index.commit_tagged(2).is_err(), "the injected failure");
    fail::remove("tagged::before_root");
    let closed = index.close();
    drop(index);
    let index = ShardedHandle::open(&path).unwrap();
    assert!(index.tagged_generations().is_err(),
        "reopened after the close, a shard is still seen ahead of the root (close said {closed:?})");
    assert!(closed.is_err(), "close says it left a shard ahead of the root");
    index.revert_to(1).unwrap();
    assert_eq!(snap(&index), at_1, "back at 1: the failed document is gone");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1], 1));
}

/// **A revert while a reader of the same handle reloads leaves the dictionary of the reverted meta** (24 December
/// 2026, review of `8d635a9`, D4b). `revert_to` writes `meta.json` and reloads the dictionary; a reader of the same
/// shard that read the meta of before and opens its dictionary afterwards must not put it back. The door
/// `Index::load_metas#before_dictionary` holds the reader after its read while the revert runs.
#[test]
fn a_revert_while_a_reader_of_the_same_handle_reloads_leaves_the_dictionary_of_the_reverted_meta() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};

    const READER_THREAD: &str = "shard-reader-held-at-the-door";
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("revert-while-reloading");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap();
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "aldertwine near the old well" })).unwrap();
    index.commit_tagged(1).unwrap();
    index.add_document_json(2, &serde_json::json!({ "content": "fennelroost above the barn" })).unwrap();
    index.commit_tagged(2).unwrap();
    let shard = index.shard(0).unwrap();
    shard.index.dictionary_fold().wait_settled();
    let nodes = |word: &str| -> Vec<u64> {
        let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": word })).unwrap();
        let mut n = index.node_ids_of(&index.search(&q, 100, None).unwrap()).unwrap();
        n.sort();
        n
    };

    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("Index::load_metas#before_dictionary", move || {
        if std::thread::current().name() == Some(READER_THREAD) && !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    std::thread::scope(|s| {
        let reader = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn_scoped(s, || shard.reader.reload()).unwrap();
        reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the reader reached the door");
        let revert = s.spawn(|| index.revert_to(1));
        std::thread::sleep(std::time::Duration::from_millis(300));
        release_tx.send(()).unwrap();
        reader.join().unwrap().unwrap();
        revert.join().unwrap().unwrap();
    });
    fail::remove("Index::load_metas#before_dictionary");

    let bytes = std::fs::read(dir.path().join("shard_0").join("meta.json")).unwrap();
    let on_disk = shard.index.parse_metas(&String::from_utf8(bytes).unwrap()).unwrap().sfx_dictionary.unwrap();
    let held = shard.index.sfx_dictionary().unwrap();
    eprintln!("after the revert: meta.json names {on_disk:?}; the shard holds {:?}, next ids {:?}", held.meta(), held.next_ids());
    assert!(held.same_parts(&on_disk) && held.next_ids() == on_disk.next_ids, "the shard holds the dictionary of the reverted meta");
    assert_eq!(nodes("fennelroost"), Vec::<u64>::new(), "the reverted document is gone");
    index.add_document_json(3, &serde_json::json!({ "content": "gorsequill on the stile" })).unwrap();
    index.commit_tagged(3).unwrap();
    assert_eq!(nodes("gorsequill"), vec![3], "a word written after the revert finds its document only");
    assert_eq!(nodes("aldertwine"), vec![1], "and the word kept finds its own");
    index.close().unwrap();
}

/// Hold, once, the first thread that passes the door `name`, until the returned sender is used.
fn hold_at(name: &'static str) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback(name, move || {
        if !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    (reached_rx, release_tx)
}

/// A channel told, once, when a thread passes the door `name` (which never holds it).
#[allow(dead_code)]
fn signal_at(name: &'static str) -> std::sync::mpsc::Receiver<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = std::sync::Mutex::new(tx);
    let once = AtomicBool::new(false);
    fail::cfg_callback(name, move || {
        if !once.swap(true, Ordering::SeqCst) {
            let _ = tx.lock().unwrap().send(());
        }
    }).unwrap();
    rx
}

/// Ids the live segments of every shard cite in their `.gmap`s and no part of the shard's dictionary holds a text
/// for: words lost, the chunks included, which a `contains` through the whole forms does not see.
fn lost_ids(index: &ShardedHandle) -> usize {
    use ld_lucivy::suffix_fst::gmap::GmapReader;
    let mut lost = 0;
    for i in 0..index.num_shards() {
        let shard = index.shard(i).unwrap();
        shard.reader.reload().unwrap();
        let Some(dictionary) = shard.index.sfx_dictionary() else { continue };
        for segment in shard.reader.searcher().segment_readers() {
            for field in segment.sfx_fields().collect::<Vec<_>>() {
                let Some(file) = segment.sfx_index_file("gmap", field) else { continue };
                let bytes = file.read_bytes().unwrap();
                let texts = dictionary.field(field.field_id()).and_then(|f| f.termtexts_reader());
                for id in GmapReader::open(bytes.as_slice()).unwrap().iter() {
                    if !texts.as_ref().is_some_and(|t| t.text(id).is_some()) {
                        lost += 1;
                    }
                }
            }
        }
    }
    lost
}

fn contains_nodes(index: &ShardedHandle, word: &str) -> Vec<u64> {
    let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": word })).unwrap();
    let mut n = index.node_ids_of(&index.search(&q, 100, None).unwrap()).unwrap();
    n.sort();
    n
}

/// **A search on the same handle while a commit is between its swap of the dictionary and its `meta.json` loses no
/// word** (24 December 2026). Every `ShardedHandle::search` reads `meta.json` for its residency (`residency`,
/// `searchable_segment_metas`, `Index::load_metas`), and so refreshes the dictionary of the shard's `Index` — the
/// one the commit then writes. The door `commit::after_fold_new_texts` holds the commit (a fold already running: the
/// slot is held) while a search runs on the same handle; after the commit and a reopen, the word of the commit is
/// found. Since lucivy 4.6.9 the search first commits the writes added before it and so waits for the held commit: it
/// no longer reads meta.json in the commit's middle, and the witness requires it to end after the commit instead.
#[test]
fn a_search_while_a_commit_is_between_its_swap_and_its_meta_loses_no_word() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("search-during-commit");
    let path = dir.path().to_str().unwrap().to_string();
    // `dictionary_wait: false`: a search waits for no fold (the slot is held here until the commit is done, and the
    // fold of a large commit is held at its door) and reaches its read of meta.json at once.
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 1, "dictionary_wait": false })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "a heron over the marsh" })).unwrap();
    index.commit().unwrap();
    let fold = index.shard(0).unwrap().index.dictionary_fold().clone();
    fold.wait_settled();

    assert!(fold.begin(), "the fold slot is free");
    let (reached, release) = hold_at("commit::after_fold_new_texts");
    // The clock of the two moments, made before the scope its threads borrow it in.
    let start = std::time::Instant::now();
    std::thread::scope(|s| {
        let commit = s.spawn(|| {
            index.add_document_json(2, &serde_json::json!({ "content": "wickerlume by the sluice gate" })).unwrap();
            index.commit()
        });
        reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the commit reached the door");
        // The search runs on its own thread. Since lucivy 4.6.9 a search first commits the writes added before it
        // (`search_views`): it waits for the held commit, and reads meta.json once that commit is done, never in its
        // middle. The commit is let go after two seconds; the search must end after it, with the word of before.
        // The two moments that make the witness worth anything: the search starts while the commit is held, and ends
        // after the commit is let go (a search started late would pass and prove nothing).
        let search = s.spawn(|| {
            let started = start.elapsed();
            let found = contains_nodes(&index, "heron");
            (started, start.elapsed(), found)
        });
        std::thread::sleep(std::time::Duration::from_secs(2));
        let let_go = start.elapsed();
        release.send(()).unwrap();
        commit.join().unwrap().unwrap();
        let (started, ended, during) = search.join().unwrap();
        eprintln!("the search started at {started:?}, the commit was let go at {let_go:?}, the search ended at {ended:?}");
        assert!(started < let_go, "the search started while the commit was held");
        assert!(ended >= let_go, "the search ended after the commit was let go: it waited for it");
        eprintln!("a search during the held commit: {during:?}");
        assert_eq!(during, vec![1], "the search during the held commit ends after it, with the word of before");
    });
    fail::remove("Index::load_metas#after_dictionary");
    fail::remove("commit::after_fold_new_texts");
    fold.finish();
    let here = contains_nodes(&index, "wickerlume");
    index.close().unwrap();
    let reopened = ShardedHandle::open(&path).unwrap();
    let after = contains_nodes(&reopened, "wickerlume");
    eprintln!("the word of the commit: {here:?} on the same handle, {after:?} after a reopen");
    assert_eq!(here, vec![2], "found on the same handle");
    assert_eq!(after, vec![2], "and after a reopen: not lost on disk");
    let lost_chunks = lost_ids(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_chunks}");
    assert_eq!(lost_chunks, 0, "no id, a chunk included, cited without a text");
    reopened.close().unwrap();
}

/// **A search while a large commit folds in the commit itself loses no word** (24 December 2026). Past
/// `LUCIVY_DICT_MAX_PENDING` pending pairs (64; 1 here), the commit folds them on its own thread, between
/// `fold_new_texts` and `save_metas`: the case of a large indexing. The door `fold_once::before_swap` holds that fold
/// after it wrote its generation, while a search runs on the same handle; after the commit and a reopen, the words
/// of every pair are found.
#[test]
fn a_search_while_a_large_commit_folds_in_the_commit_loses_no_word() {
    let _scenario = fail::FailScenario::setup();
    std::env::set_var("LUCIVY_DICT_MAX_PENDING", "1");
    let dir = common::scratch("search-during-commit-fold");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 1, "dictionary_wait": false })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    let fold = index.shard(0).unwrap().index.dictionary_fold().clone();
    // The first pair stays pending (no background fold), so that the second commit has two and folds in the commit.
    assert!(fold.begin(), "the fold slot is free");
    index.add_document_json(1, &serde_json::json!({ "content": "brackenhollow past the mill" })).unwrap();
    index.commit().unwrap();
    fold.finish();

    let (reached, release) = hold_at("fold_once::before_swap");
    // The clock of the two moments, made before the scope its threads borrow it in.
    let start = std::time::Instant::now();
    std::thread::scope(|s| {
        let commit = s.spawn(|| {
            index.add_document_json(2, &serde_json::json!({ "content": "tidewhistle at the harbour mouth" })).unwrap();
            index.commit()
        });
        reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the commit's fold reached the door");
        // As above: the search on its own thread waits for the commit (lucivy 4.6.9), let go after two seconds.
        // The two moments, as above.
        let search = s.spawn(|| {
            let started = start.elapsed();
            let found = contains_nodes(&index, "brackenhollow");
            (started, start.elapsed(), found)
        });
        std::thread::sleep(std::time::Duration::from_secs(2));
        let let_go = start.elapsed();
        release.send(()).unwrap();
        commit.join().unwrap().unwrap();
        let (started, ended, during) = search.join().unwrap();
        eprintln!("the search started at {started:?}, the commit was let go at {let_go:?}, the search ended at {ended:?}");
        assert!(started < let_go, "the search started while the commit's fold was held");
        assert!(ended >= let_go, "the search ended after the commit's fold was let go: it waited for it");
        eprintln!("a search during the commit's fold: {during:?}");
        assert_eq!(during, vec![1], "the search during the commit's fold ends after it, with the word of before");
    });
    fail::remove("Index::load_metas#after_dictionary");
    fail::remove("fold_once::before_swap");
    std::env::remove_var("LUCIVY_DICT_MAX_PENDING");
    let here = (contains_nodes(&index, "brackenhollow"), contains_nodes(&index, "tidewhistle"));
    index.close().unwrap();
    let reopened = ShardedHandle::open(&path).unwrap();
    let after = (contains_nodes(&reopened, "brackenhollow"), contains_nodes(&reopened, "tidewhistle"));
    eprintln!("the words of the two pairs: {here:?} on the same handle, {after:?} after a reopen");
    assert_eq!(here, (vec![1], vec![2]), "found on the same handle");
    assert_eq!(after, (vec![1], vec![2]), "and after a reopen: not lost on disk");
    let lost_chunks = lost_ids(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_chunks}");
    assert_eq!(lost_chunks, 0, "no id, a chunk included, cited without a text");
    reopened.close().unwrap();
}

// The load witness `searches_and_commits_together_for_a_minute_lose_no_word_and_never_freeze` is in
// `test_searches_and_commits_together.rs` since 25 December 2026, in a file the earlier 4.6 lines can take as it is.

/// **A delta applied while a reader of the same handle reloads ends with the dictionary of the delta** (24 December
/// 2026, the same class as a revert). It guards the final state only, and cannot be red: without the meta lock the
/// writer made again after the delta opens the dictionary from the disk, and the reader let go then finds a writer
/// and leaves it alone. The window the lock closes is seen by the next witness.
#[test]
fn a_delta_applied_while_a_reader_of_the_same_handle_reloads_ends_with_the_dictionary_of_the_delta() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};

    const READER_THREAD: &str = "shard-reader-held-during-the-delta";
    let _scenario = fail::FailScenario::setup();
    let scratch = common::scratch("delta-while-reloading");
    let src_dir = scratch.path().join("src").to_str().unwrap().to_string();
    let dst_dir = scratch.path().join("dst").to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap();
    let src = ShardedHandle::create(&src_dir, &config).unwrap();
    src.add_document_json(1, &serde_json::json!({ "content": "a weathervane on the barn" })).unwrap();
    src.commit().unwrap();
    src.close().unwrap();
    drop(src);
    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let p = e.path();
            let t = to.join(e.file_name());
            if p.is_dir() { copy_tree(&p, &t); }
            else if !e.file_name().to_string_lossy().ends_with(".lock") { std::fs::copy(&p, &t).unwrap(); }
        }
    }
    copy_tree(Path::new(&src_dir), Path::new(&dst_dir));
    let client_versions = lucistore::delta_sharded::compute_shard_versions(Path::new(&dst_dir), 1).unwrap();
    let src = ShardedHandle::open(&src_dir).unwrap();
    src.add_document_json(2, &serde_json::json!({ "content": "quernstile in the delta" })).unwrap();
    src.commit().unwrap();
    src.shard(0).unwrap().index.dictionary_fold().wait_settled();
    let blob = src.export_sharded_delta(&src_dir, &client_versions).unwrap();
    src.close().unwrap();
    drop(src);

    let dst = ShardedHandle::open(&dst_dir).unwrap();
    let shard = dst.shard(0).unwrap();
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("Index::load_metas#before_dictionary", move || {
        if std::thread::current().name() == Some(READER_THREAD) && !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    std::thread::scope(|s| {
        let reader = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn_scoped(s, || shard.reader.reload()).unwrap();
        reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the reader reached the door");
        let apply = s.spawn(|| dst.apply_sharded_delta(&dst_dir, &blob));
        std::thread::sleep(std::time::Duration::from_millis(300));
        release_tx.send(()).unwrap();
        reader.join().unwrap().unwrap();
        apply.join().unwrap().unwrap();
    });
    fail::remove("Index::load_metas#before_dictionary");

    let bytes = std::fs::read(Path::new(&dst_dir).join("shard_0").join("meta.json")).unwrap();
    let on_disk = shard.index.parse_metas(&String::from_utf8(bytes).unwrap()).unwrap().sfx_dictionary.unwrap();
    let held = shard.index.sfx_dictionary().unwrap();
    eprintln!("after the delta: meta.json names {on_disk:?}; the shard holds {:?}, next ids {:?}", held.meta(), held.next_ids());
    let found = contains_nodes(&dst, "quernstile");
    eprintln!("the word of the delta: {found:?}");
    assert!(held.same_parts(&on_disk) && held.next_ids() == on_disk.next_ids, "the shard holds the dictionary of the delta");
    assert_eq!(found, vec![2], "and finds the word of the delta");
    dst.close().unwrap();
}

/// Two copies of a one-shard index, and the delta that brings the second one to the first one plus `word` (node 2);
/// the copy opened with `config`. Returns the copy's handle, its directory, the delta.
fn a_copy_and_its_delta(scratch: &std::path::Path, config: &SchemaConfig, word: &str) -> (ShardedHandle, String, Vec<u8>) {
    let src_dir = scratch.join("src").to_str().unwrap().to_string();
    let dst_dir = scratch.join("dst").to_str().unwrap().to_string();
    let src = ShardedHandle::create(&src_dir, config).unwrap();
    src.add_document_json(1, &serde_json::json!({ "content": "a weathervane on the barn" })).unwrap();
    src.commit().unwrap();
    src.close().unwrap();
    drop(src);
    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let p = e.path();
            let t = to.join(e.file_name());
            if p.is_dir() { copy_tree(&p, &t); }
            else if !e.file_name().to_string_lossy().ends_with(".lock") { std::fs::copy(&p, &t).unwrap(); }
        }
    }
    copy_tree(Path::new(&src_dir), Path::new(&dst_dir));
    let client_versions = lucistore::delta_sharded::compute_shard_versions(Path::new(&dst_dir), 1).unwrap();
    let src = ShardedHandle::open(&src_dir).unwrap();
    src.add_document_json(2, &serde_json::json!({ "content": format!("{word} in the delta") })).unwrap();
    src.commit().unwrap();
    src.shard(0).unwrap().index.dictionary_fold().wait_settled();
    let blob = src.export_sharded_delta(&src_dir, &client_versions).unwrap();
    src.close().unwrap();
    drop(src);
    (ShardedHandle::open(&dst_dir).unwrap(), dst_dir, blob)
}

/// **No dictionary older than a delta is held once the delta is applied, even for a moment** (24 December 2026). A
/// shard whose writer is not born yet (`lazy_writer`): a reader of the same shard read the meta of before and is held
/// at `Index::load_metas#before_dictionary` while the delta is applied. Without the meta lock, the delta wrote its
/// files meanwhile, the reader let go put the older dictionary back, and it stayed until the next reload — the reload
/// `apply_sharded_delta` makes, held here at the same door. With it, the delta waits for the reader, and that reload
/// finds the delta's dictionary already in place.
#[test]
fn no_dictionary_older_than_a_delta_is_held_once_the_delta_is_applied() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};

    const READER_THREAD: &str = "shard-reader-held-before-the-delta";
    const APPLY_THREAD: &str = "delta-applier";
    let _scenario = fail::FailScenario::setup();
    let scratch = common::scratch("delta-window");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 1, "lazy_writer": true })).unwrap();
    let (dst, dst_dir, blob) = a_copy_and_its_delta(scratch.path(), &config, "pellucidarn");
    let shard = dst.shard(0).unwrap();

    // One door, two holds: the reader at its first pass, then the applier's own reload at its first pass.
    let (reader_reached_tx, reader_reached) = mpsc::channel::<()>();
    let (reader_release, reader_release_rx) = mpsc::channel::<()>();
    let (apply_reached_tx, apply_reached) = mpsc::channel::<()>();
    let (apply_release, apply_release_rx) = mpsc::channel::<()>();
    let holds = Mutex::new((reader_reached_tx, reader_release_rx, apply_reached_tx, apply_release_rx));
    let (reader_once, apply_once) = (AtomicBool::new(false), AtomicBool::new(false));
    fail::cfg_callback("Index::load_metas#before_dictionary", move || {
        let name = std::thread::current().name().map(str::to_string);
        if name.as_deref() == Some(READER_THREAD) && !reader_once.swap(true, Ordering::SeqCst) {
            let h = holds.lock().unwrap();
            h.0.send(()).unwrap();
            if h.1.recv_timeout(std::time::Duration::from_secs(30)).is_err() { eprintln!("reader door let go: {}", wait_graph()); }
        } else if name.as_deref() == Some(APPLY_THREAD) && !apply_once.swap(true, Ordering::SeqCst) {
            let h = holds.lock().unwrap();
            h.2.send(()).unwrap();
            if h.3.recv_timeout(std::time::Duration::from_secs(30)).is_err() { eprintln!("applier door let go: {}", wait_graph()); }
        }
    }).unwrap();
    let held_in_the_window = std::thread::scope(|s| {
        let reader = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn_scoped(s, || shard.reader.reload()).unwrap();
        reader_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the reader reached the door");
        let apply = std::thread::Builder::new().name(APPLY_THREAD.to_string()).spawn_scoped(s, || dst.apply_sharded_delta(&dst_dir, &blob)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        reader_release.send(()).unwrap();
        reader.join().unwrap().unwrap();
        apply_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the applier's reload reached the door");
        // The window: the delta applied, its reload not made yet.
        let held = shard.index.sfx_dictionary().map(|d| d.meta().clone());
        apply_release.send(()).unwrap();
        apply.join().unwrap().unwrap();
        held
    });
    fail::remove("Index::load_metas#before_dictionary");
    let bytes = std::fs::read(Path::new(&dst_dir).join("shard_0").join("meta.json")).unwrap();
    let on_disk = shard.index.parse_metas(&String::from_utf8(bytes).unwrap()).unwrap().sfx_dictionary.unwrap();
    eprintln!("the delta's meta.json names {on_disk:?}; in the window the shard held {held_in_the_window:?}");
    let held = held_in_the_window.expect("a dictionary");
    assert!(held.generations == on_disk.generations && held.pending_segments == on_disk.pending_segments,
        "no dictionary older than the delta is held once the delta is applied");
    dst.close().unwrap();
}

/// **A search waits for a fold at most its bound, then answers over the pending pairs, the same documents** (24
/// December 2026). A search waits for the fold of the last commit (`wait_dictionary_folds`) so that it walks settled
/// generations; a fold that never ends — the slot held here — made it wait without end. With `LUCIVY_DICT_WAIT_MS=300`
/// it answers within its bound, walking the pending pairs, and its documents are the same as after the fold. The words
/// searched are only in a pending pair.
#[test]
fn a_search_waits_for_a_fold_at_most_its_bound_then_answers_the_same_documents() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("search-fold-bound");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "a heron by the weir" })).unwrap();
    index.commit().unwrap();
    let fold = index.shard(0).unwrap().index.dictionary_fold().clone();
    fold.wait_settled();
    // The slot held: the pair of the next commit stays pending, and no fold ends.
    assert!(fold.begin(), "the fold slot is free");
    index.add_document_json(2, &serde_json::json!({ "content": "thimblecress beside the millrace" })).unwrap();
    index.add_document_json(3, &serde_json::json!({ "content": "thimblecress again under the bridge" })).unwrap();
    index.commit().unwrap();
    std::env::set_var("LUCIVY_DICT_WAIT_MS", "300");
    let (answer_tx, answer_rx) = std::sync::mpsc::channel();
    let started = std::time::Instant::now();
    let answered = std::thread::scope(|s| {
        s.spawn(|| { let _ = answer_tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| contains_nodes(&index, "thimblecress")))); });
        let answered = answer_rx.recv_timeout(std::time::Duration::from_secs(10));
        // Whatever came, the slot goes, so that a search still waiting ends.
        fold.finish();
        answered
    });
    std::env::remove_var("LUCIVY_DICT_WAIT_MS");
    let waited = started.elapsed();
    eprintln!("the search, the fold never ending: {:?} after {waited:?}", answered.as_ref().map(|r| r.as_ref().ok()));
    let before = answered.expect("the search answers within its bound instead of waiting without end")
        .expect("and answers, without an error");
    // The fold played: a commit with a new pair folds every pending one.
    index.add_document_json(4, &serde_json::json!({ "content": "a kettle on the range" })).unwrap();
    index.commit().unwrap();
    fold.wait_settled();
    let after = contains_nodes(&index, "thimblecress");
    eprintln!("the same search after the fold: {after:?}");
    assert_eq!(before, vec![2, 3], "past its bound, the search finds the documents of the pending pair");
    assert_eq!(before, after, "the same documents as after the fold");
    index.close().unwrap();
}

/// **A search result is read in the view it was found in, even when the reader reloads inside the call that reads
/// it** (24 December 2026, ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`). The door
/// `ShardedHandle::before_resolving_results` opens at the start of every resolution; there, once, every segment of
/// the index is merged into one (`compact`, which reloads the reader), as a commit or another search's reload would
/// between a search and its reads. Before the fix, a result read in the view of the moment panicked on its segment
/// number or named another document, at every run; after, every resolution reads the documents it found, with their
/// highlights.
#[test]
fn a_result_is_read_in_its_own_view_when_the_reader_reloads_at_the_door() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use views::{Layout, Resolver};
    const DOOR: &str = "ShardedHandle::before_resolving_results";
    let _scenario = fail::FailScenario::setup();

    let at_the_door = |layout: Layout, resolver: Resolver| -> Result<(), String> {
        let dir = common::scratch("result-view-door");
        let (index, query, expected) = views::build(dir.path().to_str().unwrap(), layout);
        let index = Arc::new(index);
        let arm = || {
            let index = Arc::clone(&index);
            let once = AtomicBool::new(false);
            fail::cfg_callback(DOOR, move || {
                if !once.swap(true, Ordering::SeqCst) {
                    index.compact(1_000_000).expect("the merge at the door");
                }
            })
            .unwrap();
        };
        let outcome = views::judge(&expected, || match resolver {
            Resolver::SearchWithDocs => {
                arm();
                let hits = index.search_with_docs(&query, 100)?;
                hits.iter()
                    .map(|h| match h.highlights.get("content") {
                        Some(spans) if !spans.is_empty() => Ok(views::stored_text(&index, &h.doc)),
                        _ => Err(format!("no highlight for {:?}", views::stored_text(&index, &h.doc))),
                    })
                    .collect()
            }
            _ => {
                let results = index.search(&query, 100, None)?;
                arm();
                views::resolve(&index, resolver, &results)
            }
        });
        // The callback holds a clone of the index: removed before the close.
        fail::remove(DOOR);
        index.close().unwrap();
        outcome
    };

    let mut wrong = Vec::new();
    for layout in [Layout::Spread, Layout::Shifted] {
        for resolver in [Resolver::NodeIds, Resolver::FetchDocs, Resolver::SearchWithDocs] {
            let outcome = at_the_door(layout, resolver);
            eprintln!("{layout:?} / {resolver:?}: {}", outcome.as_ref().err().map(String::as_str).unwrap_or("right"));
            if let Err(e) = outcome {
                wrong.push(format!("{layout:?} / {resolver:?}: {e}"));
            }
        }
    }
    assert!(wrong.is_empty(), "every result is read in the view it was found in:\n{}", wrong.join("\n"));
}

/// The door between the preparation of a search and its run on the shards.
const BETWEEN_PREPARING_AND_RUNNING: &str = "ShardedHandle::between_preparing_and_running_a_search";

/// One search of `layout`'s query with the door between its preparation and its run armed: with `merge`, every segment
/// is merged into one there, once (`compact`, on a thread of its own as a writer would, which reloads the reader);
/// without, the door is only passed. Says whether the door was passed, what the search found (sorted node ids) or
/// the error it gave, the node ids expected, and whether the shard's segments after the search differ from those of the
/// view the search began in (a merge at the door did happen: without it the witness proves nothing).
fn search_with_the_door_between_preparing_and_running(
    layout: views::Layout,
    merge: bool,
) -> (bool, Result<Vec<u64>, String>, Vec<u64>, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let dir = common::scratch("prepared-and-run");
    let (index, query, expected) = views::build(dir.path().to_str().unwrap(), layout);
    let segment_ids = |index: &lucivy_core::sharded_handle::ShardedHandle| -> Vec<ld_lucivy::index::SegmentId> {
        let mut ids: Vec<_> =
            index.shard(0).unwrap().reader.searcher().segment_readers().iter().map(|s| s.segment_id()).collect();
        ids.sort();
        ids
    };
    let segments_before = segment_ids(&index);
    let index = Arc::new(index);
    let passed = Arc::new(AtomicBool::new(false));
    {
        let (index, passed) = (Arc::clone(&index), Arc::clone(&passed));
        fail::cfg_callback(BETWEEN_PREPARING_AND_RUNNING, move || {
            if passed.swap(true, Ordering::SeqCst) || !merge {
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let index = Arc::clone(&index);
            std::thread::spawn(move || {
                let _ = tx.send(index.compact(1_000_000));
            });
            match rx.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(merged) => {
                    merged.expect("the merge at the door");
                }
                Err(_) => panic!("the merge at the door did not end within 60 s; {}", wait_graph()),
            }
        })
        .unwrap();
    }
    let found = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Vec<u64>, String> {
        let results = index.search(&query, 100, None)?;
        index.node_ids_of(&results)
    })) {
        Err(panic) => Err(format!("panicked: {}", views::panic_message(panic))),
        Ok(Err(e)) => Err(format!("error: {e}")),
        Ok(Ok(mut ids)) => {
            ids.sort();
            Ok(ids)
        }
    };
    // The callback holds a clone of the index: removed before the close.
    fail::remove(BETWEEN_PREPARING_AND_RUNNING);
    let segments_after = segment_ids(&*index);
    if merge {
        eprintln!(
            "{layout:?}: segments {segments_before:?} before the search, {segments_after:?} after the merge at the door"
        );
    }
    index.close().unwrap();
    (passed.load(Ordering::SeqCst), found, expected, segments_after != segments_before)
}

/// **A search is run in the view it was prepared in, even when a merge reloads the reader between the two** (25
/// December 2026, ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`, the section on the
/// preparation). The preparation of a search caches its prescan per segment; the run then took the shard's view of the
/// moment. The door `ShardedHandle::between_preparing_and_running_a_search` opens after the weight is compiled and
/// before the shards run it; there, once, every segment is merged into one, which replaces them by a segment the
/// preparation never saw. Before the fix, the run found nothing in it and the search answered fewer documents, or none,
/// without an error, at every run; after, every document the index held when the search began.
#[test]
fn a_search_is_run_in_the_view_it_was_prepared_in_when_a_merge_reloads_the_reader_at_the_door() {
    use views::Layout;
    let _scenario = fail::FailScenario::setup();
    let mut wrong = Vec::new();
    for layout in [Layout::Spread, Layout::Shifted] {
        let (passed, found, expected, merged) = search_with_the_door_between_preparing_and_running(layout, true);
        eprintln!("{layout:?}, a merge at the door: found {found:?}, expected {expected:?}");
        assert!(passed, "{layout:?}: the search passes the door between its preparation and its run");
        assert!(merged, "{layout:?}: the merge at the door replaced the segments of the view the search began in");
        match found {
            Ok(ids) if ids == expected => {}
            Ok(ids) => wrong.push(format!("{layout:?}: found {ids:?} without an error, expected {expected:?}")),
            Err(e) => wrong.push(format!("{layout:?}: {e}, expected {expected:?}")),
        }
    }
    assert!(wrong.is_empty(), "a search finds every document of the view it was prepared in:\n{}", wrong.join("\n"));
}

/// **The contrary: with nothing done at the door, the same searches find every document** (25 December 2026), so that
/// the witness above is red because of the merge at the door, never by chance, and its door is on the path of a search.
#[test]
fn a_search_finds_every_document_when_nothing_happens_between_its_preparation_and_its_run() {
    use views::Layout;
    let _scenario = fail::FailScenario::setup();
    for layout in [Layout::Spread, Layout::Shifted] {
        let (passed, found, expected, merged) = search_with_the_door_between_preparing_and_running(layout, false);
        assert!(passed, "{layout:?}: the search passes the door between its preparation and its run");
        assert!(!merged, "{layout:?}: nothing at the door, the segments are those of the view the search began in");
        assert_eq!(found, Ok(expected), "{layout:?}: nothing at the door, every document found");
    }
}

/// **A search says the commit it could not make** (28 December 2026). A search takes its views once, at its start, and
/// first commits every shard that holds writes not yet committed, so that its views hold every document added before
/// it (`search_views`, and the `flush` node of the search DAG). Both dropped the answer of that commit: a commit
/// refused there (`save_metas`) left the search to run on the view of before, without the document just added, and
/// say nothing. The search now answers the refusal, naming the shard; the next search, the door closed, finds the
/// document.
#[test]
fn a_search_whose_commit_of_the_writes_before_it_is_refused_says_so() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("search-commit-refused");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }],
        "shards": 1
    }))
    .unwrap();
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "a gannet above the breakwater" })).unwrap();
    index.commit().unwrap();
    index.add_document_json(2, &serde_json::json!({ "content": "a kittiwake above the breakwater" })).unwrap();

    let q: lucivy_core::query::QueryConfig =
        serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "kittiwake" })).unwrap();
    // Every `save_metas` refused while this search runs, not the first one only: a merge or a commit another witness
    // left running could take a single refusal before the search's commit.
    fail::cfg("save_metas", "return(refused_by_the_test)").unwrap();
    let refused = index.search(&q, 10, None);
    fail::remove("save_metas");
    match &refused {
        Err(e) => assert!(e.contains("shard_0"), "the refusal names the shard: {e}"),
        Ok(results) => panic!(
            "the search ran without the document added before it, and said nothing: {} result(s)",
            results.len()
        ),
    }
    assert_eq!(contains_nodes(&index, "kittiwake"), vec![2], "the next search, the door closed, finds the document");
}

/// **An update replayed after a refused tagged commit commits** (27 December 2026). A process makes a tagged index of
/// one shard, commits generation 1 with a document, and dies (no `close`). The caller opens it, updates the document
/// (deleted, then added again under the same node id), and the tagged commit of the update is refused at `save_metas`
/// after its preparation: the shard's commit had already written the delete file of the committed segment, which no
/// meta names. The caller brings the index back as it does after a failed tagged commit (`discard_uncommitted`, then
/// `revert_to`), lets the handle go (its drop closes it), reopens the index, and replays the same update.
///
/// A shard's writer starts its opstamps at the `opstamp` of its `meta.json`, while the writer that made a commit goes
/// on one above it, and a `close` commits once more. The refused commit is in the way of the replay when the writer
/// that made it started from a `meta.json` that is the one of generation 1, as after a death: the update and its
/// replay then take the same opstamps, the replayed delete the same file name. The replayed commit used to fail on
/// `FileAlreadyExists("<segment>.<opstamp>.del")`, and the index took no delete in that segment any more.
fn an_update_replayed_after_a_refused_tagged_commit_commits(test: &str, path: &Path, open: impl Fn(&Path, bool) -> ShardedHandle) {
    let _scenario = fail::FailScenario::setup();
    if std::env::var("LUCIVY_TEST_REPLAY_CHILD").is_ok() {
        let index = open(path, true);
        index.add_document_json(7, &serde_json::json!({ "content": "hazelwick beside the tin kettle" })).unwrap();
        index.commit_tagged(1).unwrap();
        index.wait_dictionary_folds();
        // A death: no destructor, no `close`.
        std::process::abort();
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads", "1"])
        .env("LUCIVY_TEST_REPLAY_CHILD", "1")
        .status().unwrap();
    assert!(!child.success(), "the child dies after its commit of generation 1");

    let index = open(path, false);
    assert_eq!(contains_nodes(&index, "hazelwick"), vec![7], "opened after the death: generation 1");
    let update = |index: &ShardedHandle| {
        index.delete_by_node_id(7).unwrap();
        index.add_document_json(7, &serde_json::json!({ "content": "thornquill beside the tin kettle" })).unwrap();
    };
    update(&index);
    // No fold writes its meta.json while the door is armed: the door is the commit's.
    index.wait_dictionary_folds();
    fail::cfg("save_metas", "1*return(refused_by_the_test)").unwrap();
    let refused = index.commit_tagged(2);
    fail::remove("save_metas");
    assert!(refused.is_err(), "the door refuses the tagged commit of the update");
    index.discard_uncommitted().unwrap();
    index.revert_to(1).unwrap();
    assert_eq!(contains_nodes(&index, "hazelwick"), vec![7], "brought back: the first text is the one found");

    // Let go, then reopened: the replay is made by a writer of the reopened index. The drop closes the handle, and
    // its commit takes the opstamp the rollback brought back, the one of meta.json: the reopened writer starts there.
    drop(index);
    let index = open(path, false);
    assert_eq!(contains_nodes(&index, "hazelwick"), vec![7], "reopened: the first text is the one found");
    update(&index);
    let replayed = index.commit_tagged(2);
    assert!(replayed.is_ok(), "the replayed update commits: {:?}", replayed.err());
    assert_eq!(contains_nodes(&index, "thornquill"), vec![7], "the new text is found once");
    assert!(contains_nodes(&index, "hazelwick").is_empty(), "the old text is gone");
}

fn one_shard_config() -> SchemaConfig {
    serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap()
}

/// The child and the parent share the index directory: a fresh one of the parent's (`common::scratch`), kept past this
/// call — the guard is not dropped — and removed by the test at its end.
fn replay_scratch(label: &str) -> std::path::PathBuf {
    let dir = common::scratch(label);
    let path = dir.path().to_path_buf();
    std::mem::forget(dir);
    path
}

/// The child's path: the parent's, whose process id it does not have. One variable per test, set before the child is
/// spawned: the child inherits it.
fn replay_path(label: &str) -> std::path::PathBuf {
    let var = format!("LUCIVY_TEST_REPLAY_PATH_{}", label.replace('-', "_").to_uppercase());
    match std::env::var(&var) {
        Ok(path) => std::path::PathBuf::from(path),
        Err(_) => {
            let path = replay_scratch(label);
            std::env::set_var(&var, &path);
            path
        }
    }
}

#[test]
fn an_update_replayed_after_a_refused_tagged_commit_commits_in_files() {
    const TEST: &str = "an_update_replayed_after_a_refused_tagged_commit_commits_in_files";
    let path = replay_path("replayed-update-files");
    an_update_replayed_after_a_refused_tagged_commit_commits(TEST, &path, |path, create| {
        let path = path.to_str().unwrap();
        if create { ShardedHandle::create(path, &one_shard_config()).unwrap() } else { ShardedHandle::open(path).unwrap() }
    });
    let _ = std::fs::remove_dir_all(&path);
}

/// A blob store in a directory, one file per blob: it outlives the process that wrote it, as a database would.
struct DirBlobStore(std::path::PathBuf);

impl DirBlobStore {
    fn file(&self, index_name: &str, file_name: &str) -> std::path::PathBuf {
        self.0.join(index_name.replace('/', "%2F")).join(file_name.replace('/', "%2F"))
    }
}

impl lucivy_core::blob_store::BlobStore for DirBlobStore {
    fn load(&self, index_name: &str, file_name: &str) -> std::io::Result<Vec<u8>> {
        std::fs::read(self.file(index_name, file_name))
    }
    fn save(&self, index_name: &str, file_name: &str, data: &[u8]) -> std::io::Result<()> {
        let file = self.file(index_name, file_name);
        std::fs::create_dir_all(file.parent().unwrap())?;
        std::fs::write(file, data)
    }
    fn delete(&self, index_name: &str, file_name: &str) -> std::io::Result<()> {
        match std::fs::remove_file(self.file(index_name, file_name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
    fn exists(&self, index_name: &str, file_name: &str) -> std::io::Result<bool> {
        Ok(self.file(index_name, file_name).exists())
    }
    fn list(&self, index_name: &str) -> std::io::Result<Vec<String>> {
        let dir = self.0.join(index_name.replace('/', "%2F"));
        let Ok(entries) = std::fs::read_dir(&dir) else { return Ok(Vec::new()) };
        let mut names = Vec::new();
        for entry in entries {
            names.push(entry?.file_name().to_string_lossy().replace("%2F", "/"));
        }
        Ok(names)
    }
}

#[test]
fn an_update_replayed_after_a_refused_tagged_commit_commits_in_blobs() {
    use lucivy_core::sharded_handle::BlobShardStorage;
    const TEST: &str = "an_update_replayed_after_a_refused_tagged_commit_commits_in_blobs";
    let path = replay_path("replayed-update-blobs");
    an_update_replayed_after_a_refused_tagged_commit_commits(TEST, &path, |path, create| {
        let store = std::sync::Arc::new(DirBlobStore(path.join("store")));
        let storage = Box::new(BlobShardStorage::new(store, "replayed_update", path.join("cache")));
        if create {
            ShardedHandle::create_with_storage(storage, &one_shard_config()).unwrap()
        } else {
            ShardedHandle::open_with_storage(storage).unwrap()
        }
    });
    let _ = std::fs::remove_dir_all(&path);
}

/// The delete file the next delete in the single segment of a shard whose meta is `meta` will write, for a writer started
/// from the disk that deletes, adds, then commits. Its opstamps start at the `opstamp` of the shard's `meta.json`
/// (`IndexWriter::new`): the delete takes it, the add the next one, the shard's commit the one after; the commit's
/// `purge_deletes` writes the delete file of the segment under the commit's opstamp, `<segment>.<opstamp>.del`.
fn next_delete_file(meta: &ld_lucivy::index::IndexMeta) -> std::path::PathBuf {
    assert_eq!(meta.segments.len(), 1, "one committed segment in the shard");
    std::path::PathBuf::from(format!("{}.{}.del", meta.segments[0].id().uuid_string(), meta.opstamp + 2))
}

/// **An index left with an orphan delete file by a former version takes its first delete, without a rebuild**
/// (27 December 2026). Before the fix, a commit refused after its preparation left `<segment>.<opstamp>.del` in a shard,
/// which no meta names, and the next delete in that segment at the same opstamp failed on `FileAlreadyExists`, at every
/// commit. A process makes that state without the former version: a tagged index of one shard, generation 1 committed
/// with a document, then a file written through the shard's directory at the exact name the next delete in its segment
/// will write, and it dies. Its bytes are not a delete file: nothing reads them.
///
/// The index opened takes the update: the tagged commit answers Ok, the new text is found once and the old one never,
/// and nothing was rebuilt: the shard's committed segment is the same, its document deleted by a delete file of the
/// orphan's name, the new document in a segment of its own.
fn an_index_left_with_an_orphan_delete_file_takes_its_first_delete(test: &str, path: &Path, open: impl Fn(&Path, bool) -> ShardedHandle) {
    use ld_lucivy::directory::{Directory, TerminatingWrite};
    use ld_lucivy::index::SegmentComponent;
    use std::io::Write;
    let _scenario = fail::FailScenario::setup();
    if std::env::var("LUCIVY_TEST_REPLAY_CHILD").is_ok() {
        let index = open(path, true);
        index.add_document_json(12, &serde_json::json!({ "content": "saltmarrow under the copper ladle" })).unwrap();
        // A second document that stays: a segment whose every document is deleted leaves the searchable ones, and the
        // segment kept would then not be seen.
        index.add_document_json(13, &serde_json::json!({ "content": "brindleworth beside the copper ladle" })).unwrap();
        index.commit_tagged(1).unwrap();
        index.wait_dictionary_folds();
        // What the former version left after a refused commit: a file no meta names, in the shard's managed
        // directory, where the next delete of the segment writes.
        let shard = &index.shard(0).unwrap().index;
        let orphan = next_delete_file(&shard.load_metas().unwrap());
        let mut file = shard.directory().open_write(&orphan).unwrap();
        file.write_all(b"not a delete file").unwrap();
        file.terminate().unwrap();
        // A death: no destructor, no `close`.
        std::process::abort();
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads", "1"])
        .env("LUCIVY_TEST_REPLAY_CHILD", "1")
        .status().unwrap();
    assert!(!child.success(), "the child dies after its commit of generation 1 and the orphan");

    let index = open(path, false);
    assert_eq!(contains_nodes(&index, "saltmarrow"), vec![12], "opened after the death: generation 1");
    let shard = &index.shard(0).unwrap().index;
    let orphan = next_delete_file(&shard.load_metas().unwrap());
    assert!(shard.directory().exists(&orphan).unwrap(), "the orphan delete file is there when the delete comes");
    let planted = shard.directory().atomic_read(&orphan).unwrap();
    let segment_id = shard.searchable_segment_metas().unwrap()[0].id();

    index.delete_by_node_id(12).unwrap();
    index.add_document_json(12, &serde_json::json!({ "content": "fennickle under the copper ladle" })).unwrap();
    let committed = index.commit_tagged(2);
    assert!(committed.is_ok(), "the first commit with a delete commits: {:?}", committed.err());
    assert_eq!(contains_nodes(&index, "fennickle"), vec![12], "the new text is found once");
    assert!(contains_nodes(&index, "saltmarrow").is_empty(), "the old text is gone");

    let after = shard.searchable_segment_metas().unwrap();
    assert_eq!(after.len(), 2, "no rebuild: the committed segment and the one of the new document");
    let kept = after.iter().find(|s| s.id() == segment_id).expect("the committed segment is still the same");
    assert_eq!((kept.max_doc(), kept.num_deleted_docs()), (2, 1), "its document is deleted in place, not reindexed");
    assert_eq!(contains_nodes(&index, "brindleworth"), vec![13], "the document that stays is still found");
    assert_eq!(kept.relative_path(SegmentComponent::Delete), orphan, "its delete file has the orphan's name: the orphan was in its way");
    assert_ne!(shard.directory().atomic_read(&orphan).unwrap(), planted, "the file of that name is the commit's own now");
}

#[test]
fn an_index_left_with_an_orphan_delete_file_takes_its_first_delete_in_files() {
    const TEST: &str = "an_index_left_with_an_orphan_delete_file_takes_its_first_delete_in_files";
    let path = replay_path("orphan-delete-files");
    an_index_left_with_an_orphan_delete_file_takes_its_first_delete(TEST, &path, |path, create| {
        let path = path.to_str().unwrap();
        if create { ShardedHandle::create(path, &one_shard_config()).unwrap() } else { ShardedHandle::open(path).unwrap() }
    });
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn an_index_left_with_an_orphan_delete_file_takes_its_first_delete_in_blobs() {
    use lucivy_core::sharded_handle::BlobShardStorage;
    const TEST: &str = "an_index_left_with_an_orphan_delete_file_takes_its_first_delete_in_blobs";
    let path = replay_path("orphan-delete-blobs");
    an_index_left_with_an_orphan_delete_file_takes_its_first_delete(TEST, &path, |path, create| {
        let store = std::sync::Arc::new(DirBlobStore(path.join("store")));
        let storage = Box::new(BlobShardStorage::new(store, "orphan_delete", path.join("cache")));
        if create {
            ShardedHandle::create_with_storage(storage, &one_shard_config()).unwrap()
        } else {
            ShardedHandle::open_with_storage(storage).unwrap()
        }
    });
    let _ = std::fs::remove_dir_all(&path);
}
