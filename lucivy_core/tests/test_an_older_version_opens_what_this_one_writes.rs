//! **An older lucivy opens what this one writes, as long as it reads its form** (23 December 2026).
//!
//! A tagged index says in `min_lucivy` the oldest lucivy that may open it. Since 4.6.0 a new tagged index took the
//! version of the lucivy that wrote it: an index created by 4.6.4 was refused by 4.6.3, which reads every file 4.6.4
//! writes, and an index created by 4.7.1 by 4.7.0. Going back one version refused the index. The mark now says the
//! floor of the written form (`WRITTEN_FORM_SINCE`), and a commit by this version lowers to it a mark that a version
//! no newer than this one set too high.

mod common;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;

/// The oldest published lucivy that reads every file this line writes once it is durable: 4.6.3 reads, completes, reverts
/// and reopens an index that 4.7.0 and 4.7.1 completed (seen on 23 December 2026).
const OLDEST_READER: &str = "4.6.3";

/// The oldest that may open an index between a `commit_visible` and the next durable point: 4.7.0, the first that knows
/// the files not synced yet (`_unsynced`) and syncs them before building on them.
const DEFERRED_READER: &str = "4.7.0";

fn config() -> SchemaConfig {
    serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 4 })).unwrap()
}

fn marks(dir: &std::path::Path) -> Vec<String> {
    (0..4)
        .map(|s| {
            let meta: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join(format!("shard_{s}/meta.json"))).unwrap()).unwrap();
            meta["index_settings"]["min_lucivy"].as_str().unwrap_or("none").to_string()
        })
        .collect()
}

/// Every meta of every shard (`meta.json` and the kept `meta.<g>.json`) given the mark `mark`.
fn mark_every_meta(dir: &std::path::Path, mark: &str) {
    for s in 0..4 {
        for e in std::fs::read_dir(dir.join(format!("shard_{s}"))).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("meta") && name.ends_with(".json") {
                let mut meta: serde_json::Value = serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                meta["index_settings"]["min_lucivy"] = serde_json::Value::String(mark.to_string());
                std::fs::write(e.path(), serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
            }
        }
    }
}

#[test]
fn a_new_tagged_index_says_the_floor_of_its_form_not_the_version_that_wrote_it() {
    let dir = common::scratch("older-opens-new");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn kelpo marrow" })).unwrap();
    index.commit_tagged(1).unwrap();
    drop(index);
    assert_eq!(
        marks(dir.path()),
        vec![OLDEST_READER; 4],
        "[check: the-mark-is-the-form] lucivy {} marks a new tagged index for itself",
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn a_mark_set_too_high_by_a_version_no_newer_is_lowered_at_the_next_commit() {
    let dir = common::scratch("older-opens-lowered");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn kelpo marrow" })).unwrap();
    index.commit_tagged(1).unwrap();
    drop(index);
    // What a published version no newer than this one left: its own version as the mark.
    mark_every_meta(dir.path(), env!("CARGO_PKG_VERSION"));
    let index = ShardedHandle::open(dir.path().to_str().unwrap()).unwrap();
    index.add_document_json(2, &serde_json::json!({ "content": "fn tirsel marrow" })).unwrap();
    index.commit_tagged(2).unwrap();
    assert_eq!(marks(dir.path()), vec![OLDEST_READER; 4], "[check: an-over-mark-is-lowered] after a commit");
    index.revert_to(1).unwrap();
    assert_eq!(marks(dir.path()), vec![OLDEST_READER; 4], "[check: an-over-mark-is-lowered] after a revert");
    drop(index);
    let index = ShardedHandle::open(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(index.num_docs(), 1, "the revert kept its documents");
}

#[test]
fn a_mark_from_a_newer_version_is_still_refused_by_name() {
    let dir = common::scratch("older-opens-newer-refused");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn kelpo marrow" })).unwrap();
    index.commit_tagged(1).unwrap();
    drop(index);
    mark_every_meta(dir.path(), "99.0.0");
    let err = ShardedHandle::open(dir.path().to_str().unwrap()).err().expect("a newer index is refused");
    assert!(err.contains("needs lucivy 99.0.0"), "[check: newer-refused-by-name] {err}");
    assert_eq!(marks(dir.path()), vec!["99.0.0"; 4], "a refused index is left as it was");
}

#[test]
fn between_a_visible_commit_and_the_next_durable_point_only_a_lucivy_that_syncs_first_may_open() {
    let dir = common::scratch("older-opens-visible");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn kelpo marrow" })).unwrap();
    index.commit_tagged(1).unwrap();
    index.add_document_json(2, &serde_json::json!({ "content": "fn tirsel marrow" })).unwrap();
    index.commit_visible().unwrap();
    assert!(
        marks(dir.path()).iter().any(|m| m == DEFERRED_READER),
        "[check: visible-is-4.7] a shard written by commit_visible says {:?}",
        marks(dir.path())
    );
    index.commit_tagged(2).unwrap();
    assert_eq!(marks(dir.path()), vec![OLDEST_READER; 4], "[check: durable-is-the-form] after the durable point");
}

#[test]
fn an_index_that_defers_its_syncs_changes_nothing_to_the_mark_of_another() {
    let deferring = common::scratch("older-opens-deferring");
    let durable = common::scratch("older-opens-durable-beside");
    std::fs::create_dir_all(deferring.path()).unwrap();
    let index = ShardedHandle::create(durable.path().to_str().unwrap(), &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "fn kelpo marrow" })).unwrap();
    // Another index of the process is between a visible commit's begin and end, as in a test run beside this one.
    ld_lucivy::directory::deferred_sync::begin(deferring.path());
    let committed = index.commit_tagged(1);
    ld_lucivy::directory::deferred_sync::end(deferring.path());
    committed.unwrap();
    assert_eq!(
        marks(durable.path()),
        vec![OLDEST_READER; 4],
        "[check: deferral-is-per-index] a durable index beside one that defers its syncs"
    );
}
