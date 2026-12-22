//! **A visible commit, and the durable point it leaves intact** (lucivy 4.7.0, 22 December 2026). A tagged index
//! (`commit_tagged(g)`) is durable at its tagged commits only. Between them, `commit_visible()` makes what was added
//! searchable (segments written, dictionary folded, readers reloaded) without syncing anything to the disk and without a
//! new generation: the next `commit_tagged` makes it durable. A power cut between the two may lose what was not synced:
//! the index must then open intact at the last durable generation.
//!
//! The power cut is simulated where it hurts: the files a visible commit writes without a sync are lost, `meta.json`
//! among them (it names the segments of the visible commit). Before 4.7.0, an index whose `meta.json` is lost or torn
//! does not open at all.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

fn config(shards: usize) -> SchemaConfig {
    serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": shards })).unwrap()
}

/// The ids found for `word`, sorted.
fn found(index: &ShardedHandle, word: &str) -> Vec<u64> {
    let q = QueryConfig { query_type: "contains".into(), field: Some("content".into()), value: Some(word.into()), ..Default::default() };
    let mut ids = index.node_ids_of(&index.search(&q, 10_000, None).unwrap()).unwrap();
    ids.sort_unstable();
    ids
}

/// An invented log of lighthouses: `first` documents of the durable generation, then the visible ones.
fn add(index: &ShardedHandle, ids: std::ops::Range<u64>, word: &str) {
    for i in ids {
        index.add_document_json(i, &serde_json::json!({ "content": format!("lantern {word} beacon{i} tide") })).unwrap();
    }
}

#[test]
fn a_visible_commit_is_searchable_without_a_new_generation() {
    let scratch = common::scratch("lucivy_commit_visible_searchable");
    let index = ShardedHandle::create(scratch.path().to_str().unwrap(), &config(2)).unwrap();
    add(&index, 0..40, "durable");
    index.commit_tagged(1).unwrap();
    add(&index, 40..60, "visible");
    index.commit_visible().unwrap();
    assert_eq!(found(&index, "visible"), (40..60).collect::<Vec<_>>(), "what a visible commit adds is found");
    assert_eq!(found(&index, "durable"), (0..40).collect::<Vec<_>>(), "what was durable is still found");
    let (kept, current) = index.tagged_generations().unwrap();
    assert_eq!(current, 1, "a visible commit tags no new generation: kept {kept:?}, current {current}");
    // The next tagged commit makes it durable, and a reopening finds it.
    index.commit_tagged(2).unwrap();
    index.close().unwrap();
    let index = ShardedHandle::open(scratch.path().to_str().unwrap()).unwrap();
    assert_eq!(found(&index, "visible"), (40..60).collect::<Vec<_>>(), "durable after the next tagged commit");
}

/// The files of every shard whose `meta.json` a visible commit rewrote, lost by a power cut: `meta.json` is gone or
/// torn. The index opens at the last durable generation, with exactly its documents, and says so.
#[test]
fn after_a_power_cut_the_last_durable_generation_opens_intact() {
    for torn in [false, true] {
        let scratch = common::scratch(if torn { "lucivy_commit_visible_cut_torn" } else { "lucivy_commit_visible_cut_lost" });
        let path = scratch.path().to_str().unwrap().to_string();
        {
            let index = ShardedHandle::create(&path, &config(2)).unwrap();
            add(&index, 0..40, "durable");
            index.commit_tagged(1).unwrap();
            add(&index, 40..60, "visible");
            index.commit_visible().unwrap();
            // The process ends (its writer lock released); the disk then loses what was not synced.
            index.close().unwrap();
        }
        // What the cut loses: every shard's meta.json, which the visible commit wrote without a sync.
        for entry in std::fs::read_dir(&path).unwrap().flatten() {
            let meta = entry.path().join("meta.json");
            if meta.exists() {
                if torn {
                    std::fs::write(&meta, b"{\"segments\":[{\"segment_id\":").unwrap();
                } else {
                    std::fs::remove_file(&meta).unwrap();
                }
            }
        }
        let index = ShardedHandle::open(&path).unwrap_or_else(|e| panic!("the index opens after a power cut (torn: {torn}): {e}"));
        assert_eq!(found(&index, "durable"), (0..40).collect::<Vec<_>>(), "the durable generation is intact (torn: {torn})");
        assert!(found(&index, "visible").is_empty(), "nothing beyond the durable generation is served (torn: {torn})");
        assert_eq!(index.tagged_generations().unwrap().1, 1, "at the last durable generation (torn: {torn})");
    }
}
