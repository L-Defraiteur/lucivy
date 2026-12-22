//! **The root files survive a write cut in the middle** (lucivy 4.7.0, 22 December 2026). `_generations.json` is the
//! authority of a tagged index, written last by `commit_tagged`; `_shard_stats.bin` and the generations' statistics
//! sit beside it. Written in place, a death or a power cut in the middle of a write left a torn file: the authority
//! unreadable. Each root file is now written to a temporary file, synced, renamed over the old one, and its directory
//! synced: a reader sees the old content or the new one, never a part.
//!
//! The cut is a test hook (`LUCIVY_TEST_CUT_ROOT_WRITE`), set and unset within one test so that no other test of the
//! binary sees it.

mod common;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;
use std::os::unix::fs::MetadataExt;

fn config() -> SchemaConfig {
    serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 2 })).unwrap()
}

fn current(path: &std::path::Path) -> Result<u64, String> {
    let bytes = std::fs::read(path.join("_generations.json")).map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("unreadable: {e}"))?;
    v["current"].as_u64().ok_or_else(|| "no current generation".to_string())
}

#[test]
fn a_root_file_is_replaced_whole_and_survives_a_cut_write() {
    let scratch = common::scratch("lucivy_root_files_durable");
    let path = scratch.path();
    let index = ShardedHandle::create(path.to_str().unwrap(), &config()).unwrap();
    for i in 0..20u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("harbour bell{i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    let first = std::fs::metadata(path.join("_generations.json")).unwrap().ino();

    // 1. Replaced whole: a new file renamed over the old one, never the old one rewritten in place.
    index.add_document_json(20, &serde_json::json!({ "content": "harbour bell20" })).unwrap();
    index.commit_tagged(2).unwrap();
    let second = std::fs::metadata(path.join("_generations.json")).unwrap().ino();
    assert_ne!(first, second, "the authority is replaced by a rename, not rewritten in place");
    assert_eq!(current(path), Ok(2));

    // 2. A write cut in the middle leaves the last content whole.
    index.add_document_json(21, &serde_json::json!({ "content": "harbour bell21" })).unwrap();
    std::env::set_var("LUCIVY_TEST_CUT_ROOT_WRITE", "_generations.json");
    let cut = index.commit_tagged(3);
    std::env::remove_var("LUCIVY_TEST_CUT_ROOT_WRITE");
    assert!(cut.is_err(), "the cut write fails the tagged commit");
    assert_eq!(current(path), Ok(2), "the authority still says the last generation it named, whole");
}
