//! **Short keys in a text field of their own** (21 December 2026): a field filled with short keys computed outside
//! lucivy (one per word, 4 to 8 characters, few vowels, separated by spaces), searched by the same mechanics as the
//! full text. What a caller needs to know, measured here on invented keys:
//!
//! 1. where the tokenizer cuts a key that mixes digits and letters;
//! 2. what `contains` finds in such a field (substrings, not tokens);
//! 3. what `term` finds (the whole token);
//! 4. what a distance finds with and without `anchor_start` and `exact_match`, and the `jaro_winkler` metric.
//!
//! Every query's result is printed (`--nocapture`) and asserted, so that the behaviour is written down.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Invented keys, far from any real rule: a few close neighbours, one key inside another, and digits.
const DOCS: [(u64, &str); 7] = [
    (1, "trvl kmbr"),
    (2, "trvls"),
    (3, "prvl"),
    (4, "trvx"),
    (5, "xtrvly"),
    (6, "q7zk"),
    (7, "zzzz"),
];

fn index(name: &str) -> (tempfile::TempDir, ShardedHandle) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "keys", "type": "text", "stored": false}],
        "shards": 1
    }))
    .unwrap();
    let scratch = common::scratch(name);
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for (id, keys) in DOCS {
        handle.add_document_json(id, &serde_json::json!({"keys": keys})).unwrap();
    }
    handle.commit().unwrap();
    (scratch, handle)
}

fn ids(handle: &ShardedHandle, q: serde_json::Value) -> Vec<u64> {
    let config: QueryConfig = serde_json::from_value(q.clone()).unwrap();
    let mut ids = handle.node_ids_of(&handle.search(&config, 20, None).unwrap()).unwrap();
    ids.sort_unstable();
    println!("{q} → {ids:?}");
    ids
}

fn q(kind: &str, value: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut q = serde_json::json!({"type": kind, "field": "keys", "value": value});
    q.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    q
}

#[test]
fn short_keys_behave_as_written_down() {
    let (_scratch, handle) = index("lucivy_short_keys");
    let none = serde_json::json!({});

    // 1. The tokenizer and digits: is « q7zk » one token, or « q », « 7 », « zk »?
    let whole = ids(&handle, q("term", "q7zk", none.clone()));
    let piece = ids(&handle, q("term", "zk", none.clone()));
    println!("▸ digits: term q7zk → {whole:?}, term zk → {piece:?}");

    // 2. `contains` finds substrings: « rvl » is inside 1, 2, 3 and 5.
    let sub = ids(&handle, q("contains", "rvl", none.clone()));
    println!("▸ contains rvl → {sub:?}");

    // 3. `term` finds the whole token: « trvl » is a token of 1 only (2 is « trvls », 5 « xtrvly »).
    let exact = ids(&handle, q("term", "trvl", none.clone()));
    println!("▸ term trvl → {exact:?}");

    // 4. A distance of 1 around « trvl »: 2 (one letter more), 3 (one letter changed at the start), 4 (one changed at
    // the end), 5 (« trvl » inside, two letters more as a token).
    let fuzzy = ids(&handle, q("fuzzy", "trvl", serde_json::json!({"distance": 1})));
    let anchored = ids(&handle, q("contains", "trvl", serde_json::json!({"distance": 1, "anchor_start": true, "exact_match": true})));
    let jaro = ids(&handle, q("fuzzy", "trvl", serde_json::json!({"fuzzy_metric": "jaro_winkler", "min_similarity": 0.85})));
    println!("▸ fuzzy d=1 → {fuzzy:?} ; anchored and exact d=1 → {anchored:?} ; jaro_winkler 0.85 → {jaro:?}");

    // Written down as observed on 21 December 2026 (lucivy 4.6.3).
    // 1. Digits and letters stay one token: « q7zk » is found whole, « zk » is not a token of it.
    assert_eq!(whole, vec![6], "a key mixing digits and letters is one token");
    assert!(piece.is_empty(), "the tokenizer does not cut between digits and letters");
    // 2. `contains` finds substrings, inside a token too.
    assert_eq!(sub, vec![1, 2, 3, 5], "contains finds substrings");
    // 3. `term` finds the whole token only.
    assert_eq!(exact, vec![1], "term finds the whole token");
    // 4. A distance works on substrings, and `anchor_start` with `exact_match` does not narrow it to the whole token:
    // « xtrvly » (5) holds « trvl » inside a longer token and is found by every form; `jaro_winkler` too.
    for (form, found) in [("fuzzy", &fuzzy), ("anchored and exact", &anchored), ("jaro_winkler", &jaro)] {
        assert_eq!(found, &vec![1, 2, 3, 4, 5], "{form}: the neighbours at one edit, and the token that holds the key");
    }
}

/// **The document frequencies of the prescan** (21 December 2026, for an idf over the whole index): `export_stats`
/// prescans a query without scoring it, and its `contains_doc_freqs` gives, per query text, how many documents the
/// query finds. Written down: a `term` counts the documents holding the whole token, a `contains` those holding it as
/// a substring; a `boolean` of `term`s in `should` gives every word's frequency in one call. The key is
/// `<field id>:<lowercased text>` (here `1:trvl`), not the text alone.
#[test]
fn the_prescan_counts_what_the_query_finds() {
    let (_scratch, handle) = index("lucivy_short_keys_prescan");
    let stats = |q: serde_json::Value| {
        let config: QueryConfig = serde_json::from_value(q.clone()).unwrap();
        let s = handle.export_stats(&config).unwrap();
        println!("{q} → total {} ; contains_doc_freqs {:?}", s.total_num_docs, s.contains_doc_freqs);
        s
    };
    // The frequency of `word` in a prescan, whatever the field id in front of it.
    let df = |s: &lucivy_core::bm25_global::ExportableStats, word: &str| -> Option<u64> {
        s.contains_doc_freqs.iter().find(|(k, _)| k.rsplit_once(':').map(|(_, w)| w) == Some(word)).map(|(_, n)| *n)
    };
    let none = serde_json::json!({});
    let term = stats(q("term", "trvl", none.clone()));
    let contains = stats(q("contains", "trvl", none.clone()));
    assert_eq!(term.total_num_docs, DOCS.len() as u64, "total_num_docs is the index's");
    assert_eq!(df(&term, "trvl"), Some(1), "a term counts the whole token only: {:?}", term.contains_doc_freqs);
    assert_eq!(df(&contains, "trvl"), Some(3), "a contains counts the substring: {:?}", contains.contains_doc_freqs);
    let both = stats(serde_json::json!({"type": "boolean", "should": [q("term", "trvl", none.clone()), q("term", "kmbr", none.clone())]}));
    assert_eq!(df(&both, "trvl"), Some(1), "one call, every word: {:?}", both.contains_doc_freqs);
    assert_eq!(df(&both, "kmbr"), Some(1), "one call, every word: {:?}", both.contains_doc_freqs);
}

/// **What a prescan costs** (a measure, `--ignored`): a word in every document of 20 000, against a word in one.
#[test]
#[ignore]
fn measure_the_prescan_of_a_word_in_every_document() {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "keys", "type": "text", "stored": false}],
        "shards": 4
    }))
    .unwrap();
    let scratch = common::scratch("lucivy_short_keys_prescan_cost");
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for i in 0..20_000u64 {
        let rare = if i == 7 { " qzvx" } else { "" };
        handle.add_document_json(i, &serde_json::json!({"keys": format!("lntrn wv{} sltt{}", i % 97, rare)})).unwrap();
    }
    handle.commit().unwrap();
    for word in ["lntrn", "qzvx"] {
        let config: QueryConfig = serde_json::from_value(q("term", word, serde_json::json!({}))).unwrap();
        handle.export_stats(&config).unwrap();
        let t = std::time::Instant::now();
        let mut df = 0;
        for _ in 0..20 {
            df = handle
                .export_stats(&config)
                .unwrap()
                .contains_doc_freqs
                .iter()
                .find(|(k, _)| k.rsplit_once(':').map(|(_, w)| w) == Some(word))
                .map(|(_, n)| *n)
                .unwrap_or(0);
        }
        println!("MESURE pré-balayage de « {word} » : {df} documents sur 20 000, {:.3} ms par appel", t.elapsed().as_secs_f64() * 1000.0 / 20.0);
    }
}
