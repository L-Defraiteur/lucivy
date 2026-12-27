//! **A `BoostQuery` or a `ConstScoreQuery` around a v3 query finds the documents of every index it was prepared over**
//! (25 December 2026). The library is public: a Rust caller may wrap a `ContainsQueryV3` in either and prepare it over
//! the segments of several indexes the way the search DAG does over its shards: `prescan_segments` on every segment
//! through the top query, one weight built with the first index's searcher, then the scorers on every segment. A
//! wrapper that does not hand the prescan down leaves its query to prescan itself in `weight()`, on the first index
//! alone; on the others its weight meets v3 segments it was not prepared for, and answers an error (before the defense
//! of the same day, it scored nothing there and their documents were lost without an error).
//!
//! **Where it is reached.** No public method of `ShardedHandle` takes a query already built: `search`, `search_filtered`,
//! `search_with_global_stats`, `search_filtered_with_global_stats` and `search_with_docs` take a `QueryConfig`, whose
//! `build_query` never wraps in `BoostQuery` or `ConstScoreQuery`; the DAG (`search_dag`) is `pub(crate)`. So the
//! witness prepares the query by hand, with the public trait methods, over the shards of a `ShardedHandle` (the
//! indexes lucivy writes, v3 segments included).
//!
//! What it proves: the wrappers hand the prescan down to their query, so that a weight prepared over several indexes
//! scores every one of them. What it does not prove: anything about the DAG of `ShardedHandle`, which cannot be given
//! such a wrapper today. The bare query is the contrary: prepared the same way it finds every document, so that a red
//! here comes from the wrapper and never from the harness. Texts are invented.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use ld_lucivy::query::{BoostQuery, ConstScoreQuery, ContainsQueryV3, EnableScoring, Query};
use ld_lucivy::{DocSet, TERMINATED};
use lucivy_core::bm25_global::AggregatedBm25StatsOwned;
use lucivy_core::handle::NODE_ID_FIELD;
use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;

const WORD: &str = "tallowmere";
const OTHER: &str = "quenbrook";
const DOCS: u64 = 36;

/// The body of document `n`: `tallowmere` when `n` is even.
fn body(n: u64) -> String {
    let word = if n % 2 == 0 { WORD } else { OTHER };
    format!("{word} rests under the slate roof, entry {n}")
}

#[derive(Clone, Copy, Debug)]
enum Wrapper {
    Bare,
    Boost,
    ConstScore,
}

fn wrapped(wrapper: Wrapper, inner: ContainsQueryV3) -> Box<dyn Query> {
    match wrapper {
        Wrapper::Bare => Box::new(inner),
        Wrapper::Boost => Box::new(BoostQuery::new(Box::new(inner), 2.0)),
        Wrapper::ConstScore => Box::new(ConstScoreQuery::new(Box::new(inner), 1.5)),
    }
}

/// Prepares `query` over every segment of every view, as the search DAG does over its shards, then scores every
/// segment: the node ids found (sorted), or the first error.
fn prepared_over_every_view(
    mut query: Box<dyn Query>,
    views: &[ld_lucivy::Searcher],
) -> Result<BTreeSet<u64>, String> {
    let segments: Vec<&ld_lucivy::SegmentReader> = views.iter().flat_map(|v| v.segment_readers().iter()).collect();
    query.prescan_segments(&segments).map_err(|e| format!("prescan: {e}"))?;
    let stats = Arc::new(AggregatedBm25StatsOwned::new(views.to_vec()));
    let enable = EnableScoring::enabled_from_statistics_provider(stats, &views[0]);
    let weight = query.weight(enable).map_err(|e| format!("weight: {e}"))?;
    let mut ids = BTreeSet::new();
    for (shard, view) in views.iter().enumerate() {
        for segment in view.segment_readers() {
            let node_ids = segment.fast_fields().u64(NODE_ID_FIELD).map_err(|e| format!("node ids: {e}"))?;
            let mut scorer = weight.scorer(segment, 1.0).map_err(|e| format!("shard {shard}: {e}"))?;
            let mut doc = scorer.doc();
            while doc != TERMINATED {
                if !segment.is_deleted(doc) {
                    ids.insert(node_ids.first(doc).ok_or_else(|| format!("shard {shard}: doc {doc} has no node id"))?);
                }
                doc = scorer.advance();
            }
        }
    }
    Ok(ids)
}

/// **A `BoostQuery` and a `ConstScoreQuery` around a `contains` v3, prepared over 3 shards without any merge, find
/// every document, without an error**; the bare `contains` prepared the same way is the contrary. Red before the fix:
/// both wrappers answer an error from a shard past the first.
#[test]
fn a_boost_or_const_score_around_a_v3_contains_finds_the_documents_of_every_index_it_was_prepared_over() {
    let scratch = common::scratch("wrapped-across-indexes");
    let expected: BTreeSet<u64> = (0..DOCS).filter(|n| n % 2 == 0).collect();
    let mut wrong = Vec::new();
    for sfx_version in [None, Some(3u8)] {
        let mut config = serde_json::json!({ "fields": [{ "name": "body", "type": "text", "stored": true }], "shards": 3 });
        if let Some(v) = sfx_version {
            config["sfx_version"] = serde_json::json!(v);
        }
        let config: SchemaConfig = serde_json::from_value(config).unwrap();
        let path = scratch.path().join(format!("v{sfx_version:?}"));
        let index = ShardedHandle::create(path.to_str().unwrap(), &config).unwrap();
        for half in [0..DOCS / 2, DOCS / 2..DOCS] {
            for n in half {
                index.add_document_json(n, &serde_json::json!({ "body": body(n) })).unwrap();
            }
            index.commit().unwrap();
        }
        let holding: BTreeSet<usize> = expected.iter().filter_map(|&n| index.shard_for_node_id(n)).collect();
        assert_eq!(holding.len(), 3, "sfx_version {sfx_version:?}: the expected documents lie on every shard: {holding:?}");
        let field = index.schema.get_field("body").unwrap();
        let views: Vec<ld_lucivy::Searcher> =
            (0..index.num_shards()).map(|s| index.shard(s).unwrap().reader.searcher()).collect();
        for wrapper in [Wrapper::Bare, Wrapper::Boost, Wrapper::ConstScore] {
            let query = wrapped(wrapper, ContainsQueryV3::new(field, WORD.to_string()));
            let label = format!("sfx_version {sfx_version:?}, {wrapper:?}");
            match prepared_over_every_view(query, &views) {
                Ok(ids) if ids == expected => {}
                Ok(ids) => {
                    let missing: Vec<u64> = expected.difference(&ids).copied().collect();
                    let extra: Vec<u64> = ids.difference(&expected).copied().collect();
                    wrong.push(format!("{label}: no error, but missing {missing:?}, extra {extra:?}"));
                }
                Err(e) => wrong.push(format!("{label}: {e}")),
            }
        }
        drop(views);
        index.close().unwrap();
    }
    assert!(wrong.is_empty(), "a wrapped v3 contains finds the documents of every index:\n{}", wrong.join("\n"));
}
