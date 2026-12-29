//! Measurement, not committed: how often a search's results, resolved after the search with the handle's view of the
//! moment (`node_ids_of`), meet a view that changed in between (a commit, another search's reload). Counts the
//! resolutions that panic (a segment number out of range) and those that give another document's id, silently.
//! Same file on 4.6.5 and 4.6.7. `RACE_SECS` (default 60) changes the duration.

mod common;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

fn word(n: u64) -> String {
    let mut letters = String::new();
    let mut k = n;
    for _ in 0..4 {
        letters.insert(0, (b'a' + (k % 26) as u8) as char);
        k /= 26;
    }
    format!("mar{letters}lon")
}

#[test]
fn resolutions_after_a_search_that_meet_another_view() {
    std::panic::set_hook(Box::new(|_| {}));
    std::env::set_var("LUCIVY_DICT_MAX_PENDING", "2");
    let secs: u64 = std::env::var("RACE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let dir = common::scratch("race-search-resolve");
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 2 })).unwrap();
    let index = ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    let stop = AtomicBool::new(false);
    let written = AtomicU64::new(0);
    let (resolutions, panics, wrong, commits) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        let (index, stop, written, commits) = (&index, &stop, &written, &commits);
        s.spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::SeqCst) {
                for _ in 0..5 {
                    index.add_document_json(n, &serde_json::json!({ "content": format!("{} by the mill", word(n)) })).unwrap();
                    n += 1;
                }
                index.commit().unwrap();
                written.store(n, Ordering::SeqCst);
                commits.fetch_add(1, Ordering::SeqCst);
            }
        });
        for t in 0..3u64 {
            let (index, stop, written, resolutions, panics, wrong) = (index, stop, written, &resolutions, &panics, &wrong);
            s.spawn(move || {
                let mut k = t;
                while !stop.load(Ordering::SeqCst) {
                    let n = written.load(Ordering::SeqCst);
                    if n == 0 { continue; }
                    let id = k % n;
                    k += 7;
                    let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": word(id) })).unwrap();
                    let Ok(results) = index.search(&q, 10, None) else { continue };
                    resolutions.fetch_add(1, Ordering::SeqCst);
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| index.node_ids_of(&results))) {
                        Err(_) => { panics.fetch_add(1, Ordering::SeqCst); }
                        Ok(Ok(ids)) => { if ids.iter().any(|&got| got != id) { wrong.fetch_add(1, Ordering::SeqCst); } }
                        Ok(Err(_)) => {}
                    }
                }
            });
        }
        std::thread::sleep(std::time::Duration::from_secs(secs));
        stop.store(true, Ordering::SeqCst);
    });
    eprintln!("RACE {} commits, {} resolutions, {} panics, {} other document(s)",
        commits.load(Ordering::SeqCst), resolutions.load(Ordering::SeqCst), panics.load(Ordering::SeqCst), wrong.load(Ordering::SeqCst));
}
