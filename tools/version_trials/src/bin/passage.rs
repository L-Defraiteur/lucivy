// An index written by one version of lucivy, completed and read by another. Every text is invented.
//   passage create   <dir> <plain|tagged>
//   passage complete <dir> <plain|tagged> <round>     adds, deletes, commits, merges
//   passage read     <dir> <rounds completed> <out>   answers, compared with a naive scan of the texts
use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;
use std::collections::BTreeMap;

const WORDS: [&str; 40] = [
    "heron", "marsh", "willow", "tide", "lantern", "gravel", "ox", "barley", "copper", "thistle", "ferry", "orchard",
    "kiln", "pebble", "saffron", "meadow", "anvil", "juniper", "harbour", "velvet", "quarry", "ember", "sparrow",
    "linen", "cedar", "drift", "plough", "amber", "hollow", "ridge", "moss", "candle", "birch", "tern", "slate",
    "wharf", "clover", "raven", "brook", "flint",
];

fn text(id: u64) -> String {
    let mut x = id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x51_7C_C1_B7;
    let mut next = || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
    let n = 12 + (next() % 30) as usize;
    let mut t: Vec<String> = (0..n).map(|_| WORDS[(next() % 40) as usize].to_string()).collect();
    t.push(format!("mark{id}end"));
    if id % 50 == 7 { t.push("quill under the old bridge".into()); }
    if id == 33 || id == 1033 || id == 2033 { t.push(format!("vanishing{id}word")); }
    t.join(" ")
}

const FIRST: u64 = 600;
const MORE: u64 = 300;

fn base(round: u64) -> u64 { round * 1000 }

/// The documents that must be there after `rounds` completions.
fn truth(rounds: u64) -> BTreeMap<u64, String> {
    let mut m: BTreeMap<u64, String> = (0..FIRST).map(|i| (i, text(i))).collect();
    m.retain(|id, _| id % 13 != 5);
    for r in 1..=rounds {
        for i in 0..MORE { m.insert(base(r) + i, text(base(r) + i)); }
        for id in deleted(r) { m.remove(&id); }
    }
    m
}

/// What completion `r` deletes: documents of the former version, one with a word nothing else holds, and its own.
fn deleted(r: u64) -> Vec<u64> {
    let mut v: Vec<u64> = (0..FIRST).filter(|i| i % 13 != 5 && i % 29 == r).collect();
    v.push(if r == 1 { 33 } else { base(r - 1) + 33 });
    v.extend((0..MORE).filter(|i| i % 17 == 3).map(|i| base(r) + i));
    v
}

fn commit(h: &ShardedHandle, tagged: bool, g: &mut u64) {
    if tagged { *g += 1; h.commit_tagged(*g).expect("commit_tagged"); } else { h.commit().expect("commit"); }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = &a[2];
    match a[1].as_str() {
        "create" => {
            let tagged = a[3] == "tagged";
            let config: SchemaConfig = serde_json::from_value(serde_json::json!({
                "fields": [{ "name": "body", "type": "text", "stored": true }, { "name": "rank", "type": "i64", "stored": true }],
                "sfx_version": 4, "positions": true, "shards": 3
            })).unwrap();
            std::fs::create_dir_all(dir).unwrap();
            let h = ShardedHandle::create(dir, &config).expect("create");
            let mut g = 0;
            for i in 0..FIRST {
                h.add_document_json(i, &serde_json::json!({ "body": text(i), "rank": i as i64 })).unwrap();
                if i % 100 == 99 { commit(&h, tagged, &mut g); }
            }
            for i in (0..FIRST).filter(|i| i % 13 == 5) { h.delete_by_node_id(i).unwrap(); }
            commit(&h, tagged, &mut g);
            h.close().expect("close");
            println!("created: {} documents, generation {g}", h.num_docs());
        }
        "complete" => {
            let tagged = a[3] == "tagged";
            let r: u64 = a[4].parse().unwrap();
            let h = ShardedHandle::open(dir).expect("open");
            let mut g = if tagged { h.tagged_generations().expect("generations").1 } else { 0 };
            for i in 0..MORE {
                let id = base(r) + i;
                h.add_document_json(id, &serde_json::json!({ "body": text(id), "rank": id as i64 })).unwrap();
                if i % 60 == 59 { commit(&h, tagged, &mut g); }
            }
            for id in deleted(r) { h.delete_by_node_id(id).unwrap(); }
            commit(&h, tagged, &mut g);
            let merged = h.compact(1_000_000).expect("compact");
            h.wait_merges_quiet().expect("merges quiet");
            commit(&h, tagged, &mut g);
            h.close().expect("close");
            println!("completed round {r}: {} documents, compact -> {merged}, generation {g}", h.num_docs());
        }
        "read" => {
            let truth = truth(a[3].parse().unwrap());
            let h = ShardedHandle::open(dir).expect("open");
            let mut out = String::new();
            let mut wrong = 0;
            // name, query value: a short word alone, expressions, contents, words only deleted documents held.
            let mut values: Vec<String> = ["ox", "tern", "o", "quill under the old bridge", "copper thistle", "heron marsh", "lantern",
                "mark42end", "mark1042end", "mark2042end", "vanishing33word", "vanishing1033word", "vanishing2033word",
                "mark5end", "mark1003end", "nowhereatall"].iter().map(|s| s.to_string()).collect();
            // Every word pair of three texts, so that the expressions come from real documents.
            for id in [2u64, 1002, 2002] {
                let t = text(id);
                let w: Vec<&str> = t.split(' ').collect();
                values.extend(w.windows(2).take(8).map(|p| p.join(" ")));
            }
            for v in &values {
                let q: QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "body", "value": v })).unwrap();
                let results = h.search(&q, 100_000, None).unwrap_or_else(|e| panic!("search {v:?}: {e}"));
                let mut got: Vec<(u64, u32)> = h.node_ids_of(&results).expect("ids").into_iter().zip(results.iter().map(|r| r.score.to_bits())).collect();
                got.sort();
                let ids: Vec<u64> = got.iter().map(|p| p.0).collect();
                let expected: Vec<u64> = truth.iter().filter(|(_, t)| t.contains(v.as_str())).map(|(id, _)| *id).collect();
                if ids != expected {
                    wrong += 1;
                    let missing: Vec<_> = expected.iter().filter(|i| !ids.contains(i)).take(8).collect();
                    let extra: Vec<_> = ids.iter().filter(|i| !expected.contains(i)).take(8).collect();
                    println!("WRONG {v:?}: {} found, {} expected, missing {missing:?}, in excess {extra:?}", ids.len(), expected.len());
                }
                out.push_str(&format!("{v}\t{}\t{got:?}\n", ids.len()));
            }
            let short: Vec<String> = out.lines().take(12).map(|l| l.split('\t').take(2).collect::<Vec<_>>().join("=")).collect();
            println!("read: {} documents (expected {}), {} questions, {wrong} wrong; {}", h.num_docs(), truth.len(), values.len(), short.join(", "));
            std::fs::write(&a[4], out).unwrap();
            h.close().expect("close");
            if wrong > 0 || h.num_docs() != truth.len() as u64 { std::process::exit(4); }
        }
        other => panic!("unknown command {other}"),
    }
}
