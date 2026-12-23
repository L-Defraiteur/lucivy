//! A lucivy-core already published, built as a user installs it, on the engine crates of this checkout or of
//! crates.io: it writes a small tagged index, reads it back after reopening, reverts to its first generation and
//! checks every count. The text is invented. `EXPECT_AFTER_REVERT` (default 40) is the count it must find at the end.
use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

fn word(n: u64) -> String { format!("zorvek{}q", n * 7919 % 100_003) }

fn found(h: &ShardedHandle, upto: u64) -> usize {
    (0..upto)
        .filter(|n| {
            let q: QueryConfig = serde_json::from_value(serde_json::json!({
                "type": "contains", "field": "content", "value": word(*n)})).unwrap();
            h.node_ids_of(&h.search(&q, 5, None).unwrap()).unwrap().contains(&(1000 + n))
        })
        .count()
}

fn add(h: &ShardedHandle, from: u64, to: u64) {
    for n in from..to {
        h.add_document_json(1000 + n, &serde_json::json!({"content": format!("lamo {} ravo", word(n))})).unwrap();
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("the index directory");
    let expected: u64 = std::env::var("EXPECT_AFTER_REVERT").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let _ = std::fs::remove_dir_all(&dir);
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}], "shards": 4})).unwrap();
    let h = ShardedHandle::create(&dir, &config).unwrap();
    add(&h, 0, 40);
    h.commit_tagged(1).unwrap();
    let written = found(&h, 40);
    add(&h, 40, 60);
    h.commit_tagged(2).unwrap();
    drop(h);
    let h = ShardedHandle::open(&dir).unwrap();
    let reopened = found(&h, 60);
    h.revert_to(1).unwrap();
    let reverted = found(&h, 40);
    let docs = h.num_docs();
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(format!("{dir}/shard_0/meta.json")).unwrap()).unwrap();
    println!(
        "written 40, found {written}/40; reopened 60, found {reopened}/60; reverted to g1, found {reverted}/40, \
         {docs} documents; mark {}",
        meta["index_settings"]["min_lucivy"]
    );
    let ok = written == 40 && reopened == 60 && reverted == 40 && docs == expected;
    if !ok {
        eprintln!("MISMATCH: expected 40/40, 60/60, 40/40 and {expected} documents after the revert");
        std::process::exit(1);
    }
}
