//! **An index tagged by lucivy 4.5.1, read and carried on by 4.6** (30 November 2026). `compat_data/tagged_4_5_1` was
//! written by 4.5.1: four shards, five tagged generations (adds, and a delete at 4), every shard with its
//! `meta.<g>.json`; `snapshots.json` is what each generation answered then (node ids and score bits). 4.6 reads every
//! generation bit for bit, reverts, reopens, commits (one shard only), releases; and once 4.6 has brought a shard back,
//! the index says `min_lucivy` 4.6.0 somewhere, so that 4.5.1 refuses it: 4.5.1 would rewrite each shard's list from the
//! root's and lose a floor.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use lucivy_core::query::QueryConfig;
use lucivy_core::sharded_handle::ShardedHandle;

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

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() { copy_dir(&e.path(), &target) } else { std::fs::copy(e.path(), target).unwrap(); }
    }
}

fn min_lucivy_of(path: &Path, shard: usize) -> Vec<u64> {
    let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(path.join(format!("shard_{shard}/meta.json"))).unwrap()).unwrap();
    meta["index_settings"]["min_lucivy"].as_str().unwrap_or("0").split('.').filter_map(|p| p.parse().ok()).collect()
}

#[test]
fn an_index_tagged_by_4_5_1_is_read_and_carried_on_by_4_6() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compat_data/tagged_4_5_1");
    let snaps: BTreeMap<u64, Snapshot> = serde_json::from_slice(&std::fs::read(fixture.join("snapshots.json")).unwrap()).unwrap();
    let dir = common::scratch("compat-4-5-1");
    let root = dir.path().join("index");
    copy_dir(&fixture.join("index"), &root);
    let path = root.to_str().unwrap();

    let index = ShardedHandle::open(path).unwrap();
    assert_eq!(index.tagged_generations().unwrap(), (vec![1, 2, 3, 4, 5], 5));
    assert_eq!(snapshot(&index), snaps[&5], "generation 5 of 4.5.1, read by 4.6");
    for (g, s) in &snaps {
        assert_eq!(&snapshot(&ShardedHandle::open_read_only_at(path, *g).unwrap()), s, "open_read_only_at({g})");
    }
    index.revert_to(3).unwrap();
    assert_eq!(snapshot(&index), snaps[&3], "revert_to(3)");
    assert!(
        (0..4).any(|i| min_lucivy_of(&root, i) >= vec![4, 6, 0]),
        "after a revert by 4.6, no shard says min_lucivy 4.6.0: 4.5.1 would open the index and lose its floors"
    );
    index.close().unwrap();
    drop(index);

    let index = ShardedHandle::open(path).unwrap();
    assert_eq!(snapshot(&index), snaps[&3], "reopened at 3");
    index.add_document_json(300, &serde_json::json!({ "content": "common gamma written by 4.6" })).unwrap();
    index.commit_tagged(4).unwrap();
    let at_4 = snapshot(&index);
    let with_meta_4 = (0..4).filter(|i| root.join(format!("shard_{i}/meta.4.json")).exists()).count();
    assert_eq!(with_meta_4, 1, "the 4.6 commit wrote in one shard only");
    for g in [1u64, 2, 3] {
        assert_eq!(snapshot(&ShardedHandle::open_read_only_at(path, g).unwrap()), snaps[&g], "open_read_only_at({g}) after a 4.6 commit");
    }
    assert_eq!(snapshot(&ShardedHandle::open_read_only_at(path, 4).unwrap()), at_4, "open_read_only_at(4)");
    index.release_below(3).unwrap();
    assert_eq!(index.tagged_generations().unwrap(), (vec![3, 4], 4));
    index.revert_to(3).unwrap();
    assert_eq!(snapshot(&index), snaps[&3], "revert_to(3) after release_below(3)");
    assert!((0..4).any(|i| min_lucivy_of(&root, i) >= vec![4, 6, 0]), "still marked 4.6.0 after the last revert");
}
