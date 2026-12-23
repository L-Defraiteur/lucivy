//! **Every passage copied from a document finds that document** (23 December 2026, the passages' loss): random
//! invented texts, a seed written down, built on the cases that lost documents — a word that starts another one at
//! several lengths (`ab`, `abc`, `abcd`), digits cut by `_` beside shorter numbers, words glued to a separator,
//! accented letters. Passages of 10 to 300 bytes are copied from the documents and searched with `contains` at
//! distance 0, relaxed and strict, on an index without positions and on one with positions: each must return the
//! document it was copied from, and every document a plain scan of the texts finds (lowercase, ASCII separators
//! removed when they are ignored). `LUCIVY_RANDOM_SEED` replays another seed.

mod common;

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// An invented vocabulary where words start other words: each stem with growing tails, numbers cut by `_` beside
/// their prefixes, accented forms.
fn vocabulary(rng: &mut Rng) -> Vec<String> {
    let letters: Vec<char> = "bcdfghjklmnpqrstvwxz".chars().collect();
    let vowels: Vec<char> = "aeiouy".chars().collect();
    let mut words = Vec::new();
    for _ in 0..60 {
        let mut stem = String::new();
        for _ in 0..1 + rng.below(3) {
            stem.push(letters[rng.below(letters.len())]);
            stem.push(vowels[rng.below(vowels.len())]);
        }
        words.push(stem.clone());
        let mut longer = stem.clone();
        for _ in 0..1 + rng.below(3) {
            longer.push(letters[rng.below(letters.len())]);
            words.push(longer.clone());
        }
        if rng.below(4) == 0 {
            words.push(format!("{stem}é"));
            words.push(format!("{stem}ées"));
        }
    }
    for _ in 0..15 {
        let n = 1 + rng.below(9);
        words.push(n.to_string());
        words.push(format!("{n}0"));
        words.push(format!("{n}_000"));
    }
    words
}

fn document(rng: &mut Rng, words: &[String]) -> String {
    let seps = [" ", " ", " ", "_", "(", ") ", ", ", ".", "\n    ", "\n        ", "::", "\"", " = "];
    let mut out = String::new();
    for _ in 0..20 + rng.below(60) {
        out.push_str(&words[rng.below(words.len())]);
        out.push_str(seps[rng.below(seps.len())]);
    }
    out
}

/// A passage of `document`, on char boundaries, starting and ending on content.
fn passage(rng: &mut Rng, doc: &str) -> Option<String> {
    let len = 10 + rng.below(290);
    if doc.len() < len + 2 {
        return None;
    }
    let mut start = rng.below(doc.len() - len);
    while !doc.is_char_boundary(start) {
        start += 1;
    }
    let mut end = (start + len).min(doc.len());
    while !doc.is_char_boundary(end) {
        end -= 1;
    }
    let p = doc[start..end].trim_matches(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric());
    (p.chars().filter(|c| c.is_alphanumeric()).count() >= 4).then(|| p.to_string())
}

/// The text as the search compares it: lowercase, and without ASCII separators when they are ignored.
fn fold(text: &str, relaxed: bool) -> String {
    text.chars().filter(|c| !relaxed || !c.is_ascii() || c.is_ascii_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn index(positions: bool, docs: &[String]) -> (tempfile::TempDir, ShardedHandle) {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 2, "sfx_version": 4, "positions": positions,
    }))
    .unwrap();
    let scratch = common::scratch(&format!("lucivy_random_passages_{positions}"));
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    for (i, d) in docs.iter().enumerate() {
        handle.add_document_json(i as u64, &serde_json::json!({"content": d})).unwrap();
    }
    handle.commit().unwrap();
    (scratch, handle)
}

#[test]
fn every_copied_passage_finds_its_document() {
    let seed: u64 = std::env::var("LUCIVY_RANDOM_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x5eed_2312);
    let mut rng = Rng(seed);
    let words = vocabulary(&mut rng);
    let docs: Vec<String> = (0..400).map(|_| document(&mut rng, &words)).collect();
    let mut passages = Vec::new();
    while passages.len() < 120 {
        let d = rng.below(docs.len());
        if let Some(p) = passage(&mut rng, &docs[d]) {
            passages.push((d as u64, p));
        }
    }
    let mut lost = Vec::new();
    for positions in [false, true] {
        let (_s, handle) = index(positions, &docs);
        for strict in [false, true] {
            for (n, (d, p)) in passages.iter().enumerate() {
                let q: QueryConfig = serde_json::from_value(serde_json::json!({
                    "type": "contains", "field": "content", "value": p, "distance": 0, "strict_separators": strict,
                }))
                .unwrap();
                let start = std::time::Instant::now();
                let ids = handle.node_ids_of(&handle.search(&q, 1000, None).unwrap()).unwrap();
                let took = start.elapsed();
                // A bound per query: the long-literal incident's shape would take seconds and gigabytes here.
                assert!(took.as_secs_f64() < 2.0, "[check: bounded-time] passage {n}, positions {positions}, strict {strict}: {took:?}");
                let fp = fold(p, !strict);
                let scan: Vec<u64> =
                    docs.iter().enumerate().filter(|(_, t)| fold(t, !strict).contains(&fp)).map(|(i, _)| i as u64).collect();
                let missing: Vec<u64> = scan.iter().filter(|i| !ids.contains(i)).copied().collect();
                if !ids.contains(d) || !missing.is_empty() {
                    lost.push(format!(
                        "passage {n} ({} bytes), positions {positions}, strict {strict}: own found {}, missing beside the scan {missing:?}",
                        p.len(),
                        ids.contains(d)
                    ));
                }
            }
        }
    }
    println!("▸ graine {seed:#x} : {} passages, 4 façons, {} perdus", passages.len(), lost.len());
    for l in lost.iter().take(10) {
        println!("  ✗ {l}");
    }
    assert!(lost.is_empty(), "[check: every-passage-finds-its-document] seed {seed:#x}: {} lost", lost.len());
}
