//! **Twenty writers on one index**: how many documents per second a sharded
//! index takes when twenty threads write to it at once through the public path
//! (`ShardedHandle::add_document_json`), and how long each caller waits.
//!
//! For every form (shard count x commit mode) the example builds a fresh
//! index in a temporary folder, starts the writers together, and prints one
//! line:
//!
//! ```text
//! shards=4 mode=a docs/s=… add p50/p99/max=… commit p50/p99/max=… commits=… final=… found=N/N spot=S/S
//! ```
//!
//! - mode `a`: every writer commits itself every `TW_COMMIT_EVERY` documents;
//! - mode `b`: one committer thread commits every `TW_COMMIT_MS` milliseconds,
//!   the writers never commit.
//!
//! `docs/s` counts from the start of the writers to the end of the last
//! (final) commit, so every document counted is durable. `add` is the time one
//! `add_document_json` call held its caller, `commit` the time one `commit`
//! held its caller (the final commit is shown apart, as `final`). At the end
//! the index is closed and reopened, and every document is looked for: one
//! search for a word every document carries must return each `_node_id`
//! exactly once (`found`), and `TW_SPOT` documents taken at random must each
//! be found alone by their own key word (`spot`).
//!
//! The texts are made from a few invented syllables: no real corpus, nothing
//! read from the disk.
//!
//! Knobs (environment):
//! - `TW_WRITERS` (20), `TW_DOCS_PER_WRITER` (5000), `TW_WORDS` (40, words per
//!   document, ±50 %);
//! - `TW_SHARDS` (`1,4,20`), `TW_MODES` (`a,b`);
//! - `TW_COMMIT_EVERY` (500, mode a), `TW_COMMIT_MS` (200, mode b);
//! - `TW_WRITER_THREADS`: indexing threads of each shard's writer. Default: the
//!   machine's cores minus two, split between the shards (at least 1, at most
//!   16), so that every form indexes with the same number of threads in all;
//! - `TW_DIR`: the folder under which the temporary indexes are made (default:
//!   the system's temporary folder); `TW_SPOT` (200).
//!
//! ```text
//! cargo run --release -p lucivy-core --example twenty_writers
//! TW_SHARDS=4 TW_MODES=b TW_DOCS_PER_WRITER=20000 cargo run --release -p lucivy-core --example twenty_writers
//! ```

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;

/// Invented syllables: their words never contain `q` or `x`, so the key words
/// (`qx…`) and the marker word cannot be made by chance.
const SYLLABLES: [&str; 16] = [
    "ka", "lo", "mir", "ten", "vos", "ul", "dra", "pe", "sin", "gor", "fa", "zu", "bel", "tri", "on", "wim",
];

/// A word every document carries.
const MARKER: &str = "qxmarkerword";

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn env_list(name: &str, default: &str) -> Vec<String> {
    std::env::var(name)
        .unwrap_or_else(|_| default.to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A small deterministic generator (xorshift64*), one per writer.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// The key word of a document: `qx` and its id in seven letters, fixed width,
/// so that no key is the prefix of another.
fn key_word(id: u64) -> String {
    let mut letters = [b'a'; 7];
    let mut v = id;
    for slot in letters.iter_mut().rev() {
        *slot = b'a' + (v % 26) as u8;
        v /= 26;
    }
    format!("qx{}", std::str::from_utf8(&letters).unwrap())
}

fn make_text(rng: &mut Rng, id: u64, words: usize) -> String {
    let n = words / 2 + rng.below(words as u64 + 1) as usize;
    let mut text = String::with_capacity(n * 8 + 32);
    for i in 0..n {
        if i > 0 {
            text.push(' ');
        }
        let syllables = 1 + rng.below(3);
        for _ in 0..syllables {
            text.push_str(SYLLABLES[rng.below(SYLLABLES.len() as u64) as usize]);
        }
    }
    text.push(' ');
    text.push_str(MARKER);
    text.push(' ');
    text.push_str(&key_word(id));
    text
}

/// p50, p99 and max of a list of durations in nanoseconds.
fn stats(values: &mut [u64]) -> (u64, u64, u64) {
    if values.is_empty() {
        return (0, 0, 0);
    }
    values.sort_unstable();
    let at = |p: f64| values[((p * (values.len() - 1) as f64).round() as usize).min(values.len() - 1)];
    (at(0.50), at(0.99), *values.last().unwrap())
}

fn fmt_ns(ns: u64) -> String {
    if ns < 1_000 {
        format!("{ns}ns")
    } else if ns < 1_000_000 {
        format!("{:.1}µs", ns as f64 / 1e3)
    } else if ns < 1_000_000_000 {
        format!("{:.1}ms", ns as f64 / 1e6)
    } else {
        format!("{:.2}s", ns as f64 / 1e9)
    }
}

fn fmt_stats(values: &mut [u64]) -> String {
    let (p50, p99, max) = stats(values);
    format!("{}/{}/{}", fmt_ns(p50), fmt_ns(p99), fmt_ns(max))
}

fn term(word: &str) -> QueryConfig {
    QueryConfig {
        query_type: "term".into(),
        field: Some("body".into()),
        value: Some(word.into()),
        ..Default::default()
    }
}

struct Settings {
    writers: usize,
    docs_per_writer: usize,
    words: usize,
    commit_every: usize,
    commit_ms: u64,
    writer_threads: Option<usize>,
    spot: usize,
}

fn run_form(base: &std::path::Path, shards: usize, mode: &str, s: &Settings) -> Result<String, String> {
    let dir = tempfile::Builder::new()
        .prefix(&format!("twenty-writers-{shards}-{mode}-"))
        .tempdir_in(base)
        .map_err(|e| format!("temporary folder: {e}"))?;
    let path = dir.path().to_str().ok_or("temporary path is not UTF-8")?.to_string();

    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let writer_threads = s
        .writer_threads
        .unwrap_or_else(|| (cores.saturating_sub(2).max(1) / shards).clamp(1, 16));
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({
        "fields": [{ "name": "body", "type": "text" }],
        "shards": shards,
        "writer_threads": writer_threads,
    }))
    .map_err(|e| format!("config: {e}"))?;
    let handle = Arc::new(ShardedHandle::create(&path, &config)?);

    let total = (s.writers * s.docs_per_writer) as u64;
    let add_lat: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::with_capacity(total as usize)));
    let commit_lat: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let errors = Arc::new(AtomicU64::new(0));
    let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let note_error = {
        let errors = errors.clone();
        let first_error = first_error.clone();
        move |e: String| {
            errors.fetch_add(1, Ordering::Relaxed);
            let mut f = first_error.lock().unwrap();
            if f.is_none() {
                *f = Some(e);
            }
        }
    };

    // The writers, the committer of mode b, and this thread start together.
    let start = Arc::new(Barrier::new(s.writers + 1 + usize::from(mode == "b")));
    let done = Arc::new(AtomicBool::new(false));

    // Mode b: one committer, every `commit_ms`, until the writers are done.
    let committer = if mode == "b" {
        let handle = handle.clone();
        let done = done.clone();
        let commit_lat = commit_lat.clone();
        let note_error = note_error.clone();
        let start = start.clone();
        let period = Duration::from_millis(s.commit_ms);
        Some(std::thread::spawn(move || {
            start.wait();
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(period);
                let t = Instant::now();
                let r = handle.commit();
                commit_lat.lock().unwrap().push(t.elapsed().as_nanos() as u64);
                if let Err(e) = r {
                    note_error(format!("commit: {e}"));
                }
            }
        }))
    } else {
        None
    };

    let mut writers = Vec::with_capacity(s.writers);
    for w in 0..s.writers {
        let handle = handle.clone();
        let start = start.clone();
        let add_lat = add_lat.clone();
        let commit_lat = commit_lat.clone();
        let note_error = note_error.clone();
        let docs = s.docs_per_writer;
        let words = s.words;
        let commit_every = if mode == "a" { s.commit_every.max(1) } else { 0 };
        writers.push(std::thread::spawn(move || {
            let mut rng = Rng::new(w as u64 + 1);
            // The texts are made before the start: the measure is the index's.
            let texts: Vec<(u64, serde_json::Value)> = (0..docs)
                .map(|i| {
                    let id = (w * docs + i) as u64;
                    (id, serde_json::json!({ "body": make_text(&mut rng, id, words) }))
                })
                .collect();
            let mut mine_add = Vec::with_capacity(docs);
            let mut mine_commit = Vec::new();
            start.wait();
            for (i, (id, fields)) in texts.iter().enumerate() {
                let t = Instant::now();
                let r = handle.add_document_json(*id, fields);
                mine_add.push(t.elapsed().as_nanos() as u64);
                if let Err(e) = r {
                    note_error(format!("add {id}: {e}"));
                }
                if commit_every > 0 && (i + 1) % commit_every == 0 {
                    let t = Instant::now();
                    let r = handle.commit();
                    mine_commit.push(t.elapsed().as_nanos() as u64);
                    if let Err(e) = r {
                        note_error(format!("commit: {e}"));
                    }
                }
            }
            add_lat.lock().unwrap().extend(mine_add);
            commit_lat.lock().unwrap().extend(mine_commit);
        }));
    }

    start.wait();
    let t0 = Instant::now();
    for w in writers {
        w.join().map_err(|_| "a writer panicked".to_string())?;
    }
    done.store(true, Ordering::Release);
    if let Some(c) = committer {
        c.join().map_err(|_| "the committer panicked".to_string())?;
    }
    let t_final = Instant::now();
    handle.commit().map_err(|e| format!("final commit: {e}"))?;
    let final_ns = t_final.elapsed().as_nanos() as u64;
    let elapsed = t0.elapsed();

    let mut add = std::mem::take(&mut *add_lat.lock().unwrap());
    let mut commit = std::mem::take(&mut *commit_lat.lock().unwrap());
    let commits = commit.len() + 1;

    // Close, reopen, look for every document.
    handle.close()?;
    drop(handle);
    let reopened = ShardedHandle::open(&path)?;
    let num_docs = reopened.num_docs();
    let hits = reopened.search(&term(MARKER), total as usize + 16, None)?;
    let truncated = reopened.last_search_truncated();
    let ids = reopened.node_ids_of(&hits)?;
    let mut seen: HashMap<u64, u32> = HashMap::with_capacity(ids.len());
    for id in ids {
        *seen.entry(id).or_insert(0) += 1;
    }
    let found_once = (0..total).filter(|id| seen.get(id) == Some(&1)).count();
    let twice = seen.values().filter(|&&n| n > 1).count();
    let foreign = seen.keys().filter(|&&id| id >= total).count();

    let mut rng = Rng::new(0xC0FFEE);
    let spot_n = s.spot.min(total as usize);
    let mut spot_ok = 0usize;
    for _ in 0..spot_n {
        let id = rng.below(total);
        let hits = reopened.search(&term(&key_word(id)), 4, None)?;
        if reopened.node_ids_of(&hits)? == vec![id] {
            spot_ok += 1;
        }
    }
    reopened.close()?;

    let docs_per_s = total as f64 / elapsed.as_secs_f64();
    let mut line = format!(
        "shards={shards} mode={mode} threads/shard={writer_threads} docs/s={docs_per_s:.0} wall={:.2}s \
         add p50/p99/max={} commit p50/p99/max={} commits={commits} final={} \
         found={found_once}/{total} spot={spot_ok}/{spot_n} num_docs={num_docs}",
        elapsed.as_secs_f64(),
        fmt_stats(&mut add),
        fmt_stats(&mut commit),
        fmt_ns(final_ns),
    );
    if twice > 0 || foreign > 0 || truncated {
        line.push_str(&format!(" DUPLICATES={twice} FOREIGN={foreign} TRUNCATED={truncated}"));
    }
    let n_err = errors.load(Ordering::Relaxed);
    if n_err > 0 {
        line.push_str(&format!(" ERRORS={n_err} first: {}", first_error.lock().unwrap().clone().unwrap_or_default()));
    }
    Ok(line)
}

fn main() {
    let settings = Settings {
        writers: env_usize("TW_WRITERS", 20).max(1),
        docs_per_writer: env_usize("TW_DOCS_PER_WRITER", 5_000).max(1),
        words: env_usize("TW_WORDS", 40).max(1),
        commit_every: env_usize("TW_COMMIT_EVERY", 500),
        commit_ms: env_usize("TW_COMMIT_MS", 200) as u64,
        writer_threads: std::env::var("TW_WRITER_THREADS").ok().and_then(|v| v.trim().parse().ok()),
        spot: env_usize("TW_SPOT", 200),
    };
    let base = std::env::var("TW_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let shard_forms: Vec<usize> = env_list("TW_SHARDS", "1,4,20").iter().filter_map(|s| s.parse().ok()).collect();
    let modes = env_list("TW_MODES", "a,b");

    eprintln!(
        "twenty_writers: {} writers x {} docs, ~{} words each; mode a commits every {} docs per writer, \
         mode b every {} ms; temporary indexes under {}",
        settings.writers,
        settings.docs_per_writer,
        settings.words,
        settings.commit_every,
        settings.commit_ms,
        base.display()
    );
    let mut failed = false;
    for &shards in &shard_forms {
        for mode in &modes {
            if mode != "a" && mode != "b" {
                eprintln!("unknown mode {mode:?}: a or b");
                failed = true;
                continue;
            }
            match run_form(&base, shards, mode, &settings) {
                Ok(line) => println!("{line}"),
                Err(e) => {
                    println!("shards={shards} mode={mode} FAILED: {e}");
                    failed = true;
                }
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
}
