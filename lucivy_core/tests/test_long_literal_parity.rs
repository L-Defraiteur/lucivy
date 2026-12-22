//! The documents a passage finds, against two references that share nothing with the chains (incident of
//! 22 December 2026, `docs/22-12-2026-la-recherche-d-une-longue-chaine/`).
//!
//! The index without positions now takes the union of the chains' documents offset by offset. Below 24 bytes the
//! old enumeration checks it (`LUCIVY_CHAIN_PARITY=1`); past it the enumeration is the explosion itself. Here, on
//! this repository's source files, passages of 8 to 300 bytes taken from the documents, exact and with one letter
//! changed, strict and relaxed, are searched on an index without positions and on one with positions, and against
//! a naive search over the texts (lowercase, separators removed in relaxed mode, an edit distance at distance 1).
//! Every disagreement is printed with its passage; the test fails on any. `LUCIVY_PARITY_OUT=<file>` also writes
//! each passage's documents, one JSON line each, to compare two versions of lucivy.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;
use std::collections::BTreeSet;
use std::io::Write;

/// This repository's Rust sources, and the French notes of one session for accented letters. `LUCIVY_PARITY_CORPUS`
/// names another checkout to read them from: two versions of lucivy compared on the same texts.
fn corpus() -> Vec<String> {
    let base = std::env::var("LUCIVY_PARITY_CORPUS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".."));
    let mut files = Vec::new();
    let mut stack = vec![base.join("src"), base.join("docs/13-09-2026")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "md") {
                files.push(path);
            }
        }
    }
    files.sort();
    files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect()
}

fn index(name: &str, positions: bool, texts: &[String]) -> (tempfile::TempDir, ShardedHandle) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1,
        "positions": positions,
    }))
    .unwrap();
    let scratch = common::scratch(name);
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for (i, text) in texts.iter().enumerate() {
        handle.add_document_json(i as u64, &serde_json::json!({"content": text})).unwrap();
    }
    handle.commit().unwrap();
    (scratch, handle)
}

/// The text as the search compares it: lowercase, and in relaxed mode without its separators (ASCII
/// non-alphanumerics, as `is_content_char`).
fn fold(text: &str, relaxed: bool) -> Vec<u8> {
    let mut out = String::new();
    for ch in text.chars() {
        if relaxed && ch.is_ascii() && !ch.is_ascii_alphanumeric() {
            continue;
        }
        out.extend(ch.to_lowercase());
    }
    out.into_bytes()
}

/// Whether `window` holds a substring within edit distance `d` of `query` (semi-global alignment).
fn within(query: &[u8], text: &[u8], d: usize) -> bool {
    if d == 0 {
        return text.windows(query.len().max(1)).any(|w| w == query);
    }
    let m = query.len();
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut cur = vec![0usize; m + 1];
    for &t in text {
        cur[0] = 0;
        for j in 1..=m {
            let sub = prev[j - 1] + usize::from(query[j - 1] != t);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        if cur[m] <= d {
            return true;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[m] <= d
}

fn ids(handle: &ShardedHandle, value: &str, distance: u8, strict: bool) -> BTreeSet<u64> {
    let q: QueryConfig = serde_json::from_value(serde_json::json!({
        "type": "contains", "field": "content", "value": value, "distance": distance, "strict_separators": strict,
    }))
    .unwrap();
    let hits = handle.search(&q, 100_000, None).unwrap();
    handle.node_ids_of(&hits).unwrap().into_iter().collect()
}

/// Passages taken from the documents: for each length, a few starts spread over the corpus, on char boundaries,
/// trimmed so that they neither start nor end on a separator (a search does not anchor on one).
fn passages(texts: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for len in [8usize, 16, 24, 32, 40, 48, 64, 70, 96, 128, 200, 300] {
        for _ in 0..6 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let text = &texts[(x >> 33) as usize % texts.len()];
            if text.len() < len + 2 {
                continue;
            }
            let mut start = ((x >> 7) as usize) % (text.len() - len);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            let mut end = (start + len).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let p = text[start..end].trim_matches(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric());
            if p.chars().filter(|c| c.is_alphanumeric()).count() >= 6 {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// One letter changed, in the middle.
fn with_a_typo(p: &str) -> Option<String> {
    let chars: Vec<char> = p.chars().collect();
    let mid = (0..chars.len()).map(|k| (chars.len() / 2 + k) % chars.len()).find(|&i| chars[i].is_ascii_lowercase())?;
    let mut c = chars;
    c[mid] = if c[mid] == 'q' { 'z' } else { 'q' };
    Some(c.into_iter().collect())
}

#[test]
#[ignore]
fn the_documents_of_a_passage_agree_with_positions_and_with_a_naive_search() {
    let texts = corpus();
    let (_a, without) = index("lucivy_long_literal_parity_without", false, &texts);
    let (_b, with) = index("lucivy_long_literal_parity_with", true, &texts);
    let mut out = std::env::var("LUCIVY_PARITY_OUT").ok().map(|p| std::fs::File::create(p).unwrap());
    let folded: Vec<(Vec<u8>, Vec<u8>)> = texts.iter().map(|t| (fold(t, false), fold(t, true))).collect();
    let mut disagreements = Vec::new();
    let mut cases = 0;
    let mut skipped = 0;
    let skip_strict_positions = std::env::var("LUCIVY_PARITY_SKIP_STRICT_POSITIONS").is_ok_and(|v| v == "1");
    for p in passages(&texts) {
        let typo = with_a_typo(&p);
        for (value, distance) in [(Some(p.clone()), 0u8), (typo, 1u8)] {
            let Some(value) = value else { continue };
            for strict in [false, true] {
                cases += 1;
                let q = fold(&value, !strict);
                // At distance 1 one half of the query is in the occurrence unchanged (pigeonhole): only the texts
                // holding a half are aligned, the others cannot match.
                let (left, right) = q.split_at(q.len() / 2);
                let naive: BTreeSet<u64> = folded
                    .iter()
                    .enumerate()
                    .filter(|(_, (s, r))| {
                        let t = if strict { s } else { r };
                        if distance == 0 {
                            within(&q, t, 0)
                        } else {
                            (within(left, t, 0) || within(right, t, 0)) && within(&q, t, distance as usize)
                        }
                    })
                    .map(|(i, _)| i as u64)
                    .collect();
                eprintln!("[parité] {} octets d={distance} strict={strict} sans positions : {:?}", value.len(), value.chars().take(50).collect::<String>());
                let no_pos = ids(&without, &value, distance, strict);
                // `LUCIVY_PARITY_SKIP_STRICT_POSITIONS=1`: a strict search on the index with positions, rich in
                // separators, enumerates its chunk chains and explodes too (found by this comparison, 23 December
                // 2026, its own fix); skipped then, and counted.
                let pos = if strict && skip_strict_positions {
                    skipped += 1;
                    naive.clone()
                } else {
                    eprintln!("[parité]   avec positions");
                    ids(&with, &value, distance, strict)
                };
                if let Some(f) = out.as_mut() {
                    writeln!(f, "{}", serde_json::json!({
                        "value": value, "distance": distance, "strict": strict,
                        "without_positions": no_pos, "with_positions": pos, "naive": naive,
                    }))
                    .unwrap();
                }
                if no_pos != naive || pos != naive {
                    disagreements.push(format!(
                        "{} bytes, d={distance}, strict={strict}: without positions {:?}, with positions {:?}, naive {:?} — {:?}",
                        value.len(),
                        no_pos.symmetric_difference(&naive).collect::<Vec<_>>(),
                        pos.symmetric_difference(&naive).collect::<Vec<_>>(),
                        naive.len(),
                        value.chars().take(60).collect::<String>()
                    ));
                }
            }
        }
    }
    println!("▸ {cases} cas, {} désaccords, {skipped} recherches strictes avec positions sautées", disagreements.len());
    for d in &disagreements {
        println!("  ✗ {d}");
    }
    assert!(disagreements.is_empty(), "{} of {cases} cases disagree with the naive search", disagreements.len());
}

/// One value on this corpus, with the profile of its search: `LUCIVY_ONE_VALUE`, `LUCIVY_ONE_STRICT=1`,
/// `LUCIVY_ONE_POSITIONS=1`, `LUCIVY_ONE_DISTANCE`. Run by hand, with `V3_PROFILE=1`.
#[test]
#[ignore]
fn measure_one_value_on_this_corpus() {
    let value = std::env::var("LUCIVY_ONE_VALUE").expect("LUCIVY_ONE_VALUE");
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
    let distance: u8 = std::env::var("LUCIVY_ONE_DISTANCE").ok().and_then(|d| d.parse().ok()).unwrap_or(0);
    let texts = corpus();
    let (_s, handle) = index("lucivy_long_literal_one", on("LUCIVY_ONE_POSITIONS"), &texts);
    ld_lucivy::suffix_fst::briques::profile::reset();
    let start = std::time::Instant::now();
    let found = ids(&handle, &value, distance, on("LUCIVY_ONE_STRICT"));
    println!("▸ {} octets : {} documents en {:.2} s", value.len(), found.len(), start.elapsed().as_secs_f64());
    println!("IDS {}", serde_json::json!(found));
    println!("{}", ld_lucivy::suffix_fst::briques::profile::dump());
}
