//! **The engine's test doors, through `lucivy_core`** (feature `failpoints`, run by hand:
//! `cargo test -p lucivy-core --features failpoints --test test_failpoints`).
#![cfg(feature = "failpoints")]

mod common;

use lucivy_core::maintenance::MaintenanceRequest;
use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;
use std::path::Path;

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
            release_rx.lock().unwrap().recv().unwrap();
        }
    }).unwrap();
    std::thread::scope(|s| {
        let reader = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn_scoped(s, || shard.reader.reload()).unwrap();
        reached_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the reader reached the door");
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
            release_rx.lock().unwrap().recv().unwrap();
        }
    }).unwrap();
    (reached_rx, release_tx)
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
/// found.
#[test]
fn a_search_while_a_commit_is_between_its_swap_and_its_meta_loses_no_word() {
    let _scenario = fail::FailScenario::setup();
    let dir = common::scratch("search-during-commit");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "a heron over the marsh" })).unwrap();
    index.commit().unwrap();
    let fold = index.shard(0).unwrap().index.dictionary_fold().clone();
    fold.wait_settled();

    assert!(fold.begin(), "the fold slot is free");
    let (reached, release) = hold_at("commit::after_fold_new_texts");
    std::thread::scope(|s| {
        let commit = s.spawn(|| {
            index.add_document_json(2, &serde_json::json!({ "content": "wickerlume by the sluice gate" })).unwrap();
            index.commit()
        });
        reached.recv_timeout(std::time::Duration::from_secs(30)).expect("the commit reached the door");
        let during = contains_nodes(&index, "heron");
        eprintln!("a search during the held commit: {during:?}");
        release.send(()).unwrap();
        commit.join().unwrap().unwrap();
    });
    fail::remove("commit::after_fold_new_texts");
    fold.finish();
    let here = contains_nodes(&index, "wickerlume");
    index.close().unwrap();
    let reopened = ShardedHandle::open(&path).unwrap();
    let after = contains_nodes(&reopened, "wickerlume");
    eprintln!("the word of the commit: {here:?} on the same handle, {after:?} after a reopen");
    assert_eq!(here, vec![2], "found on the same handle");
    assert_eq!(after, vec![2], "and after a reopen: not lost on disk");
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
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 1 })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    let fold = index.shard(0).unwrap().index.dictionary_fold().clone();
    // The first pair stays pending (no background fold), so that the second commit has two and folds in the commit.
    assert!(fold.begin(), "the fold slot is free");
    index.add_document_json(1, &serde_json::json!({ "content": "brackenhollow past the mill" })).unwrap();
    index.commit().unwrap();
    fold.finish();

    let (reached, release) = hold_at("fold_once::before_swap");
    std::thread::scope(|s| {
        let commit = s.spawn(|| {
            index.add_document_json(2, &serde_json::json!({ "content": "tidewhistle at the harbour mouth" })).unwrap();
            index.commit()
        });
        reached.recv_timeout(std::time::Duration::from_secs(30)).expect("the commit's fold reached the door");
        let during = contains_nodes(&index, "brackenhollow");
        eprintln!("a search during the commit's fold: {during:?}");
        release.send(()).unwrap();
        commit.join().unwrap().unwrap();
    });
    fail::remove("fold_once::before_swap");
    std::env::remove_var("LUCIVY_DICT_MAX_PENDING");
    let here = (contains_nodes(&index, "brackenhollow"), contains_nodes(&index, "tidewhistle"));
    index.close().unwrap();
    let reopened = ShardedHandle::open(&path).unwrap();
    let after = (contains_nodes(&reopened, "brackenhollow"), contains_nodes(&reopened, "tidewhistle"));
    eprintln!("the words of the two pairs: {here:?} on the same handle, {after:?} after a reopen");
    assert_eq!(here, (vec![1], vec![2]), "found on the same handle");
    assert_eq!(after, (vec![1], vec![2]), "and after a reopen: not lost on disk");
    reopened.close().unwrap();
}
