//! **A writer born at the first write, and a writer budget declared per index** (lucivy 4.6.1, 2 December 2026).
//!
//! An index opened only to be read held a writer from its opening: its lock, its indexing workers and their budget.
//! For a host that opens one base per tenant — a thousand bases, most only read — `"lazy_writer": true` defers it to
//! the first write or commit; `"writer_threads"` and `"writer_heap"` declare its budget per index (the environment's
//! `LUCIVY_WRITER_THREADS` and `LUCIVY_WRITER_HEAP` stay diagnostic knobs over them). Both are stored in the index's
//! config and hold at every reopen. Without them, nothing changes.
#![cfg(target_os = "linux")]

mod common;

use std::path::Path;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Whether this process holds `<shard>/.lucivy-writer.lock` open.
fn holds_writer_lock(shard: &Path) -> bool {
    let lock = std::fs::canonicalize(shard).unwrap().join(".lucivy-writer.lock");
    std::fs::read_dir("/proc/self/fd").unwrap().flatten()
        .any(|e| std::fs::read_link(e.path()).map(|t| t == lock).unwrap_or(false))
}

fn count(index: &ShardedHandle) -> usize {
    let q: QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": "common" })).unwrap();
    index.search(&q, 100, None).unwrap().len()
}

#[test]
fn a_lazy_writer_is_born_at_the_first_write() {
    let dir = common::scratch("lazy-writer");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 4, "lazy_writer": true
    })).unwrap();
    let shards: Vec<_> = (0..4).map(|i| dir.path().join(format!("shard_{i}"))).collect();
    {
        let index = ShardedHandle::create(&path, &config).unwrap();
        assert!(shards.iter().all(|s| !holds_writer_lock(s)), "created: no writer, no lock");
        assert_eq!(count(&index), 0, "an empty index answers without a writer");
        for i in 0..8u64 {
            index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha {i}") })).unwrap();
        }
        index.commit().unwrap();
        assert_eq!(count(&index), 8, "the first write made the writers");
        assert!(shards.iter().any(|s| holds_writer_lock(s)), "a written shard holds its lock");
        index.close().unwrap();
    }
    let index = ShardedHandle::open(&path).unwrap();
    assert!(shards.iter().all(|s| !holds_writer_lock(s)), "reopened: still lazy, no lock");
    assert_eq!(count(&index), 8, "read without a writer");
    index.add_document_json(100, &serde_json::json!({ "content": "common beta" })).unwrap();
    index.commit_tagged(1).unwrap();
    assert_eq!(count(&index), 9);
    assert_eq!(index.tagged_generations().unwrap(), (vec![1], 1), "a tagged commit makes the writers it needs");
}

#[test]
fn a_writer_budget_declared_per_index_is_used() {
    // A budget too small for the engine is refused when the writer is made: proof the declared one is read.
    let dir = common::scratch("writer-budget");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 1, "writer_threads": 1, "writer_heap": 1_000_000
    })).unwrap();
    let err = ShardedHandle::create(dir.path().to_str().unwrap(), &config).err().expect("a 1 MB writer is refused");
    assert!(err.contains("memory"), "the engine's budget message: {err}");
    // A sound declared budget opens, writes and reopens.
    let dir = common::scratch("writer-budget-ok");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 2, "writer_threads": 1, "writer_heap": 20_000_000
    })).unwrap();
    {
        let index = ShardedHandle::create(&path, &config).unwrap();
        index.add_document_json(1, &serde_json::json!({ "content": "common alpha" })).unwrap();
        index.commit().unwrap();
        index.close().unwrap();
    }
    let index = ShardedHandle::open(&path).unwrap();
    assert_eq!(count(&index), 1);
}

#[test]
fn stored_config_preserves_lazy_writer_and_its_budget() {
    let input = serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }],
        "lazy_writer": true, "writer_threads": 1, "writer_heap": 20_000_000,
        "future_option": "tolerated only when stored"
    });
    let config = SchemaConfig::from_stored_json(&serde_json::to_vec(&input).unwrap()).unwrap();
    assert_eq!(config.lazy_writer, Some(true), "stored lazy_writer was discarded");
    assert_eq!(config.writer_threads, Some(1), "stored writer_threads was discarded");
    assert_eq!(config.writer_heap, Some(20_000_000), "stored writer_heap was discarded");
    assert!(serde_json::from_value::<SchemaConfig>(input).is_err(),
        "user configurations still reject unknown options");
}
