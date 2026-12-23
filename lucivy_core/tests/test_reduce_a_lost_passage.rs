//! **Reduce a lost passage to invented text** (23 December 2026). A passage held word for word by a document, found
//! when the document is alone in an index without positions and lost when one other document sits beside it, is cut
//! down while the loss stays: the other document, then the passage's own document around it, then the passage. Each
//! word is then replaced by an invented one of the same shape, kept only if the loss stays. The pairs are read from
//! `LUCIVY_PAIRS_FILE` (a JSON list of `{passage, own, other}`) and the result written to `LUCIVY_REDUCED_OUT`; neither
//! is in the repository, and only invented text should come out of it. Run by hand:
//! `cargo test --release -p lucivy-core --test test_reduce_a_lost_passage -- --ignored --nocapture`.

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Whether `passage` is found in an index without positions of `own` (node 1), and `other` (node 2) if given.
fn found(own: &str, other: Option<&str>, passage: &str) -> bool {
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{"name": "content", "type": "text", "stored": true}],
        "shards": 1, "sfx_version": 4, "positions": false,
    }))
    .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let handle = ShardedHandle::create(scratch.path().to_str().unwrap(), &config).unwrap();
    handle.add_document_json(1, &serde_json::json!({"content": own})).unwrap();
    if let Some(o) = other {
        handle.add_document_json(2, &serde_json::json!({"content": o})).unwrap();
    }
    handle.commit().unwrap();
    let q: QueryConfig = serde_json::from_value(serde_json::json!({
        "type": "contains", "field": "content", "value": passage, "distance": 0,
    }))
    .unwrap();
    handle.node_ids_of(&handle.search(&q, 10, None).unwrap()).unwrap().contains(&1)
}

/// The loss: the passage is in its document, found alone, and lost beside the other one.
fn lost(own: &str, other: &str, passage: &str) -> bool {
    !passage.is_empty() && own.contains(passage) && found(own, None, passage) && !found(own, Some(other), passage)
}

/// Delete ranges of chars of `s` (by halving sizes) while `keep(candidate)` holds.
fn shrink(mut s: Vec<char>, keep: &dyn Fn(&str) -> bool) -> Vec<char> {
    let mut size = (s.len() / 2).max(1);
    loop {
        let mut start = 0;
        while start < s.len() {
            let end = (start + size).min(s.len());
            let mut tried = s.clone();
            tried.drain(start..end);
            if keep(&tried.iter().collect::<String>()) {
                s = tried;
            } else {
                start = end;
            }
        }
        if size == 1 {
            return s;
        }
        size /= 2;
    }
}

/// An invented word of the same shape as `w` (letters for letters, digits for digits, case kept), the same for the
/// same word.
fn invented(w: &str, salt: u64) -> String {
    let mut x = salt ^ w.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    w.chars()
        .map(|c| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let r = (x >> 33) as u8;
            if c.is_ascii_digit() {
                (b'0' + r % 10) as char
            } else if c.is_ascii_uppercase() {
                (b'A' + r % 26) as char
            } else if c.is_ascii_lowercase() {
                (b'a' + r % 26) as char
            } else {
                c
            }
        })
        .collect()
}

#[derive(serde::Deserialize)]
struct Pair {
    passage: String,
    own: String,
    other: String,
}

#[test]
#[ignore]
fn reduce_each_lost_passage_to_invented_text() {
    let pairs: Vec<Pair> =
        serde_json::from_str(&std::fs::read_to_string(std::env::var("LUCIVY_PAIRS_FILE").expect("LUCIVY_PAIRS_FILE")).unwrap())
            .unwrap();
    let mut out = Vec::new();
    for (n, p) in pairs.iter().enumerate() {
        if !lost(&p.own, &p.other, &p.passage) {
            println!("▸ paire {n} : pas perdue ici, laissée");
            continue;
        }
        let passage = p.passage.clone();
        // The other document, then the passage's own document around it, then the passage.
        let other: String = shrink(p.other.chars().collect(), &|o| lost(&p.own, o, &passage)).into_iter().collect();
        let own: String = shrink(p.own.chars().collect(), &|w| lost(w, &other, &passage)).into_iter().collect();
        let mut passage: String = passage;
        loop {
            let shorter_start: String = passage.chars().skip(1).collect();
            let shorter_end: String = passage.chars().take(passage.chars().count().saturating_sub(1)).collect();
            if lost(&own, &other, &shorter_start) {
                passage = shorter_start;
            } else if lost(&own, &other, &shorter_end) {
                passage = shorter_end;
            } else {
                break;
            }
        }
        // Each word replaced by an invented one, kept if the loss stays.
        let (mut own, mut other, mut passage) = (own, other, passage);
        let mut words: Vec<String> = [own.as_str(), other.as_str()]
            .iter()
            .flat_map(|t| t.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string))
            .collect();
        words.sort();
        words.dedup();
        let (mut kept, mut replaced) = (0, 0);
        for w in &words {
            let new = invented(w, n as u64 + 1);
            let swap = |t: &str| -> String {
                // Whole words only.
                let mut res = String::new();
                let mut cur = String::new();
                for c in t.chars() {
                    if c.is_ascii_alphanumeric() {
                        cur.push(c);
                    } else {
                        res.push_str(if cur == *w { &new } else { &cur });
                        cur.clear();
                        res.push(c);
                    }
                }
                res.push_str(if cur == *w { &new } else { &cur });
                res
            };
            let (o2, x2, p2) = (swap(&own), swap(&other), swap(&passage));
            if lost(&o2, &x2, &p2) {
                own = o2;
                other = x2;
                passage = p2;
                replaced += 1;
            } else {
                kept += 1;
            }
        }
        println!(
            "▸ paire {n} : passage {} car., son document {} car., l'autre {} car. ; {replaced} mots inventés, {kept} gardés",
            passage.chars().count(),
            own.chars().count(),
            other.chars().count()
        );
        out.push(serde_json::json!({"passage": passage, "own": own, "other": other, "kept_words": kept}));
    }
    std::fs::write(std::env::var("LUCIVY_REDUCED_OUT").expect("LUCIVY_REDUCED_OUT"), serde_json::to_string_pretty(&out).unwrap()).unwrap();
}
