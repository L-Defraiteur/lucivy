//! **An index opened by another process while the writer folds still finds every committed word** (24 December 2026).
//!
//! `Index::open` reads `meta.json` and then opens the shard dictionary (`sfx_version` 4) it names, without the meta
//! lock a reload takes. Here a child process — this same test binary, `WITNESS_ROLE=writer` — commits one new word at a
//! time, lets the background fold consume the pending pairs and compact the generations, and collects the files. The
//! parent opens the index again and again with `Index::open`, and searches the words the writer had committed before
//! that open. It counts the opens whose dictionary had minted ids without a text (a part named by the `meta.json` it
//! read and gone when it opened it), and the searches that found nothing, at the
//! first search and after a reload. No failpoint: two real processes, the timing as it falls.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ld_lucivy::collector::Count;
use ld_lucivy::directory::MmapDirectory;
use ld_lucivy::query::ContainsQueryV3;
use ld_lucivy::schema::{Field, Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter, ReloadPolicy};

const TEST_NAME: &str = "an_index_opened_by_another_process_while_the_writer_folds_finds_every_committed_word";
const ROLE: &str = "WITNESS_ROLE";
const DIR: &str = "WITNESS_DIR";
const COMMITTED: &str = "committed.log";
const DONE: &str = "writer.done";

fn commits() -> usize {
    std::env::var("WITNESS_COMMITS").ok().and_then(|v| v.parse().ok()).unwrap_or(400)
}

/// The word of commit `i`: all of one length, none a substring of another.
fn word(i: usize) -> String {
    let mut letters = String::new();
    let mut n = i;
    for _ in 0..4 {
        letters.insert(0, (b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    format!("vel{letters}orn")
}

/// The words the writer had committed when this was called: complete lines only.
fn committed_words(dir: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(dir.join(COMMITTED)) else { return Vec::new() };
    let complete = match raw.rfind('\n') { Some(end) => &raw[..end], None => "" };
    complete.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// `(minted, missing)`: the ids below the next id that the live dictionary of `index` names for `field`, and those of
/// them no part it opened holds a text for (ids are dense per field; nothing here deletes a document).
fn dictionary_holes(index: &Index, field: Field) -> (u64, u64) {
    let Some(dictionary) = index.sfx_dictionary() else { return (0, 0) };
    let minted = dictionary.meta().next_ids.get(&field.field_id()).copied().unwrap_or(0);
    let texts = dictionary.field(field.field_id()).and_then(|f| f.termtexts_reader());
    let missing = (0..minted).filter(|&id| !texts.as_ref().is_some_and(|t| t.text(id as u32).is_some())).count() as u64;
    (minted, missing)
}

/// The child: commit one word at a time, fold, collect; log each word once its commit returned.
fn run_writer(dir: &Path) {
    let index = Index::open(MmapDirectory::open(dir).unwrap()).unwrap();
    let text = index.schema().get_field("text").unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(COMMITTED)).unwrap();
    for i in 0..commits() {
        writer.add_document(doc!(text => format!("{} beside the slate river at noon", word(i)))).unwrap();
        writer.commit().unwrap();
        log.write_all(format!("{}\n", word(i)).as_bytes()).unwrap();
        log.flush().unwrap();
        writer.garbage_collect_files().unwrap();
    }
    writer.wait_merging_threads().unwrap();
    std::fs::write(dir.join(DONE), b"done").unwrap();
}

#[derive(Default, Debug)]
struct Tally {
    rounds: usize,
    open_errors: Vec<String>,
    reader_errors: Vec<String>,
    /// Opens whose dictionary, right after `Index::open`, had minted ids without a text (a part it could not open).
    opens_with_holes: usize,
    ids_missing_at_open: u64,
    /// Rounds where a committed word was found in no document, at the first search / after a reload.
    rounds_lost_first: usize,
    rounds_lost_after_reload: usize,
    words_searched: usize,
    words_lost_first: usize,
    words_lost_after_reload: usize,
    examples: Vec<String>,
}

fn sample(words: &[String]) -> Vec<String> {
    if words.len() <= 64 {
        return words.to_vec();
    }
    let step = words.len() / 32;
    let mut picked: Vec<String> = words.iter().step_by(step).take(32).cloned().collect();
    picked.extend(words[words.len() - 32..].iter().cloned());
    picked
}

fn reader_round(dir: &Path, tally: &mut Tally) {
    let words = committed_words(dir);
    if words.is_empty() {
        return;
    }
    tally.rounds += 1;
    let opened = match Index::open(MmapDirectory::open(dir).unwrap()) {
        Ok(index) => index,
        Err(e) => { tally.open_errors.push(e.to_string()); return; }
    };
    let text = opened.schema().get_field("text").unwrap();
    let (minted, missing) = dictionary_holes(&opened, text);
    if missing > 0 {
        tally.opens_with_holes += 1;
        tally.ids_missing_at_open += missing;
        if tally.examples.len() < 5 {
            tally.examples.push(format!("round {}: dictionary right after Index::open: {missing} of {minted} minted ids without a text; meta {:?}",
                tally.rounds, opened.sfx_dictionary().map(|d| d.meta().clone())));
        }
    }
    let reader = match opened.reader_builder().reload_policy(ReloadPolicy::Manual).try_into() {
        Ok(reader) => reader,
        Err(e) => { tally.reader_errors.push(e.to_string()); return; }
    };
    let reader: ld_lucivy::IndexReader = reader;
    let searched = sample(&words);
    let lost = |reader: &ld_lucivy::IndexReader| -> Vec<String> {
        let searcher = reader.searcher();
        searched.iter()
            .filter(|w| searcher.search(&ContainsQueryV3::new(text, (*w).clone()), &Count).unwrap() == 0)
            .cloned().collect()
    };
    let lost_first = lost(&reader);
    if let Err(e) = reader.reload() {
        tally.reader_errors.push(format!("reload: {e}"));
        return;
    }
    let lost_after_reload = lost(&reader);
    tally.words_searched += searched.len();
    tally.words_lost_first += lost_first.len();
    tally.words_lost_after_reload += lost_after_reload.len();
    if !lost_first.is_empty() {
        tally.rounds_lost_first += 1;
    }
    if !lost_after_reload.is_empty() {
        tally.rounds_lost_after_reload += 1;
    }
    if (!lost_first.is_empty() || !lost_after_reload.is_empty()) && tally.examples.len() < 10 {
        tally.examples.push(format!("round {}: searched {} committed words, none found for {:?} at the first search, {:?} after reload",
            tally.rounds, searched.len(), lost_first, lost_after_reload));
    }
}

#[test]
fn an_index_opened_by_another_process_while_the_writer_folds_finds_every_committed_word() {
    if std::env::var(ROLE).as_deref() == Ok("writer") {
        run_writer(&PathBuf::from(std::env::var(DIR).unwrap()));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    drop(ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path()).unwrap());

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([TEST_NAME, "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE, "writer")
        .env(DIR, dir.path())
        // Few generations: the fold compacts them often, and the collection deletes the old ones.
        .env("LUCIVY_DICT_MAX_GENERATIONS", "2")
        .spawn()
        .unwrap();

    let mut tally = Tally::default();
    let deadline = Instant::now() + Duration::from_secs(900);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the writer did not finish in 900 s: {tally:?}");
        }
        reader_round(dir.path(), &mut tally);
        if tally.rounds == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!(status.success(), "the writer failed: {status}");
    assert!(dir.path().join(DONE).exists(), "the writer did not finish its commits");
    reader_round(dir.path(), &mut tally);

    eprintln!("rounds: {}", tally.rounds);
    eprintln!("Index::open errors: {} {:?}", tally.open_errors.len(), tally.open_errors.iter().take(3).collect::<Vec<_>>());
    eprintln!("reader errors: {} {:?}", tally.reader_errors.len(), tally.reader_errors.iter().take(3).collect::<Vec<_>>());
    eprintln!("opens whose dictionary had minted ids without a text right after Index::open: {} of {} ({} ids in all)",
        tally.opens_with_holes, tally.rounds, tally.ids_missing_at_open);
    eprintln!("rounds where a committed word was found nowhere: {} at the first search, {} after reload",
        tally.rounds_lost_first, tally.rounds_lost_after_reload);
    eprintln!("words searched: {}, lost at the first search: {}, lost after reload: {}",
        tally.words_searched, tally.words_lost_first, tally.words_lost_after_reload);
    for e in &tally.examples {
        eprintln!("  {e}");
    }
    assert_eq!(tally.rounds_lost_first, 0, "opens that lost a committed word at the first search, of {}", tally.rounds);
    assert_eq!(tally.rounds_lost_after_reload, 0, "opens that lost a committed word after a reload, of {}", tally.rounds);
}
