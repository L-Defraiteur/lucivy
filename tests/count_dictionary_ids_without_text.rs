//! The tool `examples/count_dictionary_ids_without_text.rs`, run on indexes made here: a sound index gives 0 and
//! `ok`, a directory of shards is recognised, a held writer lock is refused, nothing is written; and, with the
//! failpoints, an index whose commit wrote a `meta.json` without the pair of its new segment gives the words lost,
//! the documents touched and the exit code 2 (that index made by `examples/make_dictionary_hole.rs`).
#![cfg(feature = "mmap")]

use std::path::Path;

use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter};

#[allow(dead_code)]
#[path = "../examples/count_dictionary_ids_without_text.rs"]
mod tool;

#[cfg(feature = "failpoints")]
#[allow(dead_code)]
#[path = "../examples/make_dictionary_hole.rs"]
mod hole;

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

/// **The index `examples/make_dictionary_hole.rs` makes** (the door of the commit window,
/// `commit::after_fold_new_texts`, as in `test_failpoints_a_reload_between_the_commit_swap_and_its_meta_loses_no_word`):
/// its `meta.json` counts the ids of its second document and names no text for them. The example counts them its own
/// way (every id below `next_ids`, as the failpoints witnesses do); the tool must find the same number among the ids
/// a live segment cites, the one document that holds them, and exit with 2. A directory that is not empty is refused.
#[cfg(feature = "failpoints")]
#[test]
fn the_hole_the_example_makes_is_found_by_the_tool_with_the_exit_code_2() {
    let dir = tempfile::tempdir().unwrap();
    // `make_hole` takes the failpoints scenario itself: the tests of this file wait for one another there.
    let mut made = Vec::new();
    let code = hole::run(&[dir.path().to_str().unwrap().to_string()], &mut made);
    let made = String::from_utf8(made).unwrap();
    eprintln!("{made}");
    assert_eq!(code, 0, "{made}");
    let n: u64 = made.trim_end().strip_prefix("troué : ").and_then(|v| v.strip_suffix(" identifiants sans texte"))
        .and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("the example says only how many: {made}"));
    assert!(n > 0, "{made}");
    assert!(!made.contains("saffronmoth") && !made.contains("otter"), "{made}");

    let before = snapshot(dir.path());
    let (code, out) = run_tool(dir.path());
    eprintln!("{out}");
    assert_eq!(code, 2, "{out}");
    assert_eq!(out.lines().last(), Some(format!("perdu : {n} identifiants sans texte").as_str()),
        "the tool finds the {n} ids the example left without a text: {out}");
    assert!(out.contains(", 1 document(s) touché(s)"), "the one document of the lost pair is touched: {out}");
    assert!(!out.contains("saffronmoth") && !out.contains("otter"), "the tool prints numbers, never a word: {out}");
    assert_eq!(snapshot(dir.path()), before, "the tool wrote nothing");

    // The example refuses a directory that is not empty, and leaves it as it is.
    let mut refused = Vec::new();
    assert_eq!(hole::run(&[dir.path().to_str().unwrap().to_string()], &mut refused), 1);
    let refused = String::from_utf8(refused).unwrap();
    assert!(refused.contains("pas vide"), "{refused}");
    assert_eq!(snapshot(dir.path()), before, "the example wrote nothing in a directory that is not empty");
}
