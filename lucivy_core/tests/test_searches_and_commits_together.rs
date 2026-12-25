//! **Searches and commits together, under load** (feature `failpoints`, run by hand:
//! `cargo test -p lucivy-core --features failpoints --test test_searches_and_commits_together`;
//! `LUCIVY_STRESS_SECS` changes the minute).
//!
//! The witness was in `test_failpoints.rs` until 25 December 2026. It has a file of its own so that the same file can
//! be laid on earlier lines of the 4.6 series, to count how often a search loses a word there: it uses nothing a 4.6
//! line before 4.6.8 does not have. Texts are invented.
#![cfg(feature = "failpoints")]

mod common;

use lucivy_core::query::SchemaConfig;
use lucivy_core::sharded_handle::ShardedHandle;

/// What luciole says waits on what: in the message of a witness that gave up waiting.
fn wait_graph() -> String {
    format!("luciole wait graph:\n{}", luciole::scheduler::dump_wait_graph_text())
}

/// Let another session of the same user take this process's stacks (`ptrace_scope=1`).
fn allow_stacks() {
    #[cfg(target_os = "linux")]
    {
        // A stack can be taken by `eu-stack -p` from another session.
        unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY); }
    }
}

/// A panic's message.
fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string())
}

/// Ids the live segments of every shard cite in their `.gmap`s and no part of the shard's dictionary holds a text
/// for: words lost, the chunks included, which a `contains` through the whole forms does not see.
fn lost_ids(index: &ShardedHandle) -> usize {
    use ld_lucivy::suffix_fst::gmap::GmapReader;
    let mut lost = 0;
    for i in 0..index.num_shards() {
        let shard = index.shard(i).unwrap();
        shard.reader.reload().unwrap();
        let Some(dictionary) = shard.index.sfx_dictionary() else { continue };
        for segment in shard.reader.searcher().segment_readers() {
            for field in segment.sfx_fields().collect::<Vec<_>>() {
                let Some(file) = segment.sfx_index_file("gmap", field) else { continue };
                let bytes = file.read_bytes().unwrap();
                let texts = dictionary.field(field.field_id()).and_then(|f| f.termtexts_reader());
                for id in GmapReader::open(bytes.as_slice()).unwrap().iter() {
                    if !texts.as_ref().is_some_and(|t| t.text(id).is_some()) {
                        lost += 1;
                    }
                }
            }
        }
    }
    lost
}

/// The node ids a `contains` of `word` finds, sorted, or the error of the search or of its resolution.
fn contains_nodes(index: &ShardedHandle, word: &str) -> Result<Vec<u64>, String> {
    let q: lucivy_core::query::QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "content", "value": word })).unwrap();
    let mut n = index.node_ids_of(&index.search(&q, 100, None)?)?;
    n.sort();
    Ok(n)
}

/// What the searchers saw: searches whose word was missing (with or without other documents), errors and panics,
/// each with its first examples.
#[derive(Default)]
struct Misses {
    missing: usize,
    missing_and_nothing: usize,
    errors: usize,
    panics: usize,
    examples: Vec<String>,
}

impl Misses {
    fn note(&mut self, what: String) {
        if self.examples.len() < 8 {
            self.examples.push(what);
        }
    }
}

/// **Searches and commits together for a minute, no door, lose no word and never freeze** (24 December 2026,
/// strengthened on 25 December 2026). The rule of the writer takes `lock_meta` at every reload, and every search reloads
/// through `residency`: a search must never hold it while it waits for a shard's actor, nor a commit while it waits for
/// a search. Three threads search in a loop while a writer commits in a loop, folding in the commit
/// (`LUCIVY_DICT_MAX_PENDING=2`); the whole ends within its bound, and every word written is found after a reopen.
///
/// **Every search must find its word** (25 December 2026): a searcher looks only for a word whose commit had ended
/// before its search began, so the index held it during the whole search. A search that does not find it, that errs or
/// that panics is counted, and the witness fails if any did. Before, what a search answered was thrown away: a search
/// prepared in one view and run in another, after a merge, lost words without an error, and nothing here saw it
/// (ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`, the section on the preparation).
#[test]
fn searches_and_commits_together_for_a_minute_lose_no_word_and_never_freeze() {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::Mutex;
    let _scenario = fail::FailScenario::setup();
    allow_stacks();
    std::env::set_var("LUCIVY_DICT_MAX_PENDING", "2");
    let secs: u64 = std::env::var("LUCIVY_STRESS_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let dir = common::scratch("searches-and-commits");
    let path = dir.path().to_str().unwrap().to_string();
    let config: SchemaConfig = serde_json::from_value(serde_json::json!({ "fields": [{ "name": "content", "type": "text" }], "shards": 2 })).unwrap();
    let index = ShardedHandle::create(&path, &config).unwrap();
    // An invented word per document: four letters of a counter between two fixed syllables, none inside another.
    let word = |n: u64| -> String {
        let mut letters = String::new();
        let mut k = n;
        for _ in 0..4 { letters.insert(0, (b'a' + (k % 26) as u8) as char); k /= 26; }
        format!("tor{letters}vin")
    };
    let stop = AtomicBool::new(false);
    // Words 0..written are committed: the writer stores it once its commit has returned.
    let written = AtomicUsize::new(0);
    let (commits, searches) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let misses = Mutex::new(Misses::default());
    // When each thread began the operation it is in, in ms since `t0`, plus one (0: between two operations).
    let t0 = std::time::Instant::now();
    let now_ms = || t0.elapsed().as_millis() as u64 + 1;
    let busy: Vec<AtomicU64> = (0..4).map(|_| AtomicU64::new(0)).collect();
    // A thread still in one operation this long after the stop is frozen: well past the bound a search waits for a
    // fold (`LUCIVY_DICT_WAIT_MS`, 30 s), so that a search slowed by that wait is not taken for a freeze.
    const FROZEN_AFTER: std::time::Duration = std::time::Duration::from_secs(120);
    std::thread::scope(|s| {
        let (index, stop, written, commits, word, busy, now_ms, misses) =
            (&index, &stop, &written, &commits, &word, &busy, &now_ms, &misses);
        let mut threads: Vec<(String, std::thread::ScopedJoinHandle<'_, ()>)> = Vec::new();
        threads.push(("the writer".to_string(), s.spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::SeqCst) {
                busy[0].store(now_ms(), Ordering::SeqCst);
                for _ in 0..5 {
                    index.add_document_json(n, &serde_json::json!({ "content": format!("{} near the old weir", word(n)) })).unwrap();
                    n += 1;
                }
                index.commit().unwrap();
                busy[0].store(0, Ordering::SeqCst);
                written.store(n as usize, Ordering::SeqCst);
                commits.fetch_add(1, Ordering::SeqCst);
            }
        })));
        for t in 0..3 {
            let searches = &searches;
            threads.push((format!("searcher {t}"), s.spawn(move || {
                let mut k = t as u64;
                while !stop.load(Ordering::SeqCst) {
                    // Read before the search: every word below `n` was committed before it began.
                    let n = written.load(Ordering::SeqCst) as u64;
                    if n > 0 {
                        let target = k % n;
                        busy[1 + t].store(now_ms(), Ordering::SeqCst);
                        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            contains_nodes(index, &word(target))
                        }));
                        busy[1 + t].store(0, Ordering::SeqCst);
                        let done = searches.fetch_add(1, Ordering::SeqCst) + 1;
                        let mut m = misses.lock().unwrap();
                        match outcome {
                            Ok(Ok(ids)) if ids.contains(&target) => {}
                            Ok(Ok(ids)) => {
                                m.missing += 1;
                                if ids.is_empty() { m.missing_and_nothing += 1; }
                                m.note(format!("search {done}: {} (committed) not found, found {ids:?}", word(target)));
                            }
                            Ok(Err(e)) => {
                                m.errors += 1;
                                m.note(format!("search {done}: {}: error: {e}", word(target)));
                            }
                            Err(panic) => {
                                m.panics += 1;
                                m.note(format!("search {done}: {}: panicked: {}", word(target), panic_message(panic)));
                            }
                        }
                        drop(m);
                        // A door, off unless `FAILPOINTS` arms it, e.g.
                        // `FAILPOINTS='stress::after_a_search=5*off->1*panic(a searcher falls)'`: a searcher that
                        // panics, to see the guard name it with its message instead of taking it for a freeze.
                        fail::fail_point!("stress::after_a_search");
                        k += 7;
                    }
                }
            })));
        }
        std::thread::sleep(std::time::Duration::from_secs(secs));
        stop.store(true, Ordering::SeqCst);
        let stopped = std::time::Instant::now();
        while threads.iter().any(|(_, h)| !h.is_finished()) && stopped.elapsed() < FROZEN_AFTER {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // A thread that panicked is joined and named with its message; it used to be waited for, then taken for a
        // freeze ("did not end within 30 s", abort) — three runs of 24 December 2026.
        let (mut panicked, mut frozen) = (Vec::new(), Vec::new());
        for (i, (name, thread)) in threads.into_iter().enumerate() {
            if thread.is_finished() {
                if let Err(panic) = thread.join() {
                    panicked.push(format!("{name} panicked: {}", panic_message(panic)));
                }
            } else {
                let since = busy[i].load(Ordering::SeqCst);
                let held = if since == 0 { "between two operations".to_string() }
                    else { format!("in one operation for {} s", (now_ms() - since) / 1000) };
                frozen.push(format!("{name}, {held}"));
            }
        }
        let ended = stopped.elapsed();
        if !frozen.is_empty() {
            // Frozen threads cannot be joined, and the end of the scope would wait for them: say who waits on whom, stop.
            eprintln!("frozen, not slow: {} still running {ended:?} after the stop; {}{}",
                frozen.join("; "),
                if panicked.is_empty() { String::new() } else { format!("and {}; ", panicked.join("; ")) },
                wait_graph());
            std::process::abort();
        }
        if ended > std::time::Duration::from_secs(5) {
            eprintln!("slow, not frozen: every thread ended, the last {ended:?} after the stop");
        }
        assert!(panicked.is_empty(), "a thread panicked: {}", panicked.join("; "));
    });
    std::env::remove_var("LUCIVY_DICT_MAX_PENDING");
    let total = written.load(Ordering::SeqCst) as u64;
    let m = misses.into_inner().unwrap();
    let searches = searches.load(Ordering::SeqCst);
    eprintln!(
        "during the run: {searches} searches of a committed word; {} without it ({} of them found nothing), {} errors, {} panics{}",
        m.missing, m.missing_and_nothing, m.errors, m.panics,
        if m.examples.is_empty() { String::new() } else { format!("; e.g.\n  {}", m.examples.join("\n  ")) },
    );
    index.close().unwrap();
    let reopened = ShardedHandle::open(&path).unwrap();
    let lost: Vec<u64> = (0..total).filter(|&n| contains_nodes(&reopened, &word(n)) != Ok(vec![n])).collect();
    let lost_chunks = lost_ids(&reopened);
    eprintln!("{} commits, {searches} searches in {secs} s; {total} words written, {} not found after a reopen{}; {lost_chunks} id(s) cited without a text",
        commits.load(Ordering::SeqCst), lost.len(),
        if lost.is_empty() { String::new() } else { format!(", e.g. {:?}", &lost[..lost.len().min(5)]) });
    assert!(
        m.missing == 0 && m.errors == 0 && m.panics == 0,
        "every search finds the committed word it looks for: {} of {searches} did not, {} erred, {} panicked; e.g.\n  {}",
        m.missing, m.errors, m.panics, m.examples.join("\n  "),
    );
    assert!(lost.is_empty(), "every word written is found after a reopen");
    assert_eq!(lost_chunks, 0, "and no id, a chunk included, is cited without a text");
    reopened.close().unwrap();
}
