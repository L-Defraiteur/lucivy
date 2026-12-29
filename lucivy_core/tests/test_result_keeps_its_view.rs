//! **A search result is read in the view it was found in** (24 December 2026, ticket
//! `docs/tickets/2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne.md`). A `DocAddress` is a segment
//! number in the list of one `Searcher`; read later in the reader's current view, after a commit, a merge or another
//! search reloaded it, it panicked (a number past the list) or named another document. Here the reload is done by
//! hand between the search and its resolution: an order forced, without sleep or luck. The same with the reload
//! inside one call (`search_with_docs`) is in `test_failpoints.rs`, at the door
//! `ShardedHandle::before_resolving_results`.

mod common;
#[path = "common/views.rs"]
mod views;

use views::{Layout, Resolver};

/// Search, merge every segment into one (which reloads the reader), then read the results.
fn after_a_merge(layout: Layout, resolver: Resolver) -> Result<(), String> {
    let dir = common::scratch("result-view");
    let (index, query, expected) = views::build(dir.path().to_str().unwrap(), layout);
    let outcome = views::judge(&expected, || {
        let results = index.search(&query, 100, None)?;
        index.compact(1_000_000)?;
        views::resolve(&index, resolver, &results)
    });
    index.close().unwrap();
    outcome
}

#[test]
fn a_result_is_read_in_its_own_view_after_a_merge_reloads_the_reader() {
    let mut wrong = Vec::new();
    for layout in [Layout::Spread, Layout::Shifted] {
        for resolver in [Resolver::NodeIds, Resolver::FetchDocs] {
            let outcome = after_a_merge(layout, resolver);
            eprintln!("{layout:?} / {resolver:?}: {}", outcome.as_ref().err().map(String::as_str).unwrap_or("right"));
            if let Err(e) = outcome {
                wrong.push(format!("{layout:?} / {resolver:?}: {e}"));
            }
        }
    }
    assert!(wrong.is_empty(), "every result is read in the view it was found in:\n{}", wrong.join("\n"));
}

/// Files of `dir` that this process still maps although they were deleted, with their mapped bytes (Linux).
fn deleted_but_mapped(dir: &std::path::Path) -> (usize, u64) {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let prefix = dir.to_string_lossy().to_string();
    let mut files: std::collections::HashMap<String, u64> = Default::default();
    for line in maps.lines() {
        let Some(path_at) = line.find(&prefix) else { continue };
        if !line.ends_with(" (deleted)") {
            continue;
        }
        let range = line.split_whitespace().next().unwrap_or("");
        let (start, end) = range.split_once('-').unwrap_or(("0", "0"));
        let bytes = u64::from_str_radix(end, 16).unwrap_or(0).saturating_sub(u64::from_str_radix(start, 16).unwrap_or(0));
        *files.entry(line[path_at..].to_string()).or_default() += bytes;
    }
    (files.len(), files.values().sum())
}

/// **What keeping the view costs** (a measure, printed; run with `--nocapture`). Each result carries its shard's
/// `Searcher` (shared by the results of a search): a few bytes per result, and the segments of that view stay open
/// while a result lives. A merge still deletes the replaced segments from the directory; their files stay mapped,
/// and their space is given back when the last result citing them goes. Asserts only that it is given back.
#[test]
fn what_a_kept_view_holds_after_a_merge_and_gives_back_when_its_results_go() {
    let dir = common::scratch("result-view-cost");
    let config: lucivy_core::query::SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text", "stored": true }],
        "shards": 1
    }))
    .unwrap();
    let index = lucivy_core::sharded_handle::ShardedHandle::create(dir.path().to_str().unwrap(), &config).unwrap();
    let mut n = 0u64;
    for _commit in 0..4 {
        for _ in 0..2_000 {
            index.add_document_json(n, &serde_json::json!({ "content": format!("{} {} {}", views::text(n), views::own_word(n * 7 % 600), views::own_word(n * 13 % 600)) })).unwrap();
            n += 1;
        }
        index.commit().unwrap();
    }
    let segments_before = index.shard(0).unwrap().reader.searcher().segment_readers().len();
    let results = index.search(&views::contains(views::SHARED), 10, None).unwrap();
    index.compact(1_000_000).unwrap();
    let segments_after = index.shard(0).unwrap().reader.searcher().segment_readers().len();
    let held = deleted_but_mapped(dir.path());
    let ids = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| index.node_ids_of(&results)))
        .map_err(views::panic_message)
        .and_then(|r| r);
    drop(results);
    let released = deleted_but_mapped(dir.path());
    eprintln!(
        "a result: {} bytes; {n} documents in {segments_before} segments merged into {segments_after}; \
         while 10 results live, {} deleted files still mapped ({} bytes); once they are dropped, {} ({} bytes); \
         the results read after the merge: {}",
        std::mem::size_of::<lucivy_core::sharded_handle::ShardedSearchResult>(),
        held.0, held.1, released.0, released.1,
        if ids.is_ok() { "right ids".to_string() } else { format!("{ids:?}") },
    );
    assert!(released.1 <= held.1, "dropping the results never holds more");
    assert_eq!(released.0, 0, "once the results are dropped, no deleted file stays mapped");
    index.close().unwrap();
}
