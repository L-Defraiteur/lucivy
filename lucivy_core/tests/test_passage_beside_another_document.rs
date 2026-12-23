//! **A passage held word for word by a document is found, whatever other document sits beside it** (23 December
//! 2026, the passages' loss).
//!
//! On an index without positions, a relaxed `contains` (separators ignored) of a passage found its document alone,
//! and lost it as soon as one other document brought a longer word that also starts the rest of the passage: the word
//! chains took, at each rest of the query, the length of the longest next word only (`next_token_groups`, the word
//! pipeline), so the shorter one, the one the text spells, was never followed. `as` beside `ast`, `1` beside `10`,
//! `texte` beside `textes`. The chunk chains had the same defect until 23 August 2026 (one branch per consumed
//! group). The texts here are invented, each built on that shape; the same loss in 4.6.3.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Whether `passage` finds the document `own` (node 1), with `other` (node 2) indexed beside it if given.
fn found(own: &str, other: Option<&str>, passage: &str, positions: bool, strict: bool) -> bool {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1, "sfx_version": 4, "positions": positions,
    }))
    .unwrap();
    let scratch = common::scratch(&format!("lucivy_passage_beside_{positions}_{strict}_{}", other.is_some()));
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    handle.add_document_json(1, &serde_json::json!({"content": own})).unwrap();
    if let Some(o) = other {
        handle.add_document_json(2, &serde_json::json!({"content": o})).unwrap();
    }
    handle.commit().unwrap();
    let q: QueryConfig = serde_json::from_value(serde_json::json!({
        "type": "contains", "field": "content", "value": passage, "distance": 0, "strict_separators": strict,
    }))
    .unwrap();
    handle.node_ids_of(&handle.search(&q, 10, None).unwrap()).unwrap().contains(&1)
}

/// (the passage's document, the other document, the passage): invented, each a shorter word that a longer one of the
/// other document also starts.
const PAIRS: [(&str, &str, &str); 3] = [
    ("fn pick_one() {\n    // keep as the window grows\n}\n", "AST,", "p as the win"),
    ("let budget = limit(), 1_000, None);\n", "10]", "t(), 1_000, Non"),
    ("    let reply = ask(&texte_socket, \"Hello\")?;\n", "textes\"", "k(&texte_socket, \"Hel"),
];

#[test]
fn a_passage_is_found_beside_a_document_with_a_longer_word() {
    let mut lost = Vec::new();
    for (n, (own, other, passage)) in PAIRS.iter().enumerate() {
        assert!(own.contains(passage), "pair {n}: the passage is in its document");
        assert!(found(own, None, passage, false, false), "[check: found-alone] pair {n} alone must be found");
        let without = found(own, Some(other), passage, false, false);
        let with = found(own, Some(other), passage, true, false);
        println!("▸ paire {n} : avec l'autre document, sans positions {without}, avec positions {with}");
        if !without || !with {
            lost.push(n);
        }
    }
    assert!(lost.is_empty(), "[check: found-beside-a-longer-word] pairs lost beside another document: {lost:?}");
}

#[test]
fn a_strict_passage_is_found_beside_a_document_with_a_longer_word() {
    for (n, (own, other, passage)) in PAIRS.iter().enumerate() {
        for positions in [false, true] {
            assert!(
                found(own, Some(other), passage, positions, true),
                "[check: strict-beside-a-longer-word] pair {n}, positions {positions}"
            );
        }
    }
}
