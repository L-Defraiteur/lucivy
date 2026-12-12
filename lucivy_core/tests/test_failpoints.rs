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
