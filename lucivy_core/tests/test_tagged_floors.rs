//! **A tagged commit writes nothing in a shard that took no change** (lucivy 4.6, 30 November 2026).
//!
//! A one-document `commit_tagged` committed the four shards and wrote, in each, `meta.json`, `generations.json` twice,
//! `meta.<g>.json` and `.managed.json`: about 12 of the 44 files rag3weaver syncs for one document of one entity,
//! measured on a copy of rag3db's full-text index. A shard that took no change now writes nothing; its state at `g`
//! is its meta of the **floor** of `g`, the highest of its own generations at or below `g`. These witnesses: nothing
//! written in the other shards, and every kept generation brought back bit for bit (results and scores) through
//! `open_read_only_at`, `revert_to`, a reopen and `release_below`, a shard without `meta.<g>.json` included.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

fn config() -> SchemaConfig {
    serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 4 })).unwrap()
}

/// Every query's results: node id and the bits of the score, in id order.
type Snapshot = Vec<Vec<(u64, u32)>>;

fn snapshot(index: &ShardedHandle) -> Snapshot {
    ["common", "alpha", "beta", "gamma", "delta", "zeta"].iter().map(|w| {
        let q: QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": w })).unwrap();
        let results = index.search(&q, 100, None).unwrap();
        let ids = index.node_ids_of(&results).unwrap();
        let mut r: Vec<(u64, u32)> = ids.into_iter().zip(results.iter().map(|r| r.score.to_bits())).collect();
        r.sort();
        r
    }).collect()
}

/// Each shard directory's files: name → (length, modification time).
fn files_of(shard: &Path) -> BTreeMap<String, (u64, std::time::SystemTime)> {
    std::fs::read_dir(shard).unwrap().flatten().filter_map(|e| {
        let m = e.metadata().ok()?;
        m.is_file().then(|| (e.file_name().to_string_lossy().to_string(), (m.len(), m.modified().unwrap())))
    }).collect()
}

fn shard_dirs(root: &Path) -> Vec<std::path::PathBuf> {
    (0..4).map(|i| root.join(format!("shard_{i}"))).collect()
}

/// Generation 1: eight documents over the four shards; then one document per generation, generation 4 also deletes
/// a document of generation 1.
fn five_generations(root: &Path) -> (ShardedHandle, BTreeMap<u64, Snapshot>) {
    let index = ShardedHandle::create(root.to_str().unwrap(), &config()).unwrap();
    for i in 0..8u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha document {i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    let mut snaps = BTreeMap::new();
    snaps.insert(1, snapshot(&index));
    for (g, word) in [(2u64, "beta"), (3, "gamma"), (4, "delta"), (5, "zeta")] {
        if g == 4 {
            index.delete_by_node_id(3).unwrap();
        }
        index.add_document_json(100 + g, &serde_json::json!({ "content": format!("common {word} late") })).unwrap();
        // A pause, so that a file rewritten by this commit has another modification time.
        std::thread::sleep(std::time::Duration::from_millis(20));
        index.commit_tagged(g).unwrap();
        snaps.insert(g, snapshot(&index));
    }
    (index, snaps)
}

#[test]
fn a_one_document_tagged_commit_writes_nothing_in_the_other_shards() {
    let dir = common::scratch("floors-nothing-written");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    for i in 0..8u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha document {i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    index.add_document_json(100, &serde_json::json!({ "content": "common beta late" })).unwrap();
    let before: Vec<_> = shard_dirs(dir.path()).iter().map(|d| files_of(d)).collect();
    std::thread::sleep(std::time::Duration::from_millis(20));
    index.commit_tagged(2).unwrap();
    let after: Vec<_> = shard_dirs(dir.path()).iter().map(|d| files_of(d)).collect();
    let changed: Vec<usize> = (0..4).filter(|&i| before[i] != after[i]).collect();
    assert_eq!(changed.len(), 1, "a one-document commit wrote in shards {changed:?}, not in one only");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2], 2));
}

#[test]
fn every_kept_generation_comes_back_bit_for_bit() {
    let dir = common::scratch("floors-every-generation");
    let (index, snaps) = five_generations(dir.path());
    for g in 2..=5u64 {
        let missing = shard_dirs(dir.path()).iter().filter(|d| !d.join(format!("meta.{g}.json")).exists()).count();
        assert!(missing >= 1, "generation {g}: every shard has its meta.{g}.json, the floor is not exercised");
    }
    for (g, snap) in &snaps {
        let read = ShardedHandle::open_read_only_at(dir.path().to_str().unwrap(), *g).unwrap();
        assert_eq!(&snapshot(&read), snap, "open_read_only_at({g})");
    }
    index.revert_to(3).unwrap();
    assert_eq!(snapshot(&index), snaps[&3], "revert_to(3)");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2, 3], 3));
    index.close().unwrap();
    drop(index);
    let index = ShardedHandle::open(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(snapshot(&index), snaps[&3], "reopened at 3");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2, 3], 3));
    index.revert_to(1).unwrap();
    assert_eq!(snapshot(&index), snaps[&1], "revert_to(1)");
    index.add_document_json(200, &serde_json::json!({ "content": "common gamma again" })).unwrap();
    index.commit_tagged(2).unwrap();
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2], 2));
}

#[test]
fn release_below_keeps_the_floor_of_a_shard_that_did_not_move() {
    let dir = common::scratch("floors-release");
    let (index, snaps) = five_generations(dir.path());
    index.release_below(4).unwrap();
    assert_eq!(index.tagged_generations().unwrap(), (vec![4, 5], 5));
    for g in [4u64, 5] {
        let read = ShardedHandle::open_read_only_at(dir.path().to_str().unwrap(), g).unwrap();
        assert_eq!(snapshot(&read), snaps[&g], "open_read_only_at({g}) after release_below(4)");
    }
    index.revert_to(4).unwrap();
    assert_eq!(snapshot(&index), snaps[&4], "revert_to(4) after release_below(4)");
    assert!(ShardedHandle::open_read_only_at(dir.path().to_str().unwrap(), 3).is_err(), "3 is released");
}

/// **`discard_uncommitted` drops what was not committed** (lucivy 4.6, asked by rag3weaver for a tagged commit that
/// fails before the shards commit): the adds and the deletes since the last commit are gone, the index answers as at
/// its last generation, bit for bit, says nothing pending, and the next tagged commit holds only what came after.
#[test]
fn discard_uncommitted_drops_what_was_not_committed() {
    let dir = common::scratch("floors-discard");
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config()).unwrap();
    for i in 0..8u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha document {i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    let at_1 = snapshot(&index);
    for i in 0..4u64 {
        index.add_document_json(100 + i, &serde_json::json!({ "content": format!("common beta dropped {i}") })).unwrap();
    }
    index.delete_by_node_id(2).unwrap();
    index.discard_uncommitted().unwrap();
    index.revert_to(1).unwrap();
    assert_eq!(snapshot(&index), at_1, "back at 1, bit for bit");
    index.add_document_json(200, &serde_json::json!({ "content": "common gamma kept" })).unwrap();
    index.commit_tagged(2).unwrap();
    let at_2 = snapshot(&index);
    let all: Vec<u64> = at_2[0].iter().map(|(id, _)| *id).collect();
    assert!(all.contains(&200) && all.contains(&2), "the new document and the one whose delete was dropped: {all:?}");
    assert!(!all.iter().any(|id| (100..104).contains(id)), "nothing dropped comes back: {all:?}");
    assert_eq!(index.num_docs(), 9);
    index.close().unwrap();
    drop(index);
    let index = ShardedHandle::open(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(snapshot(&index), at_2, "reopened at 2");
}

/// **The tagged generations of a directory, without opening it** (lucivy 4.6, asked by rag3weaver for its open guard):
/// what `_generations.json` at the root says, written last by `commit_tagged`, so `current` is the last generation
/// every shard that moved has fully committed. An untagged directory says nothing kept and 0.
#[test]
fn the_tagged_generations_of_a_directory_are_read_without_opening_it() {
    let dir = common::scratch("floors-at-path");
    let path = dir.path().to_str().unwrap();
    let index = ShardedHandle::create(path, &config()).unwrap();
    index.add_document_json(1, &serde_json::json!({ "content": "common alpha" })).unwrap();
    index.commit().unwrap();
    assert_eq!(lucivy_core::tagged::tagged_generations_at(path).unwrap(), (vec![], 0), "untagged");
    index.add_document_json(2, &serde_json::json!({ "content": "common beta" })).unwrap();
    index.commit_tagged(1).unwrap();
    index.add_document_json(3, &serde_json::json!({ "content": "common gamma" })).unwrap();
    index.commit_tagged(2).unwrap();
    assert_eq!(lucivy_core::tagged::tagged_generations_at(path).unwrap(), (vec![1, 2], 2), "read while the index is open");
    index.release_below(2).unwrap();
    assert_eq!(lucivy_core::tagged::tagged_generations_at(path).unwrap(), (vec![2], 2));
    index.close().unwrap();
    assert!(lucivy_core::tagged::tagged_generations_at(dir.path().join("absent").to_str().unwrap()).is_err(), "no index there");
}

/// **A change committed outside a tagged commit is part of the next generation** (1 December 2026, rag3weaver red on
/// 4.6: after `revert_to(g_base)` its index reopened empty). `commit_keeping_generation` (a maintenance, a rebuild)
/// and `close()` commit the shards and clear their written flag; the next `commit_tagged(g)` took such a shard for
/// one that had not moved, kept no `meta.<g>.json` for it, and its floor pointed at an older state: `revert_to(g)`
/// brought it back there. 4.5.1 committed every shard and caught it.
#[test]
fn a_change_committed_outside_a_tagged_commit_belongs_to_the_next_generation() {
    for way in ["commit_keeping_generation", "close"] {
        let dir = common::scratch("floors-untagged-commit");
        let path = dir.path().to_str().unwrap().to_string();
        let index = ShardedHandle::create(&path, &config()).unwrap();
        for i in 0..8u64 {
            index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha document {i}") })).unwrap();
        }
        index.commit_tagged(1).unwrap();
        index.add_document_json(50, &serde_json::json!({ "content": "common beta between" })).unwrap();
        index.delete_by_node_id(3).unwrap();
        let index = if way == "close" {
            index.close().unwrap();
            drop(index);
            ShardedHandle::open(&path).unwrap()
        } else {
            index.commit_keeping_generation().unwrap();
            index
        };
        // Generation 2 holds nothing new of its own: everything since 1 came through the other commit.
        index.commit_tagged(2).unwrap();
        let at_2 = snapshot(&index);
        let ids: Vec<u64> = at_2[0].iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&50) && !ids.contains(&3), "{way}: generation 2 as committed: {ids:?}");
        assert_eq!(snapshot(&ShardedHandle::open_read_only_at(&path, 2).unwrap()), at_2, "{way}: open_read_only_at(2)");
        index.add_document_json(60, &serde_json::json!({ "content": "common gamma later" })).unwrap();
        index.commit_tagged(3).unwrap();
        index.revert_to(2).unwrap();
        assert_eq!(snapshot(&index), at_2, "{way}: revert_to(2) keeps what came between 1 and 2");
        index.close().unwrap();
        drop(index);
        let index = ShardedHandle::open(&path).unwrap();
        assert_eq!(snapshot(&index), at_2, "{way}: reopened at 2");
    }
}
