//! A long literal does not enumerate every cut of the query into tokens (incident of 22 December 2026, the analysis
//! in `docs/22-12-2026-la-recherche-d-une-longue-chaine/`).
//!
//! A `contains` of a long value built a chain for every way of cutting the value into tokens of the vocabulary — a
//! number exponential in its length, whether a text held that sequence or not. A 48-letter search took a host from
//! 8.9 to 24 GB. Here the corpus is this repository's own source files, whose identifiers cut into chunks the way the
//! incident's index did; one document holds the value across three tokens, ending inside a word, and another the same with
//! one letter changed. The witness counts the chain walk's steps (the `V3_PROFILE` counters) and checks what is
//! found, exact and at distance 1, on an index with positions and on one without.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// The source files of this repository, sorted: a real code corpus, always there, whose identifiers cut into
/// chunks the way the incident's index did.
fn corpus() -> Vec<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect()
}

/// The value cut across three tokens, ending inside a word: `xq<a> <b>.<c>vz`.
fn across_tokens(s: &str) -> String {
    format!("xq{} {}.{}vz", &s[..12], &s[12..25], &s[25..])
}

/// The index of the corpus (documents 10 and up), with the value across tokens (document 1) and the same with one
/// letter changed (document 2).
fn index(name: &str, positions: bool, value: &str) -> (tempfile::TempDir, ShardedHandle) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1,
        "positions": positions,
    }))
    .unwrap();
    let scratch = common::scratch(name);
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for (i, text) in corpus().iter().enumerate() {
        handle.add_document_json(10 + i as u64, &serde_json::json!({"content": text})).unwrap();
    }
    handle.add_document_json(1, &serde_json::json!({"content": format!("before {} after", across_tokens(value))})).unwrap();
    let mut typo: Vec<char> = value.chars().collect();
    typo[18] = if typo[18] == 'q' { 'z' } else { 'q' };
    let typo: String = typo.into_iter().collect();
    handle.add_document_json(2, &serde_json::json!({"content": format!("before {} after", across_tokens(&typo))})).unwrap();
    handle.commit().unwrap();
    (scratch, handle)
}

/// The walk steps of the last search: the chain builder's requested walks plus the chunk chains built.
fn walk_steps(dump: &str) -> u64 {
    let requested = dump
        .lines()
        .find(|l| l.contains("build_chains_from_splits:"))
        .and_then(|l| l.split("| fst ").nth(1))
        .and_then(|r| r.split(' ').next())
        .and_then(|r| r.split('/').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0);
    let chunk_chains = dump
        .lines()
        .find_map(|l| l.trim().strip_prefix("chains: chunk="))
        .and_then(|r| r.split(' ').next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0);
    requested + chunk_chains
}

fn found(handle: &ShardedHandle, value: &str, distance: u8) -> (Vec<u64>, u64) {
    let q: QueryConfig = serde_json::from_value(serde_json::json!({
        "type": "contains", "field": "content", "value": value, "distance": distance,
    }))
    .unwrap();
    ld_lucivy::suffix_fst::briques::profile::reset();
    let hits = handle.search(&q, 20, None).unwrap();
    let steps = walk_steps(&ld_lucivy::suffix_fst::briques::profile::dump());
    let mut ids = handle.node_ids_of(&hits).unwrap();
    ids.sort_unstable();
    (ids, steps)
}

/// `max_steps`: the walk steps allowed. Without positions the index wants only the chains' documents, and takes their
/// union offset by offset: no step at all (954 before, on this corpus). With positions the chains are resolved one by
/// one and still walked; the bound there is the corpus's, not a fix.
/// The profile counters are the process's: the two witnesses run one after the other.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn the_cuts_are_not_enumerated(positions: bool, max_steps: u64) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // Under `LUCIVY_CHAIN_PARITY=1` the index without positions enumerates the chains again to compare: the steps
    // counted are the check's, not the search's.
    let max_steps = if std::env::var("LUCIVY_CHAIN_PARITY").is_ok_and(|v| v == "1") { u64::MAX } else { max_steps };
    // The counters are read once per process: on before the first search.
    std::env::set_var("V3_PROFILE", "1");
    // Words of code glued into one value of 38 letters: every way of cutting it into chunks of the corpus was a
    // chain, before (the incident's index: 2 GB at 40 letters).
    let value = "selfreadertermsvaluestatefieldresultok";
    let (_scratch, handle) = index(&format!("lucivy_long_literal_cuts_{positions}"), positions, value);
    let (exact, steps) = found(&handle, value, 0);
    println!("▸ positions {positions} : exact {exact:?}, {steps} pas");
    assert!(steps <= max_steps, "[check: no-enumeration] {steps} walk steps for a {}-letter literal (positions {positions})", value.len());
    assert!(exact.contains(&1) && !exact.contains(&2), "[check: exact-across-tokens] the value across three tokens, ending inside a word: {exact:?}");
    let (fuzzy, steps) = found(&handle, value, 1);
    println!("▸ positions {positions} : distance 1 {fuzzy:?}, {steps} pas");
    assert!(steps <= max_steps, "[check: no-enumeration-fuzzy] {steps} walk steps at distance 1 (positions {positions})");
    assert!(fuzzy.contains(&1) && fuzzy.contains(&2), "[check: fuzzy-across-tokens] the exact one and the one letter changed: {fuzzy:?}");
}

#[test]
fn a_long_literal_does_not_enumerate_its_cuts_without_positions() {
    the_cuts_are_not_enumerated(false, 0);
}

#[test]
fn a_long_literal_does_not_enumerate_its_cuts_with_positions() {
    the_cuts_are_not_enumerated(true, 20_000);
}

/// **A strict passage through an indentation** (found by the passage comparison, 23 December 2026): on the index with
/// positions, the occurrences anchored on their second token (`second_token_anchored_v3`) built their chunk chains
/// for every way of cutting the run of spaces into the corpus's chunks — 77 walk steps at 16 spaces, 593 702 at 24,
/// 9.9 million at 28, past 10 GB at 32. A chain is now dropped at its first position that no text carries, the check
/// its resolution makes anyway.
#[test]
fn a_strict_passage_through_an_indentation_does_not_enumerate_its_cuts() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("V3_PROFILE", "1");
    let value = format!("converter() {{\n{}value", " ".repeat(24));
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1,
        "positions": true,
    }))
    .unwrap();
    let scratch = common::scratch("lucivy_long_literal_cuts_indentation");
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for (i, text) in corpus().iter().enumerate() {
        handle.add_document_json(10 + i as u64, &serde_json::json!({"content": text})).unwrap();
    }
    handle
        .add_document_json(1, &serde_json::json!({"content": format!("impl S {{\n    fn {value}.map(f) }}\n}}\n")}))
        .unwrap();
    handle.commit().unwrap();
    let q: QueryConfig = serde_json::from_value(serde_json::json!({
        "type": "contains", "field": "content", "value": value, "strict_separators": true,
    }))
    .unwrap();
    ld_lucivy::suffix_fst::briques::profile::reset();
    let hits = handle.search(&q, 20, None).unwrap();
    let steps = walk_steps(&ld_lucivy::suffix_fst::briques::profile::dump());
    let ids = handle.node_ids_of(&hits).unwrap();
    println!("▸ indentation de 24 espaces, stricte, avec positions : {ids:?}, {steps} pas");
    assert!(ids.contains(&1), "[check: found-through-the-indentation] {ids:?}");
    let max_steps = if std::env::var("LUCIVY_CHAIN_PARITY").is_ok_and(|v| v == "1") { u64::MAX } else { 20_000 };
    assert!(steps <= max_steps, "[check: no-enumeration-of-the-indentation] {steps} walk steps");
}
