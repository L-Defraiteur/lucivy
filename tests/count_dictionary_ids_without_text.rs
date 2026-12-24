//! The tool `examples/count_dictionary_ids_without_text.rs`, run on indexes made here: a sound index gives 0 and
//! `ok`, a directory of shards is recognised, a held writer lock is refused, nothing is written; and, with the
//! failpoints, an index whose commit wrote a `meta.json` without the pair of its new segment gives the words lost,
//! the documents touched and the exit code 2.
#![cfg(feature = "mmap")]

use std::path::Path;

use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter};

#[allow(dead_code)]
#[path = "../examples/count_dictionary_ids_without_text.rs"]
mod tool;

/// The tool on `path`: (exit code, output).
fn run_tool(path: &Path) -> (i32, String) {
    let mut out = Vec::new();
    let code = tool::run(&[path.to_str().unwrap().to_string()], &mut out);
    (code, String::from_utf8(out).unwrap())
}

/// A dictionary index (`sfx_version` 4) in `dir`, with `texts` committed, its writer dropped.
fn dictionary_index_in(dir: &Path, texts: &[&str]) {
    let mut builder = Schema::builder();
    let text = builder.add_text_field("body", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(builder.build()).settings(settings).create_in_dir(dir).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    for t in texts {
        writer.add_document(doc!(text => *t)).unwrap();
        writer.commit().unwrap();
    }
    index.dictionary_fold().wait_settled();
    writer.wait_merging_threads().unwrap();
}

/// Every file under `dir` with its length and modification time: what the tool must leave as it is.
fn snapshot(dir: &Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                files.push((entry.path(), meta.len(), meta.modified().unwrap()));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn a_sound_index_gives_no_id_without_a_text_and_nothing_is_written() {
    #[cfg(feature = "failpoints")]
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    dictionary_index_in(dir.path(), &["a pelican naps on the pier", "the pier creaks at noon", "noon bells over the bay"]);
    let before = snapshot(dir.path());
    let (code, out) = run_tool(dir.path());
    eprintln!("{out}");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(" 0 sans texte, dont 0 cités"), "{out}");
    assert!(out.lines().last() == Some("ok"), "{out}");
    assert!(!out.contains("pelican") && !out.contains("pier"), "the tool prints numbers, never a word: {out}");
    assert_eq!(snapshot(dir.path()), before, "the tool wrote nothing");
}

#[test]
fn a_directory_of_shards_is_counted_shard_by_shard() {
    #[cfg(feature = "failpoints")]
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    for (n, texts) in [(0, ["copper kettles", "a slow tram"]), (1, ["winter moths", "a paper lamp"])] {
        let shard = dir.path().join(format!("shard_{n}"));
        std::fs::create_dir(&shard).unwrap();
        dictionary_index_in(&shard, &texts);
    }
    let (code, out) = run_tool(dir.path());
    eprintln!("{out}");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("shard 0, champ ") && out.contains("shard 1, champ "), "{out}");
}

#[test]
fn a_held_writer_lock_is_refused() {
    #[cfg(feature = "failpoints")]
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    dictionary_index_in(dir.path(), &["a kite above the dunes"]);
    let index = Index::open_in_dir(dir.path()).unwrap();
    let writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    let (code, out) = run_tool(dir.path());
    eprintln!("{out}");
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("en service"), "{out}");
    drop(writer);
    let (code, out) = run_tool(dir.path());
    assert_eq!(code, 0, "the lock given back, the index is counted: {out}");
}

#[test]
fn a_path_that_is_no_index_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out) = run_tool(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.starts_with("erreur : "), "{out}");
}

/// **An index whose commit wrote a `meta.json` without the pair of its new segment** (the commit window of
/// `test_failpoints_a_reload_between_the_commit_swap_and_its_meta_loses_no_word`, `tests/failpoints/mod.rs`). The
/// same door, `commit::after_fold_new_texts`, holds the commit after `fold_new_texts` swapped in a dictionary naming
/// the new pair; there, the live dictionary is reopened from the `meta.json` of before, with the held one as
/// `previous`, as a reload did before the guard that now keeps a held dictionary naming every part the disk names
/// and more. The commit then writes a `meta.json` whose `next_ids` count the new segment's ids and that names no
/// text for them, and deletes the pair. The tool, on the reopened directory, must count those ids, the one
/// document that holds them, and exit with 2.
#[cfg(feature = "failpoints")]
#[test]
fn an_index_whose_commit_lost_its_pair_gives_the_lost_ids_and_the_exit_code_2() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use ld_lucivy::suffix_fst::dictionary::SfxDictionary;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Schema::builder();
    let text = builder.add_text_field("body", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(builder.build()).settings(settings).create_in_dir(dir.path()).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    writer.add_document(doc!(text => "a lighthouse keeper paints the railing")).unwrap();
    writer.commit().unwrap();
    index.dictionary_fold().wait_settled();

    // A fold already running: the commit names its pair as pending and starts none.
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("commit::after_fold_new_texts", move || {
        if !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
    }).unwrap();
    let committer = std::thread::spawn(move || -> ld_lucivy::Result<IndexWriter> {
        writer.add_document(doc!(text => "quartzwillow gleams beneath tidepools"))?;
        writer.commit()?;
        Ok(writer)
    });
    reached_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("the commit reached the door");

    // At the door: the live dictionary reopened from the meta.json of before, the held one as `previous`.
    let older = index.load_metas().unwrap().sfx_dictionary.expect("a dictionary in meta.json");
    let held = index.sfx_dictionary().expect("a live dictionary");
    assert!(!held.same_parts(&older), "the live dictionary names the new pair, meta.json does not yet");
    let reopened = SfxDictionary::open(index.directory(), &older, Some(&held));
    index.set_sfx_dictionary(Some(Arc::new(reopened)));

    release_tx.send(()).unwrap();
    let writer = committer.join().unwrap().unwrap();
    fail::remove("commit::after_fold_new_texts");
    index.dictionary_fold().finish();
    index.dictionary_fold().wait_settled();
    writer.wait_merging_threads().unwrap();
    drop(index);

    let before = snapshot(dir.path());
    let (code, out) = run_tool(dir.path());
    eprintln!("{out}");
    assert_eq!(code, 2, "{out}");
    let verdict = out.lines().last().unwrap();
    let lost: u64 = verdict.strip_prefix("perdu : ").and_then(|v| v.strip_suffix(" identifiants sans texte"))
        .and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("a verdict of loss: {out}"));
    assert!(lost > 0, "{out}");
    assert!(out.contains(", 1 document(s) touché(s)"), "the one document of the lost pair is touched: {out}");
    assert!(!out.contains("quartzwillow") && !out.contains("lighthouse"), "the tool prints numbers, never a word: {out}");
    assert_eq!(snapshot(dir.path()), before, "the tool wrote nothing");
}
