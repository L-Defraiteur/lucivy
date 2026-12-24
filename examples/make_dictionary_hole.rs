//! # Make an index whose shard dictionary has ids without a text (test material)
//!
//! Builds, in an **empty** directory, a dictionary index (`sfx_version` 4) whose
//! `meta.json` counts, in `sfx_dictionary.next_ids`, word ids that no part of
//! the dictionary holds a text for: the words of its second document can no
//! longer be found. For trying a diagnostic or a recovery on an index known to
//! be damaged; never for real data.
//!
//! The damage is made at the door of the commit window, `commit::after_fold_new_texts`
//! (feature `failpoints`): the commit is held after `fold_new_texts` swapped in a
//! dictionary naming the new segment's pair; there, the live dictionary of the same
//! index is reopened from the `meta.json` of before, the held one carried as
//! `previous` — what a reload of that index did before the guard that keeps a held
//! dictionary naming every part the disk names and more (a plain reload no longer
//! loses anything). The commit then ends, writes a `meta.json` that does not name
//! the pair, and deletes it.
//!
//! ```text
//! cargo run --features failpoints --example make_dictionary_hole -- /tmp/an-empty-directory
//! ```
//!
//! Prints `troué : N identifiants sans texte`. Exit code 0 when the hole is made,
//! 1 otherwise (a directory that is not empty included).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use ld_lucivy::directory::MmapDirectory;
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::suffix_fst::dictionary::SfxDictionary;
use ld_lucivy::{doc, Index, IndexWriter};

const USAGE: &str = "\
usage : make_dictionary_hole <dossier vide>

Fabrique dans un dossier vide un index dont le dictionnaire de suffixes a des
identifiants de mots sans texte (feature failpoints). Pour essayer un outil sur
un index abîmé ; jamais sur des données réelles.

exemple : make_dictionary_hole /tmp/an-empty-directory";

/// The ids below `next_ids` without a text, over every field of the dictionary `dir`'s `meta.json` names, as the
/// failpoints witnesses count them (`dictionary_holes`): the index opened afresh.
pub fn ids_without_text(dir: &Path) -> Result<u64, String> {
    let index = Index::open(MmapDirectory::open(dir).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let Some(dictionary) = index.sfx_dictionary() else { return Ok(0) };
    let mut missing = 0;
    for (&field_id, &minted) in &dictionary.meta().next_ids {
        let texts = dictionary.field(field_id).and_then(|f| f.termtexts_reader());
        missing += (0..minted).filter(|&id| !texts.as_ref().is_some_and(|t| t.text(id as u32).is_some())).count() as u64;
    }
    Ok(missing)
}

/// Make the hole in `dir`, which must exist and be empty. Returns the ids without a text, counted afresh.
pub fn make_hole(dir: &Path) -> Result<u64, String> {
    let mut entries = std::fs::read_dir(dir).map_err(|e| format!("{} : lecture impossible ({e})", dir.display()))?;
    if entries.next().is_some() {
        return Err(format!("{} : le dossier n'est pas vide", dir.display()));
    }
    let _scenario = fail::FailScenario::setup();
    let mut builder = Schema::builder();
    let text = builder.add_text_field("body", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(builder.build()).settings(settings).create_in_dir(dir)
        .map_err(|e| e.to_string())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).map_err(|e| e.to_string())?;
    writer.add_document(doc!(text => "an otter sorts pebbles by the weir")).map_err(|e| e.to_string())?;
    writer.commit().map_err(|e| e.to_string())?;
    index.dictionary_fold().wait_settled();

    // A fold already running: the commit names its pair as pending and starts none.
    if !index.dictionary_fold().begin() {
        return Err("la place du repli est prise".into());
    }
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("commit::after_fold_new_texts", move || {
        if !once.swap(true, Ordering::SeqCst) {
            let _ = reached_tx.lock().unwrap().send(());
            let _ = release_rx.lock().unwrap().recv();
        }
    })?;
    let committer = std::thread::spawn(move || -> ld_lucivy::Result<IndexWriter> {
        writer.add_document(doc!(text => "saffronmoth drifts past the signal box"))?;
        writer.commit()?;
        Ok(writer)
    });
    let held_at_the_door = reached_rx.recv_timeout(std::time::Duration::from_secs(60));
    let reopened = held_at_the_door.map_err(|_| "le commit n'a pas atteint commit::after_fold_new_texts".to_string())
        .and_then(|_| {
            // The live dictionary reopened from the meta.json of before, the held one as `previous`.
            let older = index.load_metas().map_err(|e| e.to_string())?.sfx_dictionary
                .ok_or_else(|| "meta.json ne nomme aucun dictionnaire".to_string())?;
            let held = index.sfx_dictionary().ok_or_else(|| "aucun dictionnaire vivant".to_string())?;
            let reopened = SfxDictionary::open(index.directory(), &older, Some(&held));
            index.set_sfx_dictionary(Some(Arc::new(reopened)));
            Ok(())
        });
    let _ = release_tx.send(());
    let writer = committer.join().map_err(|_| "le commit a paniqué".to_string())?.map_err(|e| e.to_string());
    fail::remove("commit::after_fold_new_texts");
    index.dictionary_fold().finish();
    reopened?;
    let writer = writer?;
    index.dictionary_fold().wait_settled();
    writer.wait_merging_threads().map_err(|e| e.to_string())?;
    drop(index);

    let missing = ids_without_text(dir)?;
    if missing == 0 {
        return Err("aucun identifiant sans texte : le trou n'a pas été fait".into());
    }
    Ok(missing)
}

/// The example, arguments without the program name: prints to `out`, returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write) -> i32 {
    let dir = match args {
        [one] if one != "-h" && one != "--help" => PathBuf::from(one),
        _ => {
            let _ = writeln!(out, "{USAGE}");
            return if matches!(args, [one] if one == "-h" || one == "--help") { 0 } else { 1 };
        }
    };
    match make_hole(&dir) {
        Ok(n) => {
            let _ = writeln!(out, "troué : {n} identifiants sans texte");
            0
        }
        Err(e) => {
            let _ = writeln!(out, "erreur : {e}");
            1
        }
    }
}

#[allow(dead_code)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args, &mut std::io::stdout().lock());
    std::process::exit(code);
}
