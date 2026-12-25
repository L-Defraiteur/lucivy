//! **A query finds the same documents on one shard and on several** (25 December 2026). Over several shards the search
//! DAG prepares a query once: it prescans the segments of every shard through the top query, then builds one weight
//! with the first shard's view as its searcher. A query that wraps others and does not hand that prescan down leaves
//! its sub-queries to prescan themselves in `weight()`, on the first shard alone: on the other shards their weight
//! then met segments it was not prepared for. Until the defense of 25 December 2026 it scored nothing there, and the
//! documents of every shard but the first were lost without an error; with that defense (a v3 segment its prescan
//! never saw is an error) the search fails. `disjunction_max` was such a query (ticket
//! `docs/tickets/2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne.md`).
//!
//! Two witnesses:
//! - `disjunction_max` of two `contains`, on 2 and 3 shards, without any merge: no error, and every document expected,
//!   those of the shards past the first included;
//! - every kind of query `lucivy_core::query::build_query` knows, read from its source (a kind added tomorrow is
//!   checked without touching this file, and the test fails on a kind it cannot fill): the same documents indexed on
//!   1 shard and on 3 give the same set of node ids, without an error.
//!
//! Texts are invented.

mod common;

use std::collections::BTreeSet;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Words of the invented corpus.
const FIRST_EVEN: &str = "brindlewick";
const FIRST_ODD: &str = "fernhollow";
const SECOND_THIRD: &str = "saltmeadow";
const SECOND_OTHER: &str = "dunmere";

/// Documents of the corpus, written in two commits (two segments per shard at least).
const DOCS: u64 = 48;

/// A word of document `n` only.
fn own_word(n: u64) -> String {
    let mut letters = String::new();
    let mut k = n;
    for _ in 0..3 {
        letters.insert(0, (b'a' + (k % 26) as u8) as char);
        k /= 26;
    }
    format!("qor{letters}vint")
}

/// The body of document `n`: `brindlewick` when `n` is even, `saltmeadow` when it is a multiple of three, an
/// apostrophe every fourth.
fn body(n: u64) -> String {
    let first = if n % 2 == 0 { FIRST_EVEN } else { FIRST_ODD };
    let second = if n % 3 == 0 { SECOND_THIRD } else { SECOND_OTHER };
    let extra = if n % 4 == 0 { " keeper's gate" } else { "" };
    format!("{first} {} by the lantern {second}{extra}", own_word(n))
}

/// The title of document `n`: `brindlewick` every fifth.
fn title(n: u64) -> String {
    if n % 5 == 0 { format!("{FIRST_EVEN} notes") } else { "harbor notes".to_string() }
}

/// An index of `shards` shards (`sfx_version` as given, the default otherwise) holding the corpus.
fn build(path: &std::path::Path, shards: usize, sfx_version: Option<u8>) -> ShardedHandle {
    let mut config = serde_json::json!({
        "fields": [
            { "name": "body", "type": "text", "stored": true },
            { "name": "title", "type": "text", "stored": true },
            { "name": "rank", "type": "u64", "indexed": true, "fast": true }
        ],
        "shards": shards
    });
    if let Some(v) = sfx_version {
        config["sfx_version"] = serde_json::json!(v);
    }
    let config: SchemaConfig = serde_json::from_value(config).unwrap();
    let index = ShardedHandle::create(path.to_str().unwrap(), &config).unwrap();
    for half in [0..DOCS / 2, DOCS / 2..DOCS] {
        for n in half {
            index
                .add_document_json(n, &serde_json::json!({ "body": body(n), "title": title(n), "rank": n }))
                .unwrap();
        }
        index.commit().unwrap();
    }
    let (per_shard, total) = index.router_stats().unwrap();
    assert_eq!(total, DOCS, "the router saw every document");
    assert!(
        per_shard.len() == shards && per_shard.iter().all(|&c| c > 0),
        "every shard holds documents, for the test to prove something: {per_shard:?}"
    );
    index
}

/// The node ids a query finds (sorted), or the error it gave.
fn found(index: &ShardedHandle, query: &serde_json::Value) -> Result<BTreeSet<u64>, String> {
    let config: QueryConfig =
        serde_json::from_value(query.clone()).map_err(|e| format!("the filler does not parse: {e}"))?;
    let results = index.search(&config, 1_000, None)?;
    Ok(index.node_ids_of(&results)?.into_iter().collect())
}

fn contains(field: &str, value: &str) -> serde_json::Value {
    serde_json::json!({ "type": "contains", "field": field, "value": value })
}

/// **`disjunction_max` of two `contains` finds the documents of every shard, without an error** (no merge anywhere).
/// Red with the defense, before the fix: an error from shard 1 (« a segment not prepared by this search »); red before the
/// defense too: the documents of the shards past the first were missing.
#[test]
fn a_disjunction_max_of_two_contains_finds_the_documents_of_every_shard() {
    let scratch = common::scratch("dismax-every-shard");
    let query = serde_json::json!({
        "type": "disjunction_max",
        "queries": [contains("body", FIRST_EVEN), contains("body", SECOND_THIRD)]
    });
    let expected: BTreeSet<u64> = (0..DOCS).filter(|n| n % 2 == 0 || n % 3 == 0).collect();
    let mut wrong = Vec::new();
    for shards in [2usize, 3] {
        for sfx_version in [None, Some(3u8)] {
            let label = format!("{shards} shards, sfx_version {sfx_version:?}");
            let index = build(&scratch.path().join(format!("s{shards}-v{sfx_version:?}")), shards, sfx_version);
            // The expected documents are on every shard, the first and the others.
            let holding: BTreeSet<usize> = expected.iter().filter_map(|&n| index.shard_for_node_id(n)).collect();
            assert_eq!(holding.len(), shards, "{label}: the expected documents lie on every shard: {holding:?}");
            match found(&index, &query) {
                Ok(ids) if ids == expected => {}
                Ok(ids) => {
                    let missing: Vec<u64> = expected.difference(&ids).copied().collect();
                    let missing_shards: BTreeSet<usize> =
                        missing.iter().filter_map(|&n| index.shard_for_node_id(n)).collect();
                    let extra: Vec<u64> = ids.difference(&expected).copied().collect();
                    wrong.push(format!(
                        "{label}: no error, but missing {missing:?} (on shards {missing_shards:?}), extra {extra:?}"
                    ));
                }
                Err(e) => wrong.push(format!("{label}: error {e}")),
            }
            index.close().unwrap();
        }
    }
    assert!(wrong.is_empty(), "disjunction_max finds the documents of every shard:\n{}", wrong.join("\n"));
}

/// The kinds of query `build_query` dispatches on, read from its source: the string patterns of the arms of its
/// `match config.query_type.as_str()`, up to the arm `other =>`. Panics if the shape is not found, so that a rewrite
/// of the dispatch is seen here and not taken for « no kind ».
fn query_kinds() -> Vec<String> {
    let source = include_str!("../src/query.rs");
    let start = source.find("pub fn build_query(").expect("lucivy_core/src/query.rs has a `pub fn build_query(`");
    let body = &source[start..];
    let at = body
        .find("match config.query_type.as_str() {")
        .expect("build_query dispatches on `match config.query_type.as_str() {`");
    let mut kinds = Vec::new();
    let mut arm_indent: Option<usize> = None;
    let mut ended = false;
    for line in body[at..].lines().skip(1) {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if arm_indent.is_none() && trimmed.starts_with('"') {
            arm_indent = Some(indent);
        }
        let Some(arm) = arm_indent else { continue };
        if indent != arm {
            continue;
        }
        if trimmed.starts_with("other =>") {
            ended = true;
            break;
        }
        if !trimmed.starts_with('"') {
            continue;
        }
        let pattern = trimmed.split("=>").next().unwrap_or("");
        for alternative in pattern.split('|') {
            if let Some(kind) = alternative.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                kinds.push(kind.to_string());
            }
        }
    }
    assert!(ended, "the dispatch of build_query ends with an arm `other =>`; the parse of its kinds is to redo");
    assert!(!kinds.is_empty(), "no kind of query read in build_query");
    kinds
}

/// Queries of `kind` over the corpus, each a shape the kind takes (`None`: the test cannot fill this kind yet). The
/// variants also go through the wrappers `build_query` builds: several fields (`BestFieldQuery`), an apostrophe (an OR
/// of its two forms), filters (a `BooleanQuery` around the text query), a shared error budget (`ErrorBudgetQuery`).
fn fillers(kind: &str) -> Option<Vec<serde_json::Value>> {
    use serde_json::json;
    let one = |value: serde_json::Value| Some(vec![value]);
    match kind {
        "term" => one(json!({ "type": kind, "field": "body", "value": FIRST_EVEN })),
        "fuzzy" => one(json!({ "type": kind, "field": "body", "value": "brindlewik" })),
        "phrase" => one(json!({ "type": kind, "field": "body", "value": "lantern saltmeadow" })),
        "regex" => one(json!({ "type": kind, "field": "body", "pattern": "brind[a-z]+" })),
        "contains" | "sfx_contains" => Some(vec![
            json!({ "type": kind, "field": "body", "value": "lewick" }),
            json!({ "type": kind, "fields": ["title", "body"], "value": FIRST_EVEN }),
            json!({ "type": kind, "fields": ["title", "body"], "value": "brindlewik", "distance": 1 }),
            json!({ "type": kind, "field": "body", "value": "brindlewik", "distance": 1 }),
            json!({ "type": kind, "field": "body", "value": "brindlewik", "fuzzy_metric": "jaro_winkler" }),
            json!({ "type": kind, "field": "body", "value": "salt.eadow", "regex": true }),
            json!({ "type": kind, "field": "body", "value": "keeper's" }),
            json!({ "type": kind, "field": "body", "value": "lantern",
                    "filters": [{ "field": "rank", "op": "gte", "value": 10 }] }),
        ]),
        "startsWith" => one(json!({ "type": kind, "field": "body", "value": "saltm" })),
        "contains_split" | "sfx_contains_split" => Some(vec![
            json!({ "type": kind, "field": "body", "value": "lewick meadow" }),
            json!({ "type": kind, "field": "body", "value": "brindlewik saltmeadw", "distance": 1, "budget": "flat" }),
            json!({ "type": kind, "field": "body", "value": "brindlewik saltmeadw", "distance": 1, "budget": "window" }),
        ]),
        "startsWith_split" => one(json!({ "type": kind, "field": "body", "value": "brind saltm" })),
        "boolean" => Some(vec![
            json!({ "type": kind, "must": [contains("body", FIRST_EVEN)], "must_not": [contains("body", SECOND_THIRD)] }),
            json!({ "type": kind, "should": [contains("body", FIRST_EVEN), contains("title", FIRST_EVEN)] }),
        ]),
        "parse" => Some(vec![
            json!({ "type": kind, "field": "body", "value": "saltmeadow brindlewick" }),
            json!({ "type": kind, "field": "body", "value": "brindlewick -saltmeadow" }),
            json!({ "type": kind, "fields": ["title", "body"], "value": "brindlewick OR dunmere" }),
        ]),
        "phrase_prefix" => one(json!({ "type": kind, "field": "body", "value": "lantern saltm" })),
        "disjunction_max" => Some(vec![
            json!({ "type": kind, "queries": [contains("body", FIRST_EVEN), contains("body", SECOND_THIRD)] }),
            json!({ "type": kind, "queries": [contains("title", FIRST_EVEN), contains("body", "brindlewik")],
                    "tie_breaker": 0.3 }),
        ]),
        // `MoreLikeThis` keeps a term of the reference text seen at least `min_term_frequency` times in it (2 by
        // default) and in at least `min_doc_frequency` documents (5 by default), counted over every shard by the
        // statistics of the search. `brindlewick` (24 documents) and `saltmeadow` (16) are each twice in the
        // reference: both pass the defaults, and the thresholds at 1 as well; the documents of either are found.
        "more_like_this" => Some(vec![
            json!({ "type": kind, "field": "body", "value": "brindlewick saltmeadow brindlewick saltmeadow" }),
            json!({ "type": kind, "field": "body", "value": "brindlewick saltmeadow brindlewick saltmeadow",
                    "min_doc_frequency": 1, "min_term_frequency": 1 }),
        ]),
        _ => None,
    }
}

/// **Every kind of query finds the same documents on 1 shard and on 3**, without an error; ids compared, not scores.
#[test]
fn every_kind_of_query_finds_the_same_documents_on_one_shard_and_on_three() {
    let scratch = common::scratch("every-kind-across-shards");
    let kinds = query_kinds();
    let unfilled: Vec<&String> = kinds.iter().filter(|k| fillers(k).is_none()).collect();
    assert!(
        unfilled.is_empty(),
        "build_query knows kinds this test cannot fill yet: {unfilled:?}; give each a filler in `fillers`"
    );
    let mut wrong = Vec::new();
    let mut checked = 0usize;
    for sfx_version in [None, Some(3u8)] {
        let one = build(&scratch.path().join(format!("one-v{sfx_version:?}")), 1, sfx_version);
        let three = build(&scratch.path().join(format!("three-v{sfx_version:?}")), 3, sfx_version);
        for kind in &kinds {
            for query in fillers(kind).unwrap() {
                let label = format!("sfx_version {sfx_version:?}, {query}");
                checked += 1;
                match (found(&one, &query), found(&three, &query)) {
                    (Ok(a), Ok(b)) if a.is_empty() => {
                        wrong.push(format!("{label}: finds nothing on 1 shard (3 shards: {b:?}), the filler proves nothing"));
                    }
                    (Ok(a), Ok(b)) if a == b => {}
                    (Ok(a), Ok(b)) => {
                        let missing: Vec<u64> = a.difference(&b).copied().collect();
                        let extra: Vec<u64> = b.difference(&a).copied().collect();
                        wrong.push(format!("{label}: 3 shards miss {missing:?} and add {extra:?}"));
                    }
                    (a, b) => wrong.push(format!("{label}: 1 shard {a:?}, 3 shards {b:?}")),
                }
            }
        }
        one.close().unwrap();
        three.close().unwrap();
    }
    eprintln!("{} kinds read in build_query: {kinds:?}; {checked} queries checked", kinds.len());
    assert!(wrong.is_empty(), "{} of {checked} queries differ between 1 shard and 3:\n{}", wrong.len(), wrong.join("\n"));
}
