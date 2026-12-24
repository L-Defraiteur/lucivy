//! Indexes where the segment number of a search result means something else once the reader reloads (ticket
//! `docs/tickets/2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne.md`). Shared by
//! `test_result_keeps_its_view.rs` (the reload by hand, between two calls) and `test_failpoints.rs` (the reload at the
//! door `ShardedHandle::before_resolving_results`, inside one call). Texts are invented.
#![allow(dead_code)]

use lucivy_core::handle::NODE_ID_FIELD;
use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Where a merge moves a result.
#[derive(Clone, Copy, Debug)]
pub enum Layout {
    /// Two segments or more, a hit in each: once merged into one, a hit's segment number is past the list.
    Spread,
    /// One segment whose first document is deleted, a single hit on the second: the merge that purges the deletion
    /// renumbers the documents, and the hit's number then names the next one — another document, without an error.
    Shifted,
}

/// How a result is read after its search.
#[derive(Clone, Copy, Debug)]
pub enum Resolver {
    NodeIds,
    FetchDocs,
    /// Search and resolution in one call (the door is the only way in between).
    SearchWithDocs,
}

/// A word all documents share.
pub const SHARED: &str = "quillmarsh";

/// A word of document `n` only, contained in no other.
pub fn own_word(n: u64) -> String {
    let mut letters = String::new();
    let mut k = n;
    for _ in 0..3 {
        letters.insert(0, (b'a' + (k % 26) as u8) as char);
        k /= 26;
    }
    format!("vel{letters}dorn")
}

/// The invented text of document `n`.
pub fn text(n: u64) -> String {
    format!("{SHARED} {} by the ford", own_word(n))
}

pub fn contains(value: &str) -> QueryConfig {
    serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": value })).unwrap()
}

/// An index of `layout` (one shard), the query whose hits the merge will move, and the node ids it must find.
pub fn build(path: &str, layout: Layout) -> (ShardedHandle, QueryConfig, Vec<u64>) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "content", "type": "text", "stored": true }],
        "shards": 1
    }))
    .unwrap();
    let index = ShardedHandle::create(path, &config).unwrap();
    let add = |ns: std::ops::RangeInclusive<u64>| {
        for n in ns {
            index.add_document_json(n, &serde_json::json!({ "content": text(n) })).unwrap();
        }
        index.commit().unwrap();
    };
    let (query, expected) = match layout {
        Layout::Spread => {
            add(1..=4);
            add(5..=8);
            index.delete_by_node_id(2).unwrap();
            index.commit().unwrap();
            let segments = index.shard(0).unwrap().reader.searcher().segment_readers().len();
            assert!(segments >= 2, "{layout:?} needs two segments, the index has {segments}");
            (contains(SHARED), vec![1, 3, 4, 5, 6, 7, 8])
        }
        Layout::Shifted => {
            add(1..=4);
            // Which document sits first in the segment is read, not assumed.
            let searcher = index.shard(0).unwrap().reader.searcher();
            assert_eq!(searcher.segment_readers().len(), 1, "{layout:?} needs one segment");
            let ids = searcher.segment_reader(0).fast_fields().u64(NODE_ID_FIELD).unwrap();
            let (first, second) = (ids.first(0).unwrap(), ids.first(1).unwrap());
            drop(searcher);
            index.delete_by_node_id(first).unwrap();
            index.commit().unwrap();
            (contains(&own_word(second)), vec![second])
        }
    };
    (index, query, expected)
}

/// The texts of `ids`, sorted: what a right resolution reads.
pub fn texts_of(ids: &[u64]) -> Vec<String> {
    let mut t: Vec<String> = ids.iter().map(|&n| text(n)).collect();
    t.sort();
    t
}

/// The stored text of a document.
pub fn stored_text(index: &ShardedHandle, doc: &ld_lucivy::LucivyDocument) -> String {
    use ld_lucivy::schema::document::Value;
    let field = index.schema.get_field("content").unwrap();
    doc.get_first(field).and_then(|v| v.as_value().as_str()).unwrap_or("<no text>").to_string()
}

/// A panic's message.
pub fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string())
}

/// Runs a resolution and says whether it read the documents of `expected`: `Ok` if so, otherwise what it did
/// instead (a panic, an error, other documents).
pub fn judge(
    expected: &[u64],
    run: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<(), String> {
    let want = texts_of(expected);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Err(panic) => Err(format!("panicked: {}", panic_message(panic))),
        Ok(Err(e)) => Err(format!("error: {e}")),
        Ok(Ok(mut got)) => {
            got.sort();
            if got == want { Ok(()) } else { Err(format!("read {got:?}, expected {want:?}")) }
        }
    }
}

/// The resolution of `resolver` on `results` (already searched), as sorted texts.
pub fn resolve(
    index: &ShardedHandle,
    resolver: Resolver,
    results: &[lucivy_core::sharded_handle::ShardedSearchResult],
) -> Result<Vec<String>, String> {
    match resolver {
        Resolver::NodeIds => Ok(index.node_ids_of(results)?.into_iter().map(text).collect()),
        Resolver::FetchDocs => Ok(index.fetch_docs(results)?.iter().map(|d| stored_text(index, d)).collect()),
        Resolver::SearchWithDocs => unreachable!("search_with_docs searches and resolves in one call"),
    }
}
