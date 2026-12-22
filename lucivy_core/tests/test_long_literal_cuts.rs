//! A long literal does not enumerate every cut of the query into tokens (incident of 22 December 2026, the analysis
//! in `docs/22-12-2026-la-recherche-d-une-longue-chaine/`).
//!
//! A `contains` of a long value built a chain for every way of cutting the value into tokens of the vocabulary — a
//! number exponential in its length, whether a text held that sequence or not. A 48-letter search took a host from
//! 8.9 to 24 GB. Here the vocabulary holds every piece of one to three letters of an invented string, so that every
//! cut exists; one document holds the string across three tokens, ending inside a word, and another the same with
//! one letter changed. The witness counts the chain walk's steps (the `V3_PROFILE` counters) and checks what is
//! found, exact and at distance 1, on an index with positions and on one without.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// An invented string of `n` letters, the same at every run (a fixed linear congruential sequence).
fn invented(n: usize) -> String {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (b'a' + ((x >> 33) % 26) as u8) as char
        })
        .collect()
}

/// The string across three tokens, ending inside a word: `xq<a> <b>.<c>vz`.
fn across_tokens(s: &str) -> String {
    format!("xq{} {}.{}vz", &s[..9], &s[9..16], &s[16..])
}

/// The index, with every piece of one to three letters of `s` as a token, a long word that makes the chunk chains
/// walk, the string across tokens (document 1) and the same with one letter changed (document 2).
fn index(name: &str, positions: bool, s: &str) -> (tempfile::TempDir, ShardedHandle) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1,
        "positions": positions,
    }))
    .unwrap();
    let scratch = common::scratch(name);
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    let mut pieces = Vec::new();
    for len in 1..=3 {
        for start in 0..=s.len() - len {
            pieces.push(s[start..start + len].to_string());
        }
    }
    let long_word = invented(300);
    let mut id = 10u64;
    for round in 0..8 {
        let shift = round * 7 % pieces.len();
        pieces.rotate_left(shift);
        let text = format!("{} {long_word}", pieces.join(" "));
        handle.add_document_json(id, &serde_json::json!({"content": text})).unwrap();
        id += 1;
    }
    handle.add_document_json(1, &serde_json::json!({"content": format!("before {} after", across_tokens(s))})).unwrap();
    let mut typo: Vec<char> = s.chars().collect();
    typo[12] = if typo[12] == 'e' { 'o' } else { 'e' };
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

fn the_cuts_are_not_enumerated(positions: bool) {
    // The counters are read once per process: on before the first search.
    std::env::set_var("V3_PROFILE", "1");
    let s = invented(22);
    let (_scratch, handle) = index(&format!("lucivy_long_literal_cuts_{positions}"), positions, &s);
    let value = format!("{}{}{}", &s[..9], &s[9..16], &s[16..]);
    let (exact, steps) = found(&handle, &value, 0);
    println!("▸ positions {positions} : exact {exact:?}, {steps} pas");
    assert!(steps < 5_000, "[check: no-enumeration] {steps} walk steps for a 22-letter literal (positions {positions})");
    assert_eq!(exact, vec![1], "[check: exact-across-tokens] the string across three tokens, ending inside a word");
    let (fuzzy, steps) = found(&handle, &value, 1);
    println!("▸ positions {positions} : distance 1 {fuzzy:?}, {steps} pas");
    assert!(steps < 5_000, "[check: no-enumeration-fuzzy] {steps} walk steps at distance 1 (positions {positions})");
    assert_eq!(fuzzy, vec![1, 2], "[check: fuzzy-across-tokens] the exact one and the one letter changed");
}

#[test]
fn a_long_literal_does_not_enumerate_its_cuts_without_positions() {
    the_cuts_are_not_enumerated(false);
}

#[test]
fn a_long_literal_does_not_enumerate_its_cuts_with_positions() {
    the_cuts_are_not_enumerated(true);
}
