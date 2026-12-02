//! **A writer recreated under an open handle keeps the lock it had** (lucivy 4.6.1, 2 December 2026).
//!
//! `reopen_writer_after` (`revert_to`, deltas, snapshots) dropped the shard's writer, which released
//! `.lucivy-writer.lock`, then created a new one, which took it again. The lock is a `flock`, held by the open file
//! description: a child process forked by another thread in between kept a copy of the descriptor until its `exec`,
//! and the new writer failed, "Failed to acquire Lockfile: LockBusy" (rag3weaver, once, under a loaded test suite that
//! spawns processes everywhere). Here the child's copy is made by hand: a `dup` of the lock's descriptor, held across
//! the revert. The recreated writer must not need to take the lock again.
#![cfg(target_os = "linux")]

mod common;

use std::os::fd::RawFd;
use std::path::Path;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;

/// The descriptor this process holds on `<shard>/.lucivy-writer.lock`.
fn lock_descriptor(shard: &Path) -> RawFd {
    let lock = std::fs::canonicalize(shard).unwrap().join(".lucivy-writer.lock");
    std::fs::read_dir("/proc/self/fd").unwrap().flatten()
        .find_map(|e| {
            let target = std::fs::read_link(e.path()).ok()?;
            (target == lock).then(|| e.file_name().to_string_lossy().parse().ok()).flatten()
        })
        .expect("the writer's lock is open")
}

#[test]
fn a_revert_keeps_the_writer_lock_a_forked_child_still_holds() {
    let dir = common::scratch("writer-keeps-lock");
    let path = dir.path().to_str().unwrap();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text" }], "shards": 4
    })).unwrap();
    let index = ShardedHandle::create(path, &config).unwrap();
    for i in 0..8u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common alpha {i}") })).unwrap();
    }
    index.commit_tagged(1).unwrap();
    for i in 8..40u64 {
        index.add_document_json(i, &serde_json::json!({ "content": format!("common beta {i}") })).unwrap();
    }
    index.commit_tagged(2).unwrap();
    // Every shard moved at 2, so the revert recreates every writer.
    for shard in 0..4 {
        assert!(dir.path().join(format!("shard_{shard}/meta.2.json")).exists(), "shard_{shard} took part in 2");
    }
    // A forked child's copy of each lock's descriptor, held across the revert.
    let copies: Vec<RawFd> = (0..4).map(|s| {
        let fd = lock_descriptor(&dir.path().join(format!("shard_{s}")));
        let copy = unsafe { libc::dup(fd) };
        assert!(copy >= 0);
        copy
    }).collect();
    let reverted = index.revert_to(1);
    for copy in copies {
        unsafe { libc::close(copy) };
    }
    reverted.expect("the revert recreates the writers without taking their lock again");
    assert_eq!(index.tagged_generations().unwrap(), (vec![1], 1));
    assert_eq!(index.num_docs(), 8);
    index.add_document_json(100, &serde_json::json!({ "content": "common gamma after" })).unwrap();
    index.commit_tagged(2).unwrap();
}
