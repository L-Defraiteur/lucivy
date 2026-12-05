//! **The first write into a small index costs little memory** (lucivy 4.6.2, 5 December 2026).
//!
//! A shard-dictionary index (sfx v4) answered every token lookup through a fixed table of 2²² slots: 64 MB per
//! index, its pages touched by the first inserts. A host opening a thousand small bases, one per tenant, saw each
//! one take ~30 MiB per written shard at its first write and keep it. The table now starts small, sized from the
//! texts the dictionary already holds, and doubles as it fills, up to a ceiling the index may declare.
//!
//! Alone in its binary: it reads the process's anonymous resident memory, which another test would disturb.
#![cfg(target_os = "linux")]

mod common;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;

/// Anonymous resident memory of this process, in MiB.
fn rss_anon_mib() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kb: f64 = status.lines().find(|l| l.starts_with("RssAnon:")).unwrap()
        .split_whitespace().nth(1).unwrap().parse().unwrap();
    kb / 1024.0
}

/// Copy a closed index, as a host's template becomes a tenant's base.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() { copy_dir(&entry.path(), &target) } else { std::fs::copy(entry.path(), target).unwrap(); }
    }
}

#[test]
fn the_first_write_into_a_small_index_costs_little_memory() {
    let dir = common::scratch("first-write-memory");
    let template = dir.path().join("template");
    let path = template.to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text", "stored": true }],
        "shards": 1, "sfx_version": 4, "writer_threads": 1, "writer_heap": 15_000_000
    })).unwrap();
    {
        let index = ShardedHandle::create(&path, &config).unwrap();
        for i in 0..1000u64 {
            index.add_document_json(i, &serde_json::json!({ "content": format!("account {i} customer {i}") })).unwrap();
        }
        index.commit().unwrap();
        index.close().unwrap();
    }
    // Ten bases at once, as a host holds them: the cost of one is the mean.
    let bases: Vec<std::path::PathBuf> = (0..10).map(|k| {
        let base = dir.path().join(format!("base_{k}"));
        copy_dir(&template, &base);
        base
    }).collect();
    let mut opened = Vec::new();
    let before = rss_anon_mib();
    for (k, base) in bases.iter().enumerate() {
        let index = ShardedHandle::open(base.to_str().unwrap()).unwrap();
        index.add_document_json(10_000 + k as u64, &serde_json::json!({ "content": "a new customer" })).unwrap();
        index.commit().unwrap();
        opened.push(index);
    }
    let per_base = (rss_anon_mib() - before) / bases.len() as f64;
    assert!(per_base < 12.0,
        "the first write into a small index kept {per_base:.1} MiB of anonymous memory per base (bound: 12)");
}
