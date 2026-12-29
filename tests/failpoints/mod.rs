use std::path::Path;

use ld_lucivy::directory::{Directory, ManagedDirectory, RamDirectory, TerminatingWrite};
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter, Term};

/// What luciole says waits on what: in the message of a witness that gave up waiting (24 December 2026).
fn wait_graph() -> String {
    format!("luciole wait graph:\n{}", ld_lucivy::actor::scheduler::dump_wait_graph_text())
}

/// The release of a door, bounded: 30 s at most, then the door lets go and says what waits on what, so that a witness
/// fails instead of freezing a pass.
fn bounded_release(rx: &std::sync::Mutex<std::sync::mpsc::Receiver<()>>) {
    allow_stacks();
    if rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).is_err() {
        eprintln!("a door held 30 s lets go: {}", wait_graph());
    }
}

/// Let another session of the same user take this process's stacks (`ptrace_scope=1`).
fn allow_stacks() {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" { fn prctl(option: i32, ...) -> i32; }
        // PR_SET_PTRACER, PR_SET_PTRACER_ANY: a stack can be taken by `eu-stack -p` from another session.
        unsafe { prctl(0x5961_6d61, u64::MAX as std::ffi::c_ulong); }
    }
}


#[test]
fn test_failpoints_managed_directory_gc_if_delete_fails() {
    let _scenario = fail::FailScenario::setup();

    let test_path: &'static Path = Path::new("some_path_for_test");

    let ram_directory = Box::new(RamDirectory::create());
    let mut managed_directory = ManagedDirectory::wrap(ram_directory).unwrap();
    managed_directory
        .open_write(test_path)
        .unwrap()
        .terminate()
        .unwrap();
    assert!(managed_directory.exists(test_path).unwrap());
    // triggering gc and setting the delete operation to fail.
    //
    // We are checking that the gc operation is not removing the
    // file from managed.json to ensure that the file will be removed
    // in the next gc.
    //
    // The initial 1*off is there to allow for the removal of the
    // lock file.
    fail::cfg("RamDirectory::delete", "1*off->1*return").unwrap();
    assert!(managed_directory.garbage_collect(Default::default).is_ok());
    assert!(managed_directory.exists(test_path).unwrap());

    // running the gc a second time should remove the file.
    assert!(managed_directory.garbage_collect(Default::default).is_ok());
    assert!(
        !managed_directory.exists(test_path).unwrap(),
        "The file should have been deleted"
    );
}

#[test]
fn test_write_commit_fails() -> ld_lucivy::Result<()> {
    let _fail_scenario_guard = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = Index::create_in_ram(schema_builder.build());

    let mut index_writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000)?;
    for _ in 0..100 {
        index_writer.add_document(doc!(text_field => "a"))?;
    }
    index_writer.commit()?;
    fail::cfg("save_metas", "return(error_write_failed)").unwrap();
    for _ in 0..100 {
        index_writer.add_document(doc!(text_field => "b"))?;
    }
    assert!(index_writer.commit().is_err());

    let num_docs_containing = |s: &str| {
        let term_a = Term::from_field_text(text_field, s);
        index.reader()?.searcher().doc_freq(&term_a)
    };
    assert_eq!(num_docs_containing("a")?, 100);
    assert_eq!(num_docs_containing("b")?, 0);
    Ok(())
}

// Motivated by
// - https://github.com/quickwit-oss/quickwit/issues/730
// Details at
// - https://github.com/quickwit-oss/tantivy/issues/1198
#[test]
fn test_fail_on_flush_segment() -> ld_lucivy::Result<()> {
    let _fail_scenario_guard = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = Index::create_in_ram(schema_builder.build());
    let index_writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000)?;
    fail::cfg("FieldSerializer::close_term", "return(simulatederror)").unwrap();
    for i in 0..100_000 {
        if index_writer
            .add_document(doc!(text_field => format!("hellohappytaxpayerlongtokenblabla{}", i)))
            .is_err()
        {
            return Ok(());
        }
    }
    panic!("add_document should have returned an error");
}

// `test_fail_on_flush_segment_but_one_worker_remains` is gone (20 November 2026): it required a later `add_document`
// to fail after a worker's flush failed, which lucivy never promised: on luciepc the error reached `add_document` at
// the 93 149th document in one run and never within a million in another. What lucivy does promise, and what
// `test_failpoints_documents_accepted_after_a_failed_flush_are_indexed_or_the_commit_fails` checks, is that no accepted
// document is lost without the commit saying so.

#[test]
fn test_fail_on_commit_segment() -> ld_lucivy::Result<()> {
    let _fail_scenario_guard = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = Index::create_in_ram(schema_builder.build());
    let mut index_writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000)?;
    fail::cfg("FieldSerializer::close_term", "return(simulatederror)").unwrap();
    for i in 0..10 {
        index_writer
            .add_document(doc!(text_field => format!("hellohappytaxpayerlongtokenblabla{}", i)))?;
    }
    assert!(index_writer.commit().is_err());
    Ok(())
}

/// A RAM index with a shard dictionary (`sfx_version` 4): `create_in_ram` alone has none.
fn dictionary_index(schema: Schema) -> Index {
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema).settings(settings).create_in_ram().unwrap();
    assert!(index.sfx_dictionary().is_some(), "a dictionary index");
    index
}

/// Ids that the live segments' `.gmap`s cite and no live dictionary generation holds a text for: words lost.
fn lost_words(index: &Index) -> usize {
    use ld_lucivy::suffix_fst::gmap::GmapReader;
    let reader = index.reader().unwrap();
    reader.reload().unwrap();
    let dictionary = index.sfx_dictionary().expect("a dictionary index");
    let mut lost = 0;
    for segment in reader.searcher().segment_readers() {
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
    lost
}

/// **A compaction that did not see a segment keeps its texts one more cycle** (19 November 2026, the lost words
/// of rag3weaver's code base). The compaction of the shard dictionary keeps the ids the committed segments'
/// `.gmap`s cite; on the host, a segment outside that view — the failpoint hides one here — lost the texts only it
/// cited, silently. The dead texts now go to a reprieve generation, still read, for one cycle; the next
/// compaction keeps those a `.gmap` cites again and names the segment that cites them.
#[test]
fn test_failpoints_a_compaction_that_misses_a_segment_loses_no_word() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = dictionary_index(schema_builder.build());
    let mut index_writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000)?;
    index_writer.add_document(doc!(text_field => "fn seenword alpha"))?;
    index_writer.commit()?;
    index_writer.add_document(doc!(text_field => "fn hiddenword beta"))?;
    index_writer.commit()?;
    assert_eq!(lost_words(&index), 0);

    fail::cfg("compact_dictionary::hide_segments", "1*return").unwrap();
    index_writer.compact_dictionary()?;
    fail::remove("compact_dictionary::hide_segments");
    assert_eq!(lost_words(&index), 0, "the texts of the hidden segment are in reprieve, still read");

    let report = index_writer.compact_dictionary()?;
    assert!(!report.revived.is_empty(), "the next compaction keeps the texts cited again: {report:?}");
    assert!(report.revived.iter().all(|r| r.contains("segment ")), "and names the segment: {:?}", report.revived);
    assert_eq!(lost_words(&index), 0, "kept after the reprieve");
    index_writer.compact_dictionary()?;
    assert_eq!(lost_words(&index), 0, "kept for good");
    Ok(())
}

/// **A dead text leaves after its reprieve** (19 November 2026): a word only a deleted document held goes to the
/// reprieve generation at the first compaction, and out of the dictionary at the second.
#[test]
fn test_failpoints_a_dead_text_leaves_after_its_reprieve() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = dictionary_index(schema_builder.build());
    let mut index_writer: IndexWriter = index.writer_with_num_threads(1, 15_000_000)?;
    index_writer.add_document(doc!(text_field => "fn keptword alpha"))?;
    index_writer.add_document(doc!(text_field => "fn deadword gamma"))?;
    index_writer.commit()?;
    index_writer.delete_term(Term::from_field_text(text_field, "deadword"));
    index_writer.commit()?;
    // A merge drops the dead document's ids from the `.gmap`.
    index_writer.compact(1_000_000)?;
    let first = index_writer.compact_dictionary()?;
    let second = index_writer.compact_dictionary()?;
    assert!(first.reprieved > 0, "the first compaction puts the dead texts in reprieve: {first:?}");
    assert!(second.texts_after < first.texts_after + first.reprieved, "the second one lets them go: {first:?} then {second:?}");
    assert!(second.revived.is_empty(), "nothing came back: {second:?}");
    assert_eq!(lost_words(&index), 0);
    Ok(())
}

/// **After a failed flush, every accepted document is indexed, or the commit says it was not** (20 November 2026,
/// ticket `docs/lucivy/tickets/2026-11-19-un-flush-en-echec-ne-refuse-pas-les-ajouts-suivants.md` in rag3db).
/// `test_fail_on_flush_segment_but_one_worker_remains` expects `add_document` to fail after a worker's flush fails,
/// and it never does. What matters is not the refusal but the count: a document `add_document` accepted and the
/// commit then dropped would be a silent loss.
#[test]
fn test_failpoints_documents_accepted_after_a_failed_flush_are_indexed_or_the_commit_fails() -> ld_lucivy::Result<()> {
    let _fail_scenario_guard = fail::FailScenario::setup();
    let mut schema_builder = Schema::builder();
    let text_field = schema_builder.add_text_field("text", TEXT);
    let index = Index::create_in_ram(schema_builder.build());
    let mut index_writer: IndexWriter = index.writer_with_num_threads(2, 30_000_000)?;
    fail::cfg("FieldSerializer::close_term", "1*return(simulatederror)").unwrap();
    let mut accepted = 0u64;
    for i in 0..100_000 {
        if index_writer.add_document(doc!(text_field => format!("hellohappytaxpayerlongtokenblabla{i}"))).is_err() {
            break;
        }
        accepted += 1;
    }
    fail::remove("FieldSerializer::close_term");
    match index_writer.commit() {
        Err(e) => eprintln!("accepted {accepted}, the commit failed and says so: {e}"),
        Ok(_) => {
            let reader = index.reader()?;
            reader.reload()?;
            let indexed = reader.searcher().num_docs();
            eprintln!("accepted {accepted}, indexed {indexed}");
            assert_eq!(indexed, accepted, "a committed index holds every accepted document");
        }
    }
    Ok(())
}

/// **The collection never deletes `generations.json` written while it runs** (1 December 2026). The managed directory
/// registers a file before it creates it: a collection that listed the living files in between saw `generations.json`
/// managed and absent, so not living, and deleted it once written. Since lucivy 4.6 a shard writes it once per tagged
/// commit, and lost its list of kept generations ("its floor of 1 is None", `main` red once in CI). The door
/// `ManagedDirectory::gc_before_delete` writes the file between the list and the deletion, every time.
#[test]
fn the_collection_never_deletes_generations_json_written_while_it_runs() {
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Schema::builder();
    let text = builder.add_text_field("text", TEXT);
    let index = Index::create_in_dir(dir.path(), builder.build()).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
    writer.add_document(doc!(text => "a document")).unwrap();
    writer.commit().unwrap();
    let name = std::path::Path::new(ld_lucivy::index::TAGGED_GENERATIONS_FILE);
    let state = br#"{"kept":[1],"current":1}"#.to_vec();
    // Managed and absent: registered by the managed directory, not yet on disk.
    index.directory().atomic_write(name, &state).unwrap();
    let path = dir.path().join(name);
    std::fs::remove_file(&path).unwrap();
    let written = path.clone();
    // Once: the file is written between the first collection's list and its deletion, as by a commit in between.
    let once = std::sync::atomic::AtomicBool::new(false);
    fail::cfg_callback("ManagedDirectory::gc_before_delete", move || {
        if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            std::fs::write(&written, &state).unwrap();
        }
    }).unwrap();
    writer.garbage_collect_files().unwrap();
    fail::remove("ManagedDirectory::gc_before_delete");
    assert!(path.exists(), "the collection deleted generations.json, written while it ran");
}

/// `(minted, missing)`: the ids below the next id that the live dictionary of `index` names for `field`, and those of
/// them no part it opened holds a text for (ids are dense per field; nothing here deletes a document).
fn dictionary_holes(index: &Index, field: ld_lucivy::schema::Field) -> (u64, u64) {
    let Some(dictionary) = index.sfx_dictionary() else { return (0, 0) };
    let minted = dictionary.meta().next_ids.get(&field.field_id()).copied().unwrap_or(0);
    let texts = dictionary.field(field.field_id()).and_then(|f| f.termtexts_reader());
    let missing = (0..minted).filter(|&id| !texts.as_ref().is_some_and(|t| t.text(id as u32).is_some())).count() as u64;
    (minted, missing)
}

/// **An index opened while a fold lands still finds the words of the folded pairs** (24 December 2026). `Index::open`
/// reads `meta.json` and then opens the shard dictionary it names, without the meta lock the reload takes. The door
/// `Index::open#before_dictionary` holds a second `Index` between the two while the writer folds the pending pair
/// that `meta.json` named, writes the new `meta.json`, deletes the consumed pair and collects. Released, the second
/// index must find the word of that pair, at its first search and after a reload.
#[test]
fn test_failpoints_an_index_opened_while_a_fold_lands_finds_the_folded_words() -> ld_lucivy::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::suffix_fst::dictionary::find_pair;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;

    // 1. The fold slot is held through the first commit: its pair stays pending in `meta.json`.
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => "quillmarrow under the copper lantern"))?;
    writer.commit()?;
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert!(!pending.is_empty(), "meta.json names the first commit's pair as pending");
    index.dictionary_fold().finish();

    // 2. A second `Index` on the same directory, held after it read `meta.json`.
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("Index::open#before_dictionary", move || {
        if !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    let path = dir.path().to_path_buf();
    let opener = std::thread::spawn(move || Index::open(MmapDirectory::open(&path).unwrap()));
    reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the second index reached the door");

    // 3. Meanwhile the writer commits again: the fold takes both pairs, `meta.json` names the generation, the consumed
    // pairs are deleted, the files collected.
    writer.add_document(doc!(text => "a heron folds its wings at dusk"))?;
    writer.commit()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        index.dictionary_fold().wait_settled();
        let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
        let folded = on_disk.pending_segments.iter().all(|u| !pending.contains(u));
        let deleted = pending.iter().all(|u| find_pair(index.directory(), u, text.field_id()).is_none());
        if folded && deleted {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the fold did not land: {on_disk:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    writer.garbage_collect_files()?;

    // 4. Released: a reader of the second index, a search, a reload, a search.
    release_tx.send(()).unwrap();
    let opened = opener.join().unwrap()?;
    fail::remove("Index::open#before_dictionary");
    let (minted, missing) = dictionary_holes(&opened, text);
    eprintln!("dictionary of the second index right after Index::open: {missing} of {minted} minted ids without a text; its meta: {:?}",
        opened.sfx_dictionary().map(|d| d.meta().clone()));
    let query = ContainsQueryV3::new(text, "quillmarrow".to_string());
    let reader = opened.reader()?;
    let first = reader.searcher().search(&query, &Count)?;
    let (minted, missing) = dictionary_holes(&opened, text);
    eprintln!("after reader(): {first} document(s) found; dictionary {missing} of {minted} minted ids without a text");
    reader.reload()?;
    let after_reload = reader.searcher().search(&query, &Count)?;
    let (minted, missing) = dictionary_holes(&opened, text);
    eprintln!("after reload(): {after_reload} document(s) found; dictionary {missing} of {minted} minted ids without a text");
    assert_eq!(first, 1, "the second index finds the word of the folded pair at its first search");
    assert_eq!(after_reload, 1, "and after a reload");
    Ok(())
}

/// **A reader whose reload lands across a fold still finds the folded words, with no second reload** (24 December
/// 2026, ticket `docs/tickets/2026-12-24-un-dictionnaire-ouvert-pendant-un-repli-peut-perdre-des-paires-en-silence.md`,
/// window 2). `open_segment_readers` takes the meta lock, reads `meta.json` and opens the dictionary it names. The writer
/// deletes the pairs a fold consumed in `delete_consumed_pairs`, right after `save_metas`, without that lock. The door
/// `Index::load_metas#before_dictionary` holds a reader of a second `Index` after it read `meta.json` (still naming
/// the pending pair) and before it opens the dictionary, while the writer folds, writes `meta.json` and deletes the
/// pair. Released, the reader must find the word of that pair at its first search. Red at `d78565045` (0 documents,
/// no error); since `delete_consumed_pairs` tries the meta lock, the pair is kept while the reader holds it.
#[test]
fn test_failpoints_a_reader_whose_reload_lands_across_a_fold_finds_the_folded_words() -> ld_lucivy::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::{Lock, MmapDirectory, META_LOCK};
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::suffix_fst::dictionary::find_pair;
    use ld_lucivy::ReloadPolicy;

    const READER_THREAD: &str = "reader-held-at-the-door";
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    // The second index, opened before anything is committed: its dictionary is empty, so its first reader opens the
    // one `meta.json` names.
    let opened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;

    // 1. The fold slot is held through the first commit: its pair stays pending in `meta.json`.
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => "brambleshade over the tin rooftops"))?;
    writer.commit()?;
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert!(!pending.is_empty(), "meta.json names the first commit's pair as pending");
    assert!(pending.iter().all(|u| find_pair(index.directory(), u, text.field_id()).is_some()), "the pair is on disk");
    index.dictionary_fold().finish();

    // 2. A reader of the second index, held after its reload read `meta.json`, before the dictionary is opened. Only
    // the thread named here stops: the writer reads `meta.json` through the same door.
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("Index::load_metas#before_dictionary", move || {
        if std::thread::current().name() == Some(READER_THREAD) && !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    let for_reader = opened.clone();
    let reader_thread = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn(move || {
        for_reader.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()
    }).unwrap();
    reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the reader reached the door");
    let try_meta_lock = Lock { filepath: META_LOCK.filepath.clone(), is_blocking: false };
    let lock_held = index.directory().acquire_lock(&try_meta_lock).is_err();
    eprintln!("reader held at the door; the meta lock is {}", if lock_held { "held" } else { "FREE" });

    // 3. Meanwhile the writer commits again: the fold takes both pairs, `save_metas` writes the generation, and
    // `delete_consumed_pairs` deletes the consumed pairs — no collection is asked for.
    writer.add_document(doc!(text => "a lantern hums beside the pier"))?;
    writer.commit()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        index.dictionary_fold().wait_settled();
        let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
        let folded = on_disk.pending_segments.iter().all(|u| !pending.contains(u));
        if folded {
            // The fold's `meta.json` is written: let its deletion of the consumed pairs run, or skip.
            index.dictionary_fold().wait_settled();
            let deleted = pending.iter().all(|u| find_pair(index.directory(), u, text.field_id()).is_none());
            eprintln!("while the reader holds the meta lock: meta.json names {:?}, the consumed pair is {}",
                on_disk, if deleted { "deleted" } else { "kept" });
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the fold did not land: {on_disk:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // 4. Released: the reader finishes its reload; one search, no second reload.
    release_tx.send(()).unwrap();
    let reader: ld_lucivy::IndexReader = reader_thread.join().unwrap()?;
    fail::remove("Index::load_metas#before_dictionary");
    let (minted, missing) = dictionary_holes(&opened, text);
    eprintln!("dictionary of the reader: {missing} of {minted} minted ids without a text; its meta: {:?}",
        opened.sfx_dictionary().map(|d| d.meta().clone()));
    let found = reader.searcher().search(&ContainsQueryV3::new(text, "brambleshade".to_string()), &Count)?;
    eprintln!("first search, no second reload: {found} document(s) found");
    assert_eq!(found, 1, "the reader finds the word of the consumed pair, with no second reload");
    Ok(())
}

/// A dictionary index on disk, its writer, and a first commit whose pair stays pending in `meta.json` (the fold slot
/// held through it): `(index, writer, field, pending segment uuids)`.
fn dictionary_index_with_a_pending_pair(dir: &Path, words: &str) -> ld_lucivy::Result<(Index, IndexWriter, ld_lucivy::schema::Field, Vec<String>)> {
    use ld_lucivy::suffix_fst::dictionary::find_pair;
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir)?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => words))?;
    writer.commit()?;
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert!(!pending.is_empty(), "meta.json names the first commit's pair as pending");
    assert!(pending.iter().all(|u| find_pair(index.directory(), u, text.field_id()).is_some()), "the pair is on disk");
    index.dictionary_fold().finish();
    Ok((index, writer, text, pending))
}

/// Wait until `meta.json` names none of `pending` (a fold consumed them) and the fold's write of it is settled.
fn wait_folded(index: &Index, pending: &[String]) -> ld_lucivy::Result<ld_lucivy::index::SfxDictionaryMeta> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        index.dictionary_fold().wait_settled();
        let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
        if on_disk.pending_segments.iter().all(|u| !pending.contains(u)) {
            index.dictionary_fold().wait_settled();
            return Ok(on_disk);
        }
        assert!(std::time::Instant::now() < deadline, "the fold did not land: {on_disk:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// **A consumed pair is not deleted while the meta lock is held, and leaves at the next commit** (24 December 2026).
/// `delete_consumed_pairs` tries the meta lock without waiting: held — here by the test, as by a reader reloading — the
/// pair the fold consumed stays on disk; `meta.json` no longer names it, so no reader opens it. Released, the next
/// commit deletes it.
#[test]
fn test_failpoints_a_consumed_pair_waits_for_the_meta_lock_and_leaves_at_the_next_commit() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::{Lock, META_LOCK};
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::suffix_fst::dictionary::find_pair;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let (index, mut writer, text, pending) = dictionary_index_with_a_pending_pair(dir.path(), "thistlecrown by the mill pond")?;
    let on_disk_pair = |index: &Index| pending.iter().any(|u| find_pair(index.directory(), u, text.field_id()).is_some());

    let meta_lock = index.directory().acquire_lock(&Lock { filepath: META_LOCK.filepath.clone(), is_blocking: false })
        .expect("the meta lock is free");
    writer.add_document(doc!(text => "gulls argue over the harbour"))?;
    writer.commit()?;
    let on_disk = wait_folded(&index, &pending)?;
    let kept = on_disk_pair(&index);
    eprintln!("meta lock held: meta.json names {on_disk:?}; the consumed pair is {}", if kept { "kept" } else { "deleted" });
    assert!(kept, "the consumed pair is not deleted while the meta lock is held");
    assert!(on_disk.pending_segments.iter().all(|u| !pending.contains(u)), "and meta.json no longer names it");
    drop(meta_lock);

    writer.add_document(doc!(text => "a kettle sings in the back room"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let left = on_disk_pair(&index);
    eprintln!("meta lock released, next commit: the consumed pair is {}", if left { "still there" } else { "deleted" });
    assert!(!left, "the next commit deletes the consumed pair");

    let reader = index.reader()?;
    reader.reload()?;
    let found = reader.searcher().search(&ContainsQueryV3::new(text, "thistlecrown".to_string()), &Count)?;
    eprintln!("the word of the consumed pair: {found} document(s) found");
    assert_eq!(found, 1, "its word is found in the generation that folded it");
    Ok(())
}

/// **A dictionary part the meta names and the disk lacks, even after a second read, is an error that names it**
/// (24 December 2026). Before, `SfxDictionary::open_with` skipped it in silence and its words answered nothing.
#[test]
fn test_failpoints_a_dictionary_part_gone_for_good_is_an_error_that_names_it() -> ld_lucivy::Result<()> {
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::suffix_fst::dictionary::find_pair;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let (index, writer, text, pending) = dictionary_index_with_a_pending_pair(dir.path(), "mossgrave beneath the old bridge")?;
    // The pair is deleted and meta.json still names it: no meta written since replaces it.
    for uuid in &pending {
        let (sfx, texts) = find_pair(index.directory(), uuid, text.field_id()).expect("the pair is on disk");
        index.directory().delete(&sfx).unwrap();
        index.directory().delete(&texts).unwrap();
    }
    drop(writer);
    match Index::open(MmapDirectory::open(dir.path()).unwrap()) {
        Ok(opened) => {
            let (minted, missing) = dictionary_holes(&opened, text);
            panic!("Index::open opened a dictionary without the pair meta.json names: {missing} of {minted} minted ids without a text");
        }
        Err(e) => {
            let message = e.to_string();
            eprintln!("Index::open: {message}");
            assert!(pending.iter().all(|u| message.contains(u.as_str())), "the error names the missing pair: {message}");
        }
    }
    Ok(())
}

/// **A reader whose reload lands across a fold of a writer that ignores the meta lock still finds the folded words,
/// or fails — never zero results without an error** (24 December 2026). A writer of an older lucivy, in another
/// process, deletes the consumed pairs without trying the meta lock. The door `Index::load_metas#before_dictionary`
/// holds a reader (`ReloadPolicy::Manual`) after it read `meta.json`; the writer folds and writes `meta.json`, and the
/// test deletes the consumed pair itself, as that writer would. Released, the reader reads `meta.json` again.
#[test]
fn test_failpoints_a_reader_across_a_fold_of_a_writer_that_ignores_the_meta_lock_never_answers_nothing_in_silence() -> ld_lucivy::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::suffix_fst::dictionary::find_pair;
    use ld_lucivy::ReloadPolicy;

    const READER_THREAD: &str = "reader-held-at-the-door";
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    let opened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;

    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => "cinderwhistle along the quay"))?;
    writer.commit()?;
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert!(!pending.is_empty(), "meta.json names the first commit's pair as pending");
    index.dictionary_fold().finish();

    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback("Index::load_metas#before_dictionary", move || {
        if std::thread::current().name() == Some(READER_THREAD) && !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    let for_reader = opened.clone();
    let reader_thread = std::thread::Builder::new().name(READER_THREAD.to_string()).spawn(move || {
        for_reader.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()
    }).unwrap();
    reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the reader reached the door");

    writer.add_document(doc!(text => "rope coils on a wet deck"))?;
    writer.commit()?;
    let on_disk = wait_folded(&index, &pending)?;
    // The writer that ignores the meta lock: the consumed pair deleted under the reader.
    for uuid in &pending {
        if let Some((sfx, texts)) = find_pair(index.directory(), uuid, text.field_id()) {
            index.directory().delete(&sfx).unwrap();
            index.directory().delete(&texts).unwrap();
        }
    }
    assert!(pending.iter().all(|u| find_pair(index.directory(), u, text.field_id()).is_none()), "the consumed pair is gone");
    eprintln!("reader held at the door; meta.json names {on_disk:?}; the consumed pair is deleted by a writer that ignores the meta lock");

    release_tx.send(()).unwrap();
    let reader: ld_lucivy::Result<ld_lucivy::IndexReader> = reader_thread.join().unwrap();
    fail::remove("Index::load_metas#before_dictionary");
    let (minted, missing) = dictionary_holes(&opened, text);
    eprintln!("dictionary of the reader: {missing} of {minted} minted ids without a text; its meta: {:?}",
        opened.sfx_dictionary().map(|d| d.meta().clone()));
    match reader {
        Err(e) => eprintln!("the reader failed, and says so: {e}"),
        Ok(reader) => {
            let found = reader.searcher().search(&ContainsQueryV3::new(text, "cinderwhistle".to_string()), &Count)?;
            eprintln!("first search, no second reload: {found} document(s) found");
            assert_eq!(found, 1, "a reader that did not fail finds the word of the consumed pair");
        }
    }
    Ok(())
}

/// **A reload of the writer's own index between the commit's swap of the dictionary and its `meta.json` loses no
/// word, not even after a reopen** (24 December 2026). `fold_new_texts` swaps the live dictionary in RAM for one that
/// names the new segment's pair, without moving `next_generation`; `save_metas` writes it later, from that live
/// dictionary. A reload in between, on the same `Index`, reads the `meta.json` of before: the guard against a
/// dictionary ahead of the disk looks at `next_generation` only, so the dictionary may be reopened without the new
/// pair, the commit then writes a meta that does not name it, and `delete_consumed_pairs` deletes it. The door
/// `commit::after_fold_new_texts` holds the commit there while the reader of the same index reloads; a fold already
/// running (the slot held here) does not take the pair either.
#[test]
fn test_failpoints_a_reload_between_the_commit_swap_and_its_meta_loses_no_word() -> ld_lucivy::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::ReloadPolicy;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a fox crosses the frozen field"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let reader: ld_lucivy::IndexReader = index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?;
    let meta_json = |index: &Index| -> ld_lucivy::Result<Option<ld_lucivy::index::SfxDictionaryMeta>> {
        let bytes = index.directory().atomic_read(Path::new("meta.json")).unwrap();
        Ok(index.parse_metas(&String::from_utf8(bytes).unwrap())?.sfx_dictionary)
    };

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
            bounded_release(&release_rx);
        }
    }).unwrap();
    let committer = std::thread::spawn(move || -> ld_lucivy::Result<IndexWriter> {
        writer.add_document(doc!(text => "larkspurveil on the garden wall"))?;
        writer.commit()?;
        Ok(writer)
    });
    reached_rx.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the commit reached the door");
    eprintln!("commit held after fold_new_texts: the live dictionary names {:?}; meta.json names {:?}",
        index.sfx_dictionary().map(|d| d.meta().clone()), meta_json(&index)?);
    reader.reload()?;
    eprintln!("after the reload of the same index: the live dictionary names {:?}", index.sfx_dictionary().map(|d| d.meta().clone()));
    release_tx.send(()).unwrap();
    let writer = committer.join().unwrap()?;
    fail::remove("commit::after_fold_new_texts");
    index.dictionary_fold().finish();
    eprintln!("after the commit: meta.json names {:?}", meta_json(&index)?);

    reader.reload()?;
    let query = ContainsQueryV3::new(text, "larkspurveil".to_string());
    let found_here = reader.searcher().search(&query, &Count)?;
    let (minted, missing) = dictionary_holes(&index, text);
    eprintln!("same index, after the commit and a reload: {found_here} document(s) found; dictionary {missing} of {minted} minted ids without a text");
    drop(reader);
    drop(writer);
    drop(index);

    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found_reopened = reopened.reader()?.searcher().search(&query, &Count)?;
    let (minted, missing) = dictionary_holes(&reopened, text);
    eprintln!("index reopened: {found_reopened} document(s) found; dictionary {missing} of {minted} minted ids without a text; meta {:?}",
        reopened.sfx_dictionary().map(|d| d.meta().clone()));
    assert_eq!(found_here, 1, "the word of the commit is found on the same index");
    assert_eq!(found_reopened, 1, "and after a reopen: no word lost on disk");
    Ok(())
}

/// **A reader behind the disk always catches up** (24 December 2026): the guard that keeps a dictionary ahead of the
/// disk never keeps one that is behind. A second `Index` opened at the first commit, reloaded after a later commit and
/// its fold, takes the parts of the new `meta.json` and finds the later word; a reopen does too.
#[test]
fn test_failpoints_a_reader_behind_the_disk_always_catches_up() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;
    use ld_lucivy::ReloadPolicy;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "an owl waits in the barn"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let behind = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let reader: ld_lucivy::IndexReader = behind.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?;

    for words in ["quarrypeal by the chalk cliffs", "a sledge rests against the fence", "harrowmint in the far meadow"] {
        writer.add_document(doc!(text => words))?;
        writer.commit()?;
        index.dictionary_fold().wait_settled();
    }
    let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
    reader.reload()?;
    let held = behind.sfx_dictionary().expect("a dictionary").meta().clone();
    let count = |reader: &ld_lucivy::IndexReader, word: &str| reader.searcher().search(&ContainsQueryV3::new(text, word.to_string()), &Count);
    let (found_first, found_last) = (count(&reader, "quarrypeal")?, count(&reader, "harrowmint")?);
    eprintln!("disk names {on_disk:?}; the reader behind, reloaded, holds {held:?}; found {found_first} and {found_last}");
    assert!(held.generations == on_disk.generations && held.pending_segments == on_disk.pending_segments,
        "the reader behind takes the parts of the new meta.json");
    assert_eq!((found_first, found_last), (1, 1), "and finds the later words");
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found_reopened = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "harrowmint".to_string()), &Count)?;
    eprintln!("reopened: {found_reopened} found");
    assert_eq!(found_reopened, 1);
    Ok(())
}

/// **A commit that fails, then a rollback, leaves no dictionary ahead of the disk and no hole in the ids**
/// (24 December 2026). `fold_new_texts` names the commit's pair in RAM and its ids are minted; `save_metas` fails.
/// The rollback brings the dictionary back to `meta.json`: the same parts, the same next ids, and the words written
/// after it take the next ids with no hole, after a reopen too.
#[test]
fn test_failpoints_a_failed_commit_then_a_rollback_leaves_no_dictionary_ahead_and_no_hole() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "the ferry leaves at dawn"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let before = index.load_metas()?.sfx_dictionary.expect("a dictionary");

    writer.add_document(doc!(text => "brindlewort grows by the sluice"))?;
    // No background fold: its own meta.json would commit the pair the failed commit named.
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    fail::cfg("save_metas", "return(error_write_failed)").unwrap();
    let failed = writer.commit();
    fail::remove("save_metas");
    eprintln!("the commit: {:?}; the live dictionary names {:?}", failed.as_ref().map(|_| ()), index.sfx_dictionary().map(|d| (d.meta().clone(), d.next_ids())));
    assert!(failed.is_err(), "the commit fails");
    index.dictionary_fold().finish();
    writer.rollback()?;
    let held = index.sfx_dictionary().expect("a dictionary");
    let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
    eprintln!("after the rollback: the live dictionary names {:?}, next ids {:?}; meta.json names {on_disk:?}", held.meta(), held.next_ids());
    assert!(held.same_parts(&on_disk), "the rollback brings the dictionary back to meta.json");
    assert_eq!(held.next_ids(), on_disk.next_ids, "and its next ids");
    assert_eq!(on_disk, before, "meta.json is the one before the failed commit");

    writer.add_document(doc!(text => "a lamp swings in the signal box"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let (minted, missing) = dictionary_holes(&reopened, text);
    let searcher = reopened.reader()?.searcher();
    let found_after = searcher.search(&ContainsQueryV3::new(text, "signal".to_string()), &Count)?;
    let found_rolled_back = searcher.search(&ContainsQueryV3::new(text, "brindlewort".to_string()), &Count)?;
    eprintln!("reopened: {missing} of {minted} minted ids without a text; the word after: {found_after}, the word rolled back: {found_rolled_back}");
    assert_eq!(missing, 0, "no hole in the ids");
    assert_eq!(found_after, 1);
    assert_eq!(found_rolled_back, 0, "the rolled back document is gone");
    Ok(())
}

/// Every `(id, text)` the live dictionary of `index` holds for `field`, and the ids that carry two different texts.
fn ids_with_two_texts(index: &Index, field: ld_lucivy::schema::Field) -> Vec<(u32, String, String)> {
    let Some(dictionary) = index.sfx_dictionary() else { return Vec::new() };
    let Some(texts) = dictionary.field(field.field_id()).and_then(|f| f.termtexts_reader()) else { return Vec::new() };
    let mut seen: std::collections::HashMap<u32, String> = Default::default();
    let mut twice = Vec::new();
    for (id, text, _) in texts.iter() {
        match seen.get(&id) {
            Some(first) if first != text => twice.push((id, first.clone(), text.to_string())),
            Some(_) => {}
            None => { seen.insert(id, text.to_string()); }
        }
    }
    twice
}

/// **A handle with no writer always takes the dictionary of the disk, even an older one** (24 December 2026, review
/// of `8d635a9`). Only a writer can be ahead of the disk. A second `Index` without a writer, after `meta.json` went
/// back to an earlier one (as a revert writes it), must hold the dictionary that meta names, not keep its own because
/// its `next_generation` is higher.
#[test]
fn test_failpoints_a_handle_without_a_writer_always_takes_the_dictionary_of_the_disk() -> ld_lucivy::Result<()> {
    use ld_lucivy::directory::MmapDirectory;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a wren on the gate"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let earlier = index.directory().atomic_read(Path::new("meta.json")).unwrap();
    for words in ["moss on the north wall", "a cart without its wheel"] {
        writer.add_document(doc!(text => words))?;
        writer.commit()?;
        index.dictionary_fold().wait_settled();
    }
    drop(writer);
    let other = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    index.directory().atomic_write(Path::new("meta.json"), &earlier).unwrap();
    let wanted = other.parse_metas(&String::from_utf8(earlier).unwrap())?.sfx_dictionary.expect("a dictionary");
    other.load_metas()?;
    let held = other.sfx_dictionary().expect("a dictionary").meta().clone();
    eprintln!("meta.json went back to {wanted:?}; the handle without a writer holds {held:?}");
    assert_eq!(held, wanted, "a handle without a writer holds the dictionary of the disk");
    Ok(())
}

/// A directory whose reads of the files a name contains (both substrings) fail with an I/O error — not "absent" —
/// while `broken` holds that name: a store that answers badly, too many open files.
#[derive(Clone, Debug)]
struct FlakyDirectory {
    inner: Box<dyn Directory>,
    broken: std::sync::Arc<std::sync::Mutex<Option<(String, String)>>>,
}

impl FlakyDirectory {
    fn fails(&self, path: &Path) -> Option<ld_lucivy::directory::error::OpenReadError> {
        let name = path.to_string_lossy();
        let broken = self.broken.lock().unwrap();
        let (a, b) = broken.as_ref()?;
        (name.contains(a.as_str()) && name.contains(b.as_str())).then(|| ld_lucivy::directory::error::OpenReadError::IoError {
            io_error: std::sync::Arc::new(std::io::Error::other("the store does not answer")),
            filepath: path.to_path_buf(),
        })
    }
}

impl Directory for FlakyDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<std::sync::Arc<dyn ld_lucivy::directory::FileHandle>, ld_lucivy::directory::error::OpenReadError> {
        if let Some(e) = self.fails(path) { return Err(e); }
        self.inner.get_file_handle(path)
    }
    fn delete(&self, path: &Path) -> Result<(), ld_lucivy::directory::error::DeleteError> { self.inner.delete(path) }
    fn exists(&self, path: &Path) -> Result<bool, ld_lucivy::directory::error::OpenReadError> {
        if let Some(e) = self.fails(path) { return Err(e); }
        self.inner.exists(path)
    }
    fn open_write(&self, path: &Path) -> Result<ld_lucivy::directory::WritePtr, ld_lucivy::directory::error::OpenWriteError> { self.inner.open_write(path) }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, ld_lucivy::directory::error::OpenReadError> { self.inner.atomic_read(path) }
    fn atomic_write(&self, path: &Path, data: &[u8]) -> std::io::Result<()> { self.inner.atomic_write(path, data) }
    fn atomic_write_unsynced(&self, path: &Path, data: &[u8]) -> std::io::Result<()> { self.inner.atomic_write_unsynced(path, data) }
    fn persist_pending(&self) -> std::io::Result<()> { self.inner.persist_pending() }
    fn sync_directory(&self) -> std::io::Result<()> { self.inner.sync_directory() }
    fn defers_syncs(&self) -> bool { self.inner.defers_syncs() }
    fn acquire_lock(&self, lock: &ld_lucivy::directory::Lock) -> Result<ld_lucivy::directory::DirectoryLock, ld_lucivy::directory::error::LockError> { self.inner.acquire_lock(lock) }
    fn watch(&self, callback: ld_lucivy::directory::WatchCallback) -> ld_lucivy::Result<ld_lucivy::directory::WatchHandle> { self.inner.watch(callback) }
}

/// **A dictionary pair that cannot be read is not an absent pair** (24 December 2026, review of `8d635a9`). A fold
/// that met an I/O error on a pending pair skipped it, wrote a generation without its texts, and the pair left
/// `meta.json` and was deleted as consumed: its words were lost. Only "the file does not exist" is skipped; any
/// other error stops the fold, and the pair stays pending, on disk, until a fold can read it.
#[test]
fn test_failpoints_a_pair_that_cannot_be_read_is_neither_folded_away_nor_deleted() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    drop(ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?);
    let broken = std::sync::Arc::new(std::sync::Mutex::new(None));
    let flaky = FlakyDirectory { inner: Box::new(MmapDirectory::open(dir.path()).unwrap()), broken: broken.clone() };
    let index = Index::open(flaky)?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    assert!(index.dictionary_fold().begin(), "the fold slot is free");
    writer.add_document(doc!(text => "pebblethorn under the eaves"))?;
    writer.commit()?;
    let pending = index.load_metas()?.sfx_dictionary.expect("a dictionary").pending_segments;
    assert_eq!(pending.len(), 1, "meta.json names the first commit's pair");
    index.dictionary_fold().finish();
    let pair_on_disk = || std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok())
        .any(|e| { let n = e.file_name().to_string_lossy().to_string(); n.contains(&pending[0]) && n.contains("minted") });

    *broken.lock().unwrap() = Some((pending[0].clone(), "minted".to_string()));
    writer.add_document(doc!(text => "a gull on the slipway"))?;
    // The commit opens the dictionary that names the unreadable pair: it may refuse, saying so — never fold it away.
    let second = writer.commit();
    eprintln!("the commit while the pair is unreadable: {:?}", second.as_ref().map(|_| ()));
    index.dictionary_fold().wait_settled();
    let on_disk = index.load_metas()?.sfx_dictionary.expect("a dictionary");
    let named = on_disk.pending_segments.contains(&pending[0]);
    let kept = pair_on_disk();
    eprintln!("its pair unreadable, after a commit and its fold: meta.json names {on_disk:?}; the pair is {} meta.json and {} on disk",
        if named { "in" } else { "out of" }, if kept { "still" } else { "no longer" });
    *broken.lock().unwrap() = None;
    assert!(kept, "an unreadable pair is not deleted");
    assert!(named, "an unreadable pair stays pending in meta.json");

    writer.add_document(doc!(text => "a lantern on the jetty"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let reader = index.reader()?;
    reader.reload()?;
    let found = reader.searcher().search(&ContainsQueryV3::new(text, "pebblethorn".to_string()), &Count)?;
    eprintln!("readable again, after a commit: {found} document(s) found");
    assert_eq!(found, 1, "readable again, its words are folded and found");
    Ok(())
}

/// **A new writer on a handle a dropped writer used loses no word** (24 December 2026, review of `8d635a9`). A
/// writer dropped without a commit nor a rollback minted ids for its words in the dictionary's pending table; the
/// next writer on the same `Index` met the same word there as minted already, and nobody wrote its text: the word
/// was lost at the commit.
#[test]
fn test_failpoints_a_new_writer_after_a_dropped_one_loses_no_word() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut first: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    first.add_document(doc!(text => "a pier at low tide"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();
    first.add_document(doc!(text => "thornbellow left unsaid"))?;
    drop(first);

    let mut second: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    second.add_document(doc!(text => "thornbellow written again"))?;
    second.commit()?;
    index.dictionary_fold().wait_settled();
    let reader = index.reader()?;
    reader.reload()?;
    let query = ContainsQueryV3::new(text, "thornbellow".to_string());
    let found_here = reader.searcher().search(&query, &Count)?;
    drop(second);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found_reopened = reopened.reader()?.searcher().search(&query, &Count)?;
    eprintln!("the word written again by the second writer: {found_here} found on the same index, {found_reopened} after a reopen");
    assert_eq!((found_here, found_reopened), (1, 1), "the second writer's word is found");
    Ok(())
}

/// **A writer made on a handle behind the disk mints no id twice** (24 December 2026, review of `8d635a9`). A
/// handle opened when the dictionary had minted few ids, then reloaded after another writer minted more, kept its
/// own counter: a writer made on it gave the other's ids again, to other words.
#[test]
fn test_failpoints_a_writer_made_on_a_handle_behind_the_disk_mints_no_id_twice() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a quiet lane"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let behind = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    writer.add_document(doc!(text => "sorrelwick and marlpenny by the weir"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    drop(writer);

    behind.load_metas()?;
    let mut late: IndexWriter = behind.writer_with_num_threads(1, 20_000_000)?;
    late.add_document(doc!(text => "quillberry over the hedgerow"))?;
    late.commit()?;
    behind.dictionary_fold().wait_settled();
    drop(late);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let twice = ids_with_two_texts(&reopened, text);
    let searcher = reopened.reader()?.searcher();
    let counts: Vec<usize> = ["sorrelwick", "marlpenny", "quillberry"].iter()
        .map(|w| searcher.search(&ContainsQueryV3::new(text, w.to_string()), &Count).unwrap()).collect();
    eprintln!("ids with two texts: {} {:?}; found {counts:?}", twice.len(), twice.iter().take(3).collect::<Vec<_>>());
    assert!(twice.is_empty(), "no id carries two texts");
    assert_eq!(counts, vec![1, 1, 1], "each word finds its document");
    Ok(())
}

/// **A rollback never commits the commit it undoes** (24 December 2026, review of `8d635a9`). A commit names its
/// pair and starts the fold; its `save_metas` fails. The fold, free, finishes and asks for `meta.json`, which the
/// updater writes with the segments the failed commit had marked committed in RAM. The rollback must leave
/// `meta.json` as it was before that commit, the fold free.
#[test]
fn test_failpoints_a_rollback_never_commits_the_commit_it_undoes() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a buoy rings offshore"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let before = index.load_metas()?;

    writer.add_document(doc!(text => "caskmallow in the cellar"))?;
    fail::cfg("save_metas", "1*return(error_write_failed)").unwrap();
    let failed = writer.commit();
    assert!(failed.is_err(), "the commit fails");
    // The fold the commit started, free, may finish and ask for meta.json now.
    std::thread::sleep(std::time::Duration::from_millis(300));
    writer.rollback()?;
    fail::remove("save_metas");
    let after = index.load_metas()?;
    let same_segments = after.segments.iter().map(|s| s.id()).collect::<Vec<_>>() == before.segments.iter().map(|s| s.id()).collect::<Vec<_>>();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "caskmallow".to_string()), &Count)?;
    eprintln!("after the rollback: meta.json has {} segment(s), {} before; the rolled back word: {found} found after a reopen",
        after.segments.len(), before.segments.len());
    assert!(same_segments, "meta.json keeps the segments of before the failed commit");
    assert_eq!(found, 0, "the rolled back document is not committed");
    Ok(())
}

/// A channel told, once, when a thread passes the door `name` (which never holds it).
fn signal_at(name: &'static str) -> std::sync::mpsc::Receiver<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = std::sync::Mutex::new(tx);
    let once = AtomicBool::new(false);
    fail::cfg_callback(name, move || {
        if !once.swap(true, Ordering::SeqCst) {
            let _ = tx.lock().unwrap().send(());
        }
    }).unwrap();
    rx
}

/// Hold, once, the first thread named `thread` (any thread when `None`) that passes the door `name`.
fn hold_at(name: &'static str, thread: Option<&'static str>) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let reached_tx = Mutex::new(reached_tx);
    let release_rx = Mutex::new(release_rx);
    let once = AtomicBool::new(false);
    fail::cfg_callback(name, move || {
        if thread.is_none_or(|t| std::thread::current().name() == Some(t)) && !once.swap(true, Ordering::SeqCst) {
            reached_tx.lock().unwrap().send(()).unwrap();
            bounded_release(&release_rx);
        }
    }).unwrap();
    (reached_rx, release_tx)
}

/// **A search that read `meta.json` before a writer is made never puts back an older dictionary** (24 December 2026,
/// review of `fc11146`, E1). `IndexWriter::new` opens the dictionary from the disk; a search that read the meta of
/// before, and opens its dictionary while the writer starts, saw no writer yet and put back that older dictionary,
/// which the next commit wrote. The disk goes back here between the two (as a delta or a revert writes it): the
/// search is held at `Index::load_metas#before_dictionary`, the writer at `IndexWriter::new#after_dictionary`.
#[test]
fn test_failpoints_a_search_that_read_the_meta_before_a_writer_is_made_never_puts_back_an_older_dictionary() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a barge on the canal"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let earlier = index.directory().atomic_read(Path::new("meta.json")).unwrap();
    writer.add_document(doc!(text => "nettlebrook by the lock keeper's house"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    drop(writer);
    let wanted = index.parse_metas(&String::from_utf8(earlier.clone()).unwrap())?.sfx_dictionary.expect("a dictionary");

    const SEARCH: &str = "search-held-at-the-door";
    let (search_reached, search_release) = hold_at("Index::load_metas#before_dictionary", Some(SEARCH));
    let (writer_reached, writer_release) = hold_at("IndexWriter::new#after_dictionary", None);
    let made = std::thread::scope(|s| -> ld_lucivy::Result<IndexWriter> {
        let search = std::thread::Builder::new().name(SEARCH.to_string()).spawn_scoped(s, || index.load_metas()).unwrap();
        search_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the search reached its door");
        // The disk goes back, as a delta or a revert writes it.
        index.directory().atomic_write(Path::new("meta.json"), &earlier).unwrap();
        let make = s.spawn(|| index.writer_with_num_threads::<ld_lucivy::LucivyDocument>(1, 20_000_000));
        writer_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the writer reached its door");
        search_release.send(()).unwrap();
        search.join().unwrap()?;
        writer_release.send(()).unwrap();
        make.join().unwrap()
    })?;
    fail::remove("Index::load_metas#before_dictionary");
    fail::remove("IndexWriter::new#after_dictionary");
    let held = index.sfx_dictionary().expect("a dictionary").meta().clone();
    eprintln!("meta.json went back to {wanted:?}; the new writer holds {held:?}");
    drop(made);
    assert!(held.generations == wanted.generations && held.pending_segments == wanted.pending_segments
        && held.next_generation == wanted.next_generation,
        "the new writer holds the dictionary of the disk, not the one a search read before");
    let _ = text;
    Ok(())
}

/// **A merge never commits a commit that was refused** (24 December 2026, review of `fc11146`, E2). A merge the
/// policy started at a former commit finishes after a commit whose `meta.json` failed, and before the rollback: its
/// `save_metas` wrote the segments the failed commit had marked committed in RAM. The merge is held at
/// `merge_task::after_run` across the failed commit.
#[test]
fn test_failpoints_a_merge_never_commits_a_commit_that_was_refused() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    let mut policy = ld_lucivy::indexer::LogMergePolicy::default();
    policy.set_min_num_segments(2);
    writer.set_merge_policy(Box::new(policy));
    writer.add_document(doc!(text => "a gate in the hedge"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();

    let (merge_reached, merge_release) = hold_at("merge_task::after_run", None);
    writer.add_document(doc!(text => "a well behind the chapel"))?;
    writer.commit()?;
    merge_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the policy's merge reached its door");
    index.dictionary_fold().wait_settled();
    let before = index.load_metas()?;

    writer.add_document(doc!(text => "saltmarrow under the pier"))?;
    fail::cfg("save_metas", "1*return(error_write_failed)").unwrap();
    assert!(writer.commit().is_err(), "the commit fails");
    let merged = signal_at("merges_done::after");
    merge_release.send(()).unwrap();
    // The merge registers, and would write meta.json, before the rollback: wait for it, no sleep.
    merged.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the policy's merge was registered");
    fail::remove("merges_done::after");
    fail::remove("merge_task::after_run");
    let written = index.load_metas()?;
    writer.rollback()?;
    fail::remove("save_metas");
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "saltmarrow".to_string()), &Count)?;
    eprintln!("before the refused commit: {} document(s); written by the merge after it: {}; the refused word after a reopen: {found}",
        before.segments.iter().map(|s| s.num_docs()).sum::<u32>(), written.segments.iter().map(|s| s.num_docs()).sum::<u32>());
    assert_eq!(found, 0, "the refused commit is not committed by the merge");
    Ok(())
}

/// **A generation number used again never serves the former bytes** (24 December 2026, review of `fc11146`, E3). A
/// fold of a commit that failed wrote its generation `g`; after the rollback the disk names `g` as the next one, and
/// the commit played again wrote `g` again, other words in it. `MmapDirectory` kept the former file mapped under the
/// name, while the dictionary of before was still held: the new words were read from the old bytes. Held here
/// across the rollback, as a searcher would.
#[test]
fn test_failpoints_a_generation_number_used_again_never_serves_the_former_bytes() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a slow river"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();

    writer.add_document(doc!(text => "amberglint in the attic"))?;
    fail::cfg("save_metas", "1*return(error_write_failed)").unwrap();
    assert!(writer.commit().is_err(), "the commit fails");
    index.dictionary_fold().wait_idle();
    let held = index.sfx_dictionary();
    eprintln!("the dictionary held across the rollback: {:?}", held.as_ref().map(|d| d.meta().clone()));
    writer.rollback()?;
    fail::remove("save_metas");

    writer.add_document(doc!(text => "cobaltfern near the kiln"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let reader = index.reader()?;
    reader.reload()?;
    let query = ContainsQueryV3::new(text, "cobaltfern".to_string());
    let found_here = reader.searcher().search(&query, &Count)?;
    eprintln!("after the commit played again: the live dictionary {:?}; the new word: {found_here}",
        index.sfx_dictionary().map(|d| d.meta().clone()));
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found_reopened = reopened.reader()?.searcher().search(&query, &Count)?;
    eprintln!("after a reopen: {found_reopened}");
    drop(held);
    assert_eq!((found_here, found_reopened), (1, 1), "the new word is found, on the same index and after a reopen");
    Ok(())
}

/// **The drop of a writer never waits without a bound, and a word its late worker mints is refused, never lost in
/// silence** (24 December 2026). The drop waits for its workers to stop, for `IndexWriterOptions::drop_wait` at most
/// (200 ms here): a worker held at `indexer::before_documents` past it, the drop returns at the bound and says so. The
/// worker, released once the next writer is made, mints its word in that writer's dictionary; the next writer writes
/// the same word, meets it as minted already, and its commit must fail naming the segment, or find the word — never
/// commit it lost.
#[test]
fn test_failpoints_the_drop_of_a_writer_waits_at_most_its_bound_and_a_late_word_is_never_lost_in_silence() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let options = || ld_lucivy::indexer::IndexWriterOptions::builder()
        .num_worker_threads(1).memory_budget_per_thread(20_000_000).drop_wait(std::time::Duration::from_millis(200)).build();
    let mut first: IndexWriter = index.writer_with_options(options())?;
    first.add_document(doc!(text => "a lane past the orchard"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();

    let (reached, release) = hold_at("indexer::before_documents", None);
    first.add_document(doc!(text => "hollowquince left unsaid"))?;
    reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the worker reached its door");
    let t = std::time::Instant::now();
    drop(first);
    let waited = t.elapsed();
    eprintln!("the drop returned after {waited:?}, its worker held");
    assert!(waited < std::time::Duration::from_secs(3), "the drop returns at its bound, not when the worker stops: {waited:?}");

    let mut second: IndexWriter = index.writer_with_options(options())?;
    release.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    fail::remove("indexer::before_documents");
    second.add_document(doc!(text => "hollowquince written again"))?;
    let committed = second.commit();
    eprintln!("the commit of the next writer: {:?}", committed.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    drop(second);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "hollowquince".to_string()), &Count)?;
    eprintln!("after a reopen: {found} document(s) found");
    assert!(committed.is_err() || found == 1, "the word is found, or the commit failed saying so: never committed lost");
    Ok(())
}

/// **A commit refused by the check of the texts succeeds once played again after a rollback** (24 December 2026). A
/// host that indexes in a loop must not meet the same refusal at every turn. The refusal comes from a late worker of a
/// dropped writer (held at `indexer::before_documents` past `drop_wait`) that minted the word in the next writer's
/// dictionary; the rollback reopens the dictionary afresh, and the same batch played again commits, its word found
/// after a reopen.
#[test]
fn test_failpoints_a_commit_refused_by_the_text_check_succeeds_once_played_again_after_a_rollback() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let options = || ld_lucivy::indexer::IndexWriterOptions::builder()
        .num_worker_threads(1).memory_budget_per_thread(20_000_000).drop_wait(std::time::Duration::from_millis(200)).build();
    let mut first: IndexWriter = index.writer_with_options(options())?;
    first.add_document(doc!(text => "a mill wheel turning"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();
    let (reached, release) = hold_at("indexer::before_documents", None);
    first.add_document(doc!(text => "duskwillow never committed"))?;
    reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the worker reached its door");
    drop(first);
    let mut second: IndexWriter = index.writer_with_options(options())?;
    release.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    fail::remove("indexer::before_documents");

    let batch = ["duskwillow along the towpath", "a heron and duskwillow"];
    let play = |writer: &mut IndexWriter| -> ld_lucivy::Result<u64> {
        for words in batch {
            writer.add_document(doc!(text => words))?;
        }
        writer.commit()
    };
    let first_try = play(&mut second);
    eprintln!("the batch, first played: {:?}", first_try.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    let mut tries = vec![first_try.is_ok()];
    if first_try.is_err() {
        second.rollback()?;
        let again = play(&mut second);
        eprintln!("the same batch, played again after the rollback: {:?}", again.as_ref().map(|_| ()).map_err(|e| e.to_string()));
        tries.push(again.is_ok());
    }
    index.dictionary_fold().wait_settled();
    drop(second);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "duskwillow".to_string()), &Count)?;
    eprintln!("tries {tries:?}; after a reopen: {found} document(s) found");
    assert!(!tries[0], "the first play is refused by the check (the late worker minted the word)");
    assert_eq!(tries.get(1), Some(&true), "the same batch played again after the rollback commits");
    assert_eq!(found, 2, "and its documents are found after a reopen");
    Ok(())
}

/// **After a refused commit, the cleaning never deletes a pair a later meta can still name** (24 December 2026, review
/// of `7741633`, F1). The fold of the first commit runs (held at `fold_once::before_swap`); the second commit names
/// its segment's pair and fails to write `meta.json`; released, the fold swaps, fails at its second turn
/// (`fold_once::start`) and still asks for `meta.json`. Nothing is written after a refused commit — and the pair of
/// the refused commit's segment, which the written meta does not name, was deleted all the same. The commit played
/// again without a rollback then wrote a meta naming that pair, and the index no longer opened.
#[test]
fn test_failpoints_after_a_refused_commit_the_cleaning_never_deletes_a_pair_a_later_meta_names() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;

    // The fold the first commit starts is held before its swap; its second turn will fail.
    let (fold_reached, fold_release) = hold_at("fold_once::before_swap", None);
    fail::cfg("fold_once::start", "1*off->return").unwrap();
    writer.add_document(doc!(text => "a chapel bell at noon"))?;
    writer.commit()?;
    fold_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the fold reached its door");

    writer.add_document(doc!(text => "gloamthistle in the churchyard"))?;
    fail::cfg("save_metas", "1*return(error_write_failed)").unwrap();
    let refused = writer.commit();
    eprintln!("the second commit: {:?}", refused.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    assert!(refused.is_err(), "the second commit fails to write meta.json");
    fold_release.send(()).unwrap();
    index.dictionary_fold().wait_settled();
    fail::remove("fold_once::before_swap");
    fail::remove("fold_once::start");
    fail::remove("save_metas");

    // Played again, without a rollback.
    let again = writer.commit();
    eprintln!("the commit played again: {:?}", again.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap());
    let found = match &reopened {
        Ok(r) => r.reader()?.searcher().search(&ContainsQueryV3::new(text, "gloamthistle".to_string()), &Count)?,
        Err(e) => { eprintln!("the index does not open again: {e}"); 0 }
    };
    eprintln!("after a reopen: {found} document(s) found");
    assert!(reopened.is_ok(), "the index opens again");
    assert_eq!(found, 1, "and the word of the commit played again is found");
    let lost_after_reopen = lost_words(reopened.as_ref().unwrap());
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    Ok(())
}

/// **An index damaged by a former loss keeps taking commits, and says its damage once** (24 December 2026, review of
/// `7741633`, F2). The check of `save_metas` judges only the ids at or above the last meta's `next_ids`: a merge that
/// copies an old id without a text is not refused. The damage is made here before the writer that merges: a writer
/// dropped past its `drop_wait` leaves a late worker that mints a word in the next writer's dictionary, and that
/// writer commits with the check turned off (`LUCIVY_TEST_SKIP_TEXT_CHECK`), as a lucivy without it would have. Then,
/// the check back, a merge takes the damaged segment and three commits are accepted.
#[test]
fn test_failpoints_an_index_damaged_by_a_former_loss_keeps_taking_commits_after_a_merge() -> ld_lucivy::Result<()> {
    use ld_lucivy::directory::MmapDirectory;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let options = || ld_lucivy::indexer::IndexWriterOptions::builder()
        .num_worker_threads(1).memory_budget_per_thread(20_000_000).drop_wait(std::time::Duration::from_millis(200)).build();

    // The damage: a committed segment citing an id without a text.
    let mut first: IndexWriter = index.writer_with_options(options())?;
    first.add_document(doc!(text => "a cart on the bridge"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();
    let (reached, release) = hold_at("indexer::before_documents", None);
    first.add_document(doc!(text => "fernrattle never committed"))?;
    reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the worker reached its door");
    drop(first);
    let mut second: IndexWriter = index.writer_with_options(options())?;
    release.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    fail::remove("indexer::before_documents");
    second.add_document(doc!(text => "fernrattle by the ford"))?;
    // SAFETY: the failpoints tests run one at a time (FailScenario); nothing else reads the environment meanwhile.
    unsafe { std::env::set_var("LUCIVY_TEST_SKIP_TEXT_CHECK", "1"); }
    let damaged = second.commit();
    unsafe { std::env::remove_var("LUCIVY_TEST_SKIP_TEXT_CHECK"); }
    damaged?;
    index.dictionary_fold().wait_settled();
    drop(second);
    let holes = dictionary_holes(&Index::open(MmapDirectory::open(dir.path()).unwrap())?, text).1;
    eprintln!("the index damaged before the writer that merges: {holes} minted id(s) without a text");

    // A writer that merges every two segments, then three commits.
    let mut writer: IndexWriter = index.writer_with_options(options())?;
    let mut policy = ld_lucivy::indexer::LogMergePolicy::default();
    policy.set_min_num_segments(2);
    writer.set_merge_policy(Box::new(policy));
    let mut accepted = 0;
    for words in ["a lamp in the mill", "a goose on the green", "a kettle on the hob"] {
        writer.add_document(doc!(text => words))?;
        let r = writer.commit();
        eprintln!("commit: {:?}", r.as_ref().map(|_| ()).map_err(|e| e.to_string()));
        if r.is_ok() { accepted += 1; }
        index.dictionary_fold().wait_settled();
    }
    writer.wait_merging_threads()?;
    let segments = index.searchable_segment_ids()?.len();
    eprintln!("{accepted} of 3 commits accepted; {segments} segment(s) after the merges");
    assert!(holes > 0, "the index was damaged before the merge");
    assert_eq!(accepted, 3, "three commits are accepted on the damaged index");
    Ok(())
}

/// Make a writer whose dictionary holds a word a late worker minted without a pair: a first writer, its worker held
/// at `indexer::before_documents` while it indexes `word`, is dropped past its 200 ms `drop_wait`; the worker, released
/// once the second writer is made, mints `word` in the second writer's dictionary, and its segment is never committed.
fn writer_after_a_late_worker(index: &Index, text: ld_lucivy::schema::Field, word: &str) -> ld_lucivy::Result<IndexWriter> {
    let options = || ld_lucivy::indexer::IndexWriterOptions::builder()
        .num_worker_threads(1).memory_budget_per_thread(20_000_000).drop_wait(std::time::Duration::from_millis(200)).build();
    let mut first: IndexWriter = index.writer_with_options(options())?;
    first.add_document(doc!(text => "a ditch along the lane"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();
    let (reached, release) = hold_at("indexer::before_documents", None);
    first.add_document(doc!(text => format!("{word} never committed")))?;
    reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the worker reached its door");
    drop(first);
    let second: IndexWriter = index.writer_with_options(options())?;
    release.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    fail::remove("indexer::before_documents");
    Ok(second)
}

/// **A word a late worker minted, taken again after a commit, is written again** (24 December 2026). A late worker
/// of a dropped writer mints a word in the next writer's dictionary, with no pair; that writer's first commit, which
/// does not cite it, releases the pending texts of its epoch (`forget_committed_pending`), and its second commit,
/// which cites the word, mints it again and writes its text: the word is found after a reopen. (Written to tell
/// apart two rules of the text check, it does not: the entry does not outlive the first commit, so under either rule
/// nothing is lost here.)
#[test]
fn test_failpoints_a_word_a_late_worker_minted_taken_again_after_a_commit_is_written_again() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer = writer_after_a_late_worker(&index, text, "briarmoth")?;
    writer.add_document(doc!(text => "a cart without its horse"))?;
    let first = writer.commit();
    eprintln!("the first commit, the late word not cited: {:?}", first.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    writer.add_document(doc!(text => "briarmoth over the hedge"))?;
    let second = writer.commit();
    eprintln!("the second commit, citing the late word: {:?}", second.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "briarmoth".to_string()), &Count)?;
    eprintln!("after a reopen: {found} document(s) found");
    assert!(second.is_err() || found == 1, "the second commit is refused, or its word found: never committed lost");
    Ok(())
}

/// **A refused segment taken by a merge stays refused** (24 December 2026, review of the threshold rule). After a
/// commit refused for a word without a text, a compaction merges the refused segment, left committed in RAM, with
/// committed ones; the next commit must still refuse: the former losses are those the sources named by the last meta
/// written already cited, never those of a segment no meta named.
#[test]
fn test_failpoints_a_refused_segment_taken_by_a_merge_stays_refused() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer = writer_after_a_late_worker(&index, text, "rookspindle")?;
    writer.add_document(doc!(text => "rookspindle on the steeple"))?;
    let refused = writer.commit();
    eprintln!("the commit citing the late word: {:?}", refused.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    assert!(refused.is_err(), "the commit citing the late word is refused");
    let merged = writer.compact(1_000_000);
    eprintln!("the compaction after it: {:?}", merged.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    assert!(merged.is_err(), "the compaction after a refused commit fails, saying so: its meta.json cannot be written");
    writer.add_document(doc!(text => "a gate left open"))?;
    let after = writer.commit();
    eprintln!("the commit after the merge: {:?}", after.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "rookspindle".to_string()), &Count)?;
    eprintln!("after a reopen: {found} document(s) found");
    assert!(after.is_err() || found == 1, "the commit after the merge is refused too, or the word found: never committed lost");
    Ok(())
}

/// **A commit played again after a refusal answers success, and the next commits too** (24 December 2026, review of
/// `58a8de5`, G1). The commit played again without a rollback wrote its `meta.json`, then the merge the policy
/// proposed was refused (`commit_refused` still set), and the commit answered a failure, its documents written — at
/// every turn while the policy proposed a merge.
#[test]
fn test_failpoints_a_commit_played_again_after_a_refusal_answers_success_and_the_next_ones_too() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    let mut policy = ld_lucivy::indexer::LogMergePolicy::default();
    policy.set_min_num_segments(2);
    writer.set_merge_policy(Box::new(policy));
    writer.add_document(doc!(text => "a stile in the hedge"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();

    writer.add_document(doc!(text => "wrenthorn by the brook"))?;
    fail::cfg("save_metas", "1*return(error_write_failed)").unwrap();
    let refused = writer.commit();
    fail::remove("save_metas");
    assert!(refused.is_err(), "the commit fails to write meta.json");
    let again = writer.commit();
    eprintln!("the commit played again: {:?}", again.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    writer.add_document(doc!(text => "a dovecote on the green"))?;
    let next = writer.commit();
    eprintln!("the next commit: {:?}", next.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    writer.wait_merging_threads()?;
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let searcher = reopened.reader()?.searcher();
    let found = (searcher.search(&ContainsQueryV3::new(text, "wrenthorn".to_string()), &Count)?,
        searcher.search(&ContainsQueryV3::new(text, "dovecote".to_string()), &Count)?);
    eprintln!("after a reopen: {found:?}");
    assert!(again.is_ok(), "the commit played again answers success: its meta.json is written");
    assert!(next.is_ok(), "and the next commit too");
    assert_eq!(found, (1, 1), "their words are found after a reopen");
    Ok(())
}

/// What became of a word a late worker minted during a first commit, cited by a second one: the second commit's
/// answer, the documents a search finds (whole forms included, then `strict_separators`, which does not take them),
/// and the ids cited without a text after a reopen.
struct LateWordOutcome { cited: Result<(), String>, found: usize, found_strict: usize, lost: usize }

/// The late worker of a dropped writer indexes `late_text` and mints its words while the next writer's first commit
/// is held after `fold_new_texts`: the entries carry the new epoch, `forget_before` keeps them, and the meta of that
/// commit counts their ids in `next_ids`. The second commit indexes `cited_text`.
fn a_late_word_during_a_first_commit(late_text: &str, cited_text: &str, word: &str) -> ld_lucivy::Result<LateWordOutcome> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let options = || ld_lucivy::indexer::IndexWriterOptions::builder()
        .num_worker_threads(1).memory_budget_per_thread(20_000_000).drop_wait(std::time::Duration::from_millis(200)).build();
    let mut first: IndexWriter = index.writer_with_options(options())?;
    first.add_document(doc!(text => "a churn in the dairy"))?;
    first.commit()?;
    index.dictionary_fold().wait_settled();
    let (worker_reached, worker_release) = hold_at("indexer::before_documents", None);
    first.add_document(doc!(text => late_text))?;
    worker_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the worker reached its door");
    drop(first);

    let mut second: IndexWriter = index.writer_with_options(options())?;
    second.add_document(doc!(text => "a trough by the gate"))?;
    let (commit_reached, commit_release) = hold_at("commit::after_fold_new_texts", None);
    let (first_commit, second) = std::thread::scope(|s| {
        let committing = s.spawn(move || { let r = second.commit(); (r, second) });
        commit_reached.recv_timeout(std::time::Duration::from_secs(30)).map_err(|_| wait_graph()).expect("the commit reached its door");
        // The late worker mints its words now, in the epoch of the held commit.
        worker_release.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        commit_release.send(()).unwrap();
        committing.join().unwrap()
    });
    let mut second = second;
    fail::remove("indexer::before_documents");
    fail::remove("commit::after_fold_new_texts");
    eprintln!("the first commit, the late words minted while it ran: {:?}", first_commit.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    second.add_document(doc!(text => cited_text))?;
    let cited = second.commit().map(|_| ()).map_err(|e| e.to_string());
    index.dictionary_fold().wait_settled();
    drop(second);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let searcher = reopened.reader()?.searcher();
    let found = searcher.search(&ContainsQueryV3::new(text, word.to_string()), &Count)?;
    let found_strict = searcher.search(&ContainsQueryV3::new(text, word.to_string()).with_strict_separators(true), &Count)?;
    let lost = lost_words(&reopened);
    eprintln!("the second commit: {cited:?}; after a reopen: {found} found, {found_strict} with strict separators, {lost} id(s) cited without a text");
    Ok(LateWordOutcome { cited, found, found_strict, lost })
}

/// **A word a late worker mints during a first commit is refused when a second commit cites it with the same
/// sequel** (24 December 2026, the path rag3db-review found). The same text twice: the word and its whole form get the
/// same ids in both documents, so that a lost id is the whole word's. The second commit must be refused, or its word
/// found with no id cited without a text — a check of the ids above `next_ids` only let it write the word lost.
#[test]
fn test_failpoints_a_word_a_late_worker_mints_during_a_first_commit_is_refused_when_a_second_cites_it() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let o = a_late_word_during_a_first_commit("hazelwick along the lane", "hazelwick along the lane", "hazelwick")?;
    assert!(o.cited.is_err() || (o.found == 1 && o.lost == 0), "the second commit is refused, or its word found with no id lost");
    Ok(())
}

/// **The same, the sequels different, read with strict separators** (24 December 2026). With different sequels the
/// whole forms differ and are written again, so that a plain `contains` finds the word through them; only the first
/// chunk, shared, is lost. A search with `strict_separators`, which does not take the whole forms, and the count of
/// the ids cited without a text, see it.
#[test]
fn test_failpoints_a_late_word_with_another_sequel_is_refused_or_kept_whole_under_strict_separators() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let o = a_late_word_during_a_first_commit("hazelwick never committed", "hazelwick along the lane", "hazelwick")?;
    assert!(o.cited.is_err() || (o.found_strict == 1 && o.lost == 0),
        "the second commit is refused, or its word found with strict separators and no id lost");
    Ok(())
}

/// **A fold that panics releases its slot** (24 December 2026). `run_fold` released the slot at its last line only,
/// and the commit's own fold after `fold_once`: a panic of the fold left `in_flight` set for good, and every search
/// of the index waited in `DictionaryFold::wait`. The door `fold_once::panic` makes the fold of a commit panic; the
/// slot must be free within its bound, and the next commit and its search must work.
#[test]
fn test_failpoints_a_fold_that_panics_releases_its_slot() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    fail::cfg("fold_once::panic", "1*panic").unwrap();
    writer.add_document(doc!(text => "a mole under the lawn"))?;
    writer.commit()?;
    let free = index.dictionary_fold().wait_idle_for(std::time::Duration::from_secs(10));
    fail::remove("fold_once::panic");
    eprintln!("after the fold panicked: the slot is {}", if free { "free" } else { "STILL TAKEN after 10 s" });
    assert!(free, "a fold that panics releases its slot");
    writer.add_document(doc!(text => "marrowfinch in the orchard"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    let reader = index.reader()?;
    reader.reload()?;
    let found = reader.searcher().search(&ContainsQueryV3::new(text, "marrowfinch".to_string()), &Count)?;
    eprintln!("the next commit's word: {found} found");
    assert_eq!(found, 1);
    Ok(())
}

/// **A pending pair that cannot be read fails the reading, saying so, while its fold never ends** (24 December 2026).
/// Past its bound a search walks the pending pairs; a pair that cannot be read must then fail it, never be skipped. The
/// slot of the writer held, its commit's pair stays pending; another `Index` on a directory where that pair answers an
/// I/O error cannot open its dictionary, and says which pair.
#[test]
fn test_failpoints_a_pending_pair_that_cannot_be_read_fails_the_reading_while_its_fold_never_ends() -> ld_lucivy::Result<()> {
    use ld_lucivy::directory::MmapDirectory;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let (index, writer, _text, pending) = dictionary_index_with_a_pending_pair(dir.path(), "wychelm by the pound")?;
    assert!(index.dictionary_fold().begin(), "the fold slot held: the pair never folds");
    let broken = std::sync::Arc::new(std::sync::Mutex::new(Some((pending[0].clone(), "minted".to_string()))));
    let flaky = FlakyDirectory { inner: Box::new(MmapDirectory::open(dir.path()).unwrap()), broken };
    let opened = Index::open(flaky);
    index.dictionary_fold().finish();
    drop(writer);
    let error = match opened {
        Ok(_) => panic!("the dictionary opened without the pending pair it names"),
        Err(e) => e.to_string(),
    };
    eprintln!("the reading over an unreadable pending pair: {error}");
    assert!(error.contains(&pending[0]), "the error names the pair: {error}");
    Ok(())
}

/// **A collection that fails after the commit's `meta.json` never makes the commit answer a failure** (24 December
/// 2026, review of `a6d7a80`, G1 bis). In the commit's graph the collection follows the write of `meta.json`; a
/// collection that failed — a full disk, an I/O error on the lock — made the commit answer a failure, its documents
/// written. The door `gc::fail` makes it fail; the commit must answer `Ok` and its word be found after a reopen.
#[test]
fn test_failpoints_a_collection_that_fails_after_the_meta_never_fails_the_commit() -> ld_lucivy::Result<()> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::directory::MmapDirectory;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path())?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(text => "a pump in the yard"))?;
    writer.commit()?;
    index.dictionary_fold().wait_settled();
    writer.add_document(doc!(text => "larchmoss under the eaves"))?;
    fail::cfg("gc::fail", "1*return").unwrap();
    let committed = writer.commit();
    fail::remove("gc::fail");
    eprintln!("the commit whose collection fails: {:?}", committed.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    index.dictionary_fold().wait_settled();
    drop(writer);
    let reopened = Index::open(MmapDirectory::open(dir.path()).unwrap())?;
    let lost_after_reopen = lost_words(&reopened);
    eprintln!("ids cited without a text after a reopen: {lost_after_reopen}");
    assert_eq!(lost_after_reopen, 0, "no id cited without a text after a reopen");
    let found = reopened.reader()?.searcher().search(&ContainsQueryV3::new(text, "larchmoss".to_string()), &Count)?;
    eprintln!("after a reopen: {found} document(s) found");
    assert!(committed.is_ok(), "the commit answers Ok: its meta.json is written");
    assert_eq!(found, 1, "and its word is found after a reopen");
    Ok(())
}

/// The documents of `index` whose `field` holds `word`, deleted ones left out (`doc_freq` counts them).
fn live_docs_with(index: &Index, field: ld_lucivy::schema::Field, word: &str) -> ld_lucivy::Result<usize> {
    use ld_lucivy::collector::Count;
    use ld_lucivy::query::TermQuery;
    use ld_lucivy::schema::IndexRecordOption;
    let query = TermQuery::new(Term::from_field_text(field, word), IndexRecordOption::Basic);
    index.reader()?.searcher().search(&query, &Count)
}

/// An update (a delete, then an add) whose commit is refused at `save_metas`, rolled back, then replayed and
/// committed by a writer of the index reopened. The refused commit had already written the delete file of the committed
/// segment (`<segment>.<opstamp>.del`, in `purge_deletes`), and no `meta.json` names it.
///
/// A writer starts its opstamps at the `opstamp` of `meta.json`, while the writer that made that commit goes on one
/// above it: a refused commit is in the way of a replay only when the writer that made it started from the disk. So
/// the update is made by a fresh writer, as after an open, and replayed by another fresh writer, of the index reopened:
/// the same operations take the same opstamps, the replayed delete the same file name. The replayed commit used to
/// fail on `FileAlreadyExists`, and every later commit with a delete in that segment with it.
fn an_update_replayed_after_a_refused_commit_commits(index: Index, reopen: impl Fn() -> ld_lucivy::Result<Index>) -> ld_lucivy::Result<()> {
    let schema = index.schema();
    let key = schema.get_field("key").unwrap();
    let text = schema.get_field("text").unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    writer.add_document(doc!(key => "parcel-7", text => "hazelwick beside the tin kettle"))?;
    writer.commit()?;
    // No fold writes its meta.json while the door is armed: the door is the commit's.
    index.dictionary_fold().wait_settled();
    // A fresh writer, as after an open: its opstamps start at the opstamp of meta.json.
    drop(writer);
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;

    let update = |writer: &IndexWriter| -> ld_lucivy::Result<()> {
        writer.delete_term(Term::from_field_text(key, "parcel-7"));
        writer.add_document(doc!(key => "parcel-7", text => "thornquill beside the tin kettle"))?;
        Ok(())
    };
    update(&writer)?;
    fail::cfg("save_metas", "1*return(refused_by_the_test)").unwrap();
    let refused = writer.commit();
    fail::remove("save_metas");
    assert!(refused.is_err(), "the door refuses the first commit of the update");
    writer.rollback()?;
    assert_eq!(live_docs_with(&index, text, "hazelwick")?, 1, "rolled back: the first text is still the one found");

    // The writer let go, the index reopened: the replay is made by a writer of the reopened index.
    drop(writer);
    drop(index);
    let index = reopen()?;
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    update(&writer)?;
    let replayed = writer.commit();
    assert!(replayed.is_ok(), "the replayed update commits: {:?}", replayed.err());
    assert_eq!(live_docs_with(&index, text, "thornquill")?, 1, "the new text is found once");
    assert_eq!(live_docs_with(&index, text, "hazelwick")?, 0, "the old text is gone");
    Ok(())
}

fn keyed_schema() -> Schema {
    let mut schema_builder = Schema::builder();
    schema_builder.add_text_field("key", ld_lucivy::schema::STRING);
    schema_builder.add_text_field("text", TEXT);
    schema_builder.build()
}

#[test]
fn test_failpoints_an_update_replayed_after_a_refused_commit_commits_in_files() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let index = Index::create_in_dir(dir.path(), keyed_schema())?;
    an_update_replayed_after_a_refused_commit_commits(index, || Index::open_in_dir(dir.path()))
}

#[test]
fn test_failpoints_an_update_replayed_after_a_refused_commit_commits_in_ram() -> ld_lucivy::Result<()> {
    let _scenario = fail::FailScenario::setup();
    // A RAM index is not reopened from a path: the same `Index`, with a writer of its own, stands for it.
    let index = Index::create_in_ram(keyed_schema());
    let same = index.clone();
    an_update_replayed_after_a_refused_commit_commits(index, move || Ok(same.clone()))
}

/// The delete file the next delete in the single segment of `meta` will write, for a writer started from the disk that
/// deletes, adds, then commits. Its opstamps start at the `opstamp` of `meta.json` (`IndexWriter::new`): the delete
/// takes it, the add the next one, the commit the one after; the commit's `purge_deletes` writes the delete file of the
/// segment under the commit's opstamp, `<segment>.<opstamp>.del` (`SegmentMeta::relative_path`).
fn next_delete_file(meta: &ld_lucivy::index::IndexMeta) -> std::path::PathBuf {
    assert_eq!(meta.segments.len(), 1, "one committed segment");
    std::path::PathBuf::from(format!("{}.{}.del", meta.segments[0].id().uuid_string(), meta.opstamp + 2))
}

/// **An index left with an orphan delete file by a former version takes its first delete, without a rebuild**
/// (27 December 2026). Before the fix, a commit refused after its preparation left `<segment>.<opstamp>.del`, which no
/// `meta.json` names, and the next delete in that segment at the same opstamp failed on `FileAlreadyExists`, at every
/// commit. The state that version left is made here without it: a committed index, closed, with a file at the exact
/// name the next delete in its segment will write. Its bytes are not a delete file: nothing reads them. The former
/// version refused at `open_write`, before any read; the fixed one removes the file before its write
/// (`remove_orphan_delete_file`), since no meta names it.
///
/// The index reopened takes the update: the commit answers Ok, the new text is found once and the old one never, and
/// nothing was rebuilt: the committed segment is the same, its document deleted by a delete file of the orphan's name,
/// the new document in a segment of its own.
#[test]
fn test_failpoints_an_index_left_with_an_orphan_delete_file_takes_its_first_delete_without_a_rebuild_in_files() -> ld_lucivy::Result<()> {
    use std::io::Write;
    use ld_lucivy::index::SegmentComponent;
    let _scenario = fail::FailScenario::setup();
    let dir = tempfile::tempdir().unwrap();
    let (orphan, planted) = {
        let index = Index::create_in_dir(dir.path(), keyed_schema())?;
        let schema = index.schema();
        let key = schema.get_field("key").unwrap();
        let text = schema.get_field("text").unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
        writer.add_document(doc!(key => "crate-12", text => "saltmarrow under the copper ladle"))?;
        // A second document that stays: a segment whose every document is deleted leaves the searchable ones, and the
        // segment kept would then not be seen.
        writer.add_document(doc!(key => "crate-13", text => "brindleworth beside the copper ladle"))?;
        writer.commit()?;
        index.dictionary_fold().wait_settled();
        drop(writer);
        // What the former version left after a refused commit: a file no meta names, in the managed directory, where
        // the next delete of the segment writes.
        let orphan = next_delete_file(&index.load_metas()?);
        let mut file = index.directory().open_write(&orphan)?;
        file.write_all(b"not a delete file")?;
        file.terminate()?;
        let planted = index.directory().atomic_read(&orphan)?;
        (orphan, planted)
    };

    // Closed, then opened by the fixed version.
    let index = Index::open_in_dir(dir.path())?;
    let schema = index.schema();
    let key = schema.get_field("key").unwrap();
    let text = schema.get_field("text").unwrap();
    let before = index.searchable_segment_metas()?;
    assert_eq!(before.len(), 1, "one committed segment at the open");
    let segment_id = before[0].id();
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000)?;
    // No merge after the commit: the segments read are the commit's.
    writer.set_merge_policy(Box::new(ld_lucivy::indexer::NoMergePolicy));
    assert!(index.directory().exists(&orphan)?, "the orphan delete file is on the disk when the delete comes");
    writer.delete_term(Term::from_field_text(key, "crate-12"));
    writer.add_document(doc!(key => "crate-12", text => "fennickle under the copper ladle"))?;
    let committed = writer.commit();
    assert!(committed.is_ok(), "the first commit with a delete commits: {:?}", committed.err());
    assert_eq!(live_docs_with(&index, text, "fennickle")?, 1, "the new text is found once");
    assert_eq!(live_docs_with(&index, text, "saltmarrow")?, 0, "the old text is gone");

    let after = index.searchable_segment_metas()?;
    assert_eq!(after.len(), 2, "no rebuild: the committed segment and the one of the new document");
    let kept = after.iter().find(|s| s.id() == segment_id).expect("the committed segment is still the same");
    assert_eq!((kept.max_doc(), kept.num_deleted_docs()), (2, 1), "its document is deleted in place, not reindexed");
    assert_eq!(live_docs_with(&index, text, "brindleworth")?, 1, "the document that stays is still found");
    assert_eq!(kept.relative_path(SegmentComponent::Delete), orphan, "its delete file has the orphan's name: the orphan was in its way");
    assert_ne!(index.directory().atomic_read(&orphan)?, planted, "the file of that name is the commit's own now");
    Ok(())
}

/// **A wait for the dictionary fold keeps no scheduler thread** (27 December 2026).
///
/// A commit of a shard dictionary queues its fold as a task of the scheduler, marked running from that moment. A new
/// writer waits for the fold of its index before it reads the dictionary (`IndexWriter::new`), and that wait slept on
/// a condition variable. Made on a scheduler thread — the commit of a lazy writer, a writer rebuilt after a revert or
/// a delta — it kept its thread while the fold sat in the queue: as many such writers at once as scheduler threads,
/// and nothing ran any more, whatever that number.
///
/// The state is made by the door `dictionary_commit::hold_fold_task`: each commit's fold is kept out of the queue,
/// marked running. Then every scheduler thread is held by one task of the test, which makes a writer for each of its
/// indexes in turn; once they all reached their first one, the folds are let into the queue. The child, with its own
/// number of scheduler threads, must end well within its bound.
fn every_scheduler_thread_makes_writers_while_their_folds_are_queued(threads: usize, per_thread: usize) {
    use std::sync::{mpsc, Arc, Barrier};
    use ld_lucivy::actor::scheduler::global_scheduler;
    use ld_lucivy::actor::Priority;
    use ld_lucivy::indexer::IndexWriterOptions;

    let writer_options = || IndexWriterOptions::builder()
        .memory_budget_per_thread(20_000_000)
        .drop_wait(std::time::Duration::from_millis(100))
        .build();
    fail::cfg("dictionary_commit::hold_fold_task", "return").unwrap();
    let mut indexes: Vec<Vec<Index>> = Vec::new();
    for t in 0..threads {
        let mut own = Vec::new();
        for i in 0..per_thread {
            let mut builder = Schema::builder();
            let text = builder.add_text_field("text", TEXT);
            let index = dictionary_index(builder.build());
            let mut writer: IndexWriter = index.writer_with_options(writer_options()).unwrap();
            writer.add_document(doc!(text => format!("bramblewick {t} beside the cistern {i}"))).unwrap();
            writer.commit().unwrap();
            assert!(index.dictionary_fold().in_flight(), "the commit's fold is marked running, its task held");
            drop(writer);
            own.push(index);
        }
        indexes.push(own);
    }
    fail::remove("dictionary_commit::hold_fold_task");

    let barrier = Arc::new(Barrier::new(threads));
    let (reached, reached_rx) = mpsc::channel();
    let (done, done_rx) = mpsc::channel();
    for (t, own) in indexes.into_iter().enumerate() {
        let barrier = barrier.clone();
        let reached = reached.clone();
        let done = done.clone();
        let _ = global_scheduler().submit_task(Priority::Low, move || {
            // Every scheduler thread is held by one of these tasks from here on.
            barrier.wait();
            for (i, index) in own.iter().enumerate() {
                if i == 0 {
                    reached.send(t).unwrap();
                }
                // The fold of this index is waited for here, on a scheduler thread.
                let writer: IndexWriter = index.writer_with_options(writer_options()).unwrap();
                drop(writer);
            }
            done.send(t).unwrap();
        });
    }
    for _ in 0..threads {
        reached_rx.recv().unwrap();
    }
    // Each task is now in, or about to be in, the wait for its first fold.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let let_in = ld_lucivy::indexer::release_held_fold_tasks();
    assert_eq!(let_in, threads * per_thread, "one held fold task per commit");
    for _ in 0..threads {
        done_rx.recv().unwrap();
    }
}

/// **The fold queued while a wait sleeps** (27 December 2026, found on review of `a213927`): a wait sleeps while
/// a fold runs; that fold ends and another commit queues the next one before the wait takes its lock again. A wait
/// that looked at the queued fold only before its first sleep went back to sleep behind it, on its scheduler thread.
/// Each index's fold is held running (`begin`); every scheduler thread is held by one task of the test, which makes a
/// writer for each of its indexes in turn; once they all sleep in their wait, each held fold ends and the next one is
/// queued under the same lock (`finish_then_queue`), its task let into the queue.
fn every_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued(threads: usize, per_thread: usize) {
    use std::sync::{mpsc, Arc, Barrier};
    use ld_lucivy::actor::scheduler::global_scheduler;
    use ld_lucivy::actor::Priority;
    use ld_lucivy::indexer::IndexWriterOptions;

    let writer_options = || IndexWriterOptions::builder()
        .memory_budget_per_thread(20_000_000)
        .drop_wait(std::time::Duration::from_millis(100))
        .build();
    let indexes: Vec<Vec<Index>> = (0..threads)
        .map(|_| (0..per_thread).map(|_| {
            let mut builder = Schema::builder();
            builder.add_text_field("text", TEXT);
            let index = dictionary_index(builder.build());
            assert!(index.dictionary_fold().begin(), "a fold held running on the index");
            index
        }).collect())
        .collect();
    let barrier = Arc::new(Barrier::new(threads));
    let (reached, reached_rx) = mpsc::channel();
    let (done, done_rx) = mpsc::channel();
    for (t, own) in indexes.iter().enumerate() {
        let own: Vec<Index> = own.clone();
        let (barrier, reached, done) = (barrier.clone(), reached.clone(), done.clone());
        let _ = global_scheduler().submit_task(Priority::Low, move || {
            barrier.wait();
            for (i, index) in own.iter().enumerate() {
                reached.send((t, i)).unwrap();
                // The wait for the running fold sleeps here, on a scheduler thread.
                let writer: IndexWriter = index.writer_with_options(writer_options()).unwrap();
                drop(writer);
            }
            done.send(t).unwrap();
        });
    }
    for i in 0..per_thread {
        for _ in 0..threads {
            reached_rx.recv().unwrap();
        }
        // Every task now sleeps, or is about to, in the wait for the fold of its index `i`.
        std::thread::sleep(std::time::Duration::from_millis(300));
        for own in &indexes {
            let fold = own[i].dictionary_fold().clone();
            let ends = fold.clone();
            fold.finish_then_queue(Box::new(move || ends.finish()));
            let _ = global_scheduler().submit_task(Priority::High, move || fold.run_queued());
        }
    }
    for _ in 0..threads {
        done_rx.recv().unwrap();
    }
}

/// **A fold that panics in the wait that runs it stays in the fold** (27 December 2026, on review): a writer made on
/// a scheduler thread runs the fold queued for its index; that fold panics (`fold_once::panic`). The panic is the
/// fold's: the writer is made, the slot is free, and the document committed is found.
#[test]
fn test_failpoints_a_fold_that_panics_in_the_wait_that_runs_it_stays_in_the_fold() {
    use std::sync::mpsc;
    use ld_lucivy::actor::scheduler::global_scheduler;
    use ld_lucivy::actor::Priority;
    use ld_lucivy::collector::Count;
    use ld_lucivy::indexer::IndexWriterOptions;
    use ld_lucivy::query::ContainsQueryV3;

    let _scenario = fail::FailScenario::setup();
    let (tx, rx) = mpsc::channel();
    let _ = global_scheduler().submit_task(Priority::Low, move || {
        let writer_options = || IndexWriterOptions::builder()
            .memory_budget_per_thread(20_000_000)
            .drop_wait(std::time::Duration::from_millis(100))
            .build();
        let mut builder = Schema::builder();
        let text = builder.add_text_field("text", TEXT);
        let index = dictionary_index(builder.build());
        let mut writer: IndexWriter = index.writer_with_options(writer_options()).unwrap();
        writer.add_document(doc!(text => "marshgrebe over the slate weir")).unwrap();
        fail::cfg("dictionary_commit::hold_fold_task", "return").unwrap();
        writer.commit().unwrap();
        fail::remove("dictionary_commit::hold_fold_task");
        fail::cfg("fold_once::panic", "1*panic").unwrap();
        // The drop of the writer and the making of the next one: whichever wait runs the fold, its panic stays in it.
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(writer);
            let writer: IndexWriter = index.writer_with_options(writer_options()).unwrap();
            drop(writer);
        }));
        fail::remove("fold_once::panic");
        let free = !index.dictionary_fold().in_flight();
        let found = index.reader().unwrap().searcher()
            .search(&ContainsQueryV3::new(text, "marshgrebe".to_string()), &Count).unwrap();
        let _ = tx.send((made.is_ok(), free, found));
    });
    let (made, free, found) = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the task ends");
    let _ = ld_lucivy::indexer::release_held_fold_tasks();
    assert!(made, "the fold's panic stays in the fold: the writer that ran it is made");
    assert!(free, "the fold slot is free after the panic");
    assert_eq!(found, 1, "the document committed is found");
}

const FOLD_WAIT_CHILD: &str = "LUCIVY_TEST_FOLD_WAIT_CHILD";

/// The test `name` run again in a child with `threads` scheduler threads; it must end, well, within 60 s.
fn fold_waits_in_a_child(name: &str, threads: usize, per_thread: usize) {
    fold_scenario_in_a_child(name, threads, per_thread, every_scheduler_thread_makes_writers_while_their_folds_are_queued);
}

/// `scenario` run in a child with `threads` scheduler threads, as the test `name`; it must end, well, within 60 s.
fn fold_scenario_in_a_child(name: &str, threads: usize, per_thread: usize, scenario: fn(usize, usize)) {
    use std::time::{Duration, Instant};
    if std::env::var(FOLD_WAIT_CHILD).is_ok() {
        let _scenario = fail::FailScenario::setup();
        scenario(threads, per_thread);
        return;
    }
    let bound = Duration::from_secs(60);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads", "1"])
        .env(FOLD_WAIT_CHILD, "1")
        .env("LUCIVY_SCHEDULER_THREADS", threads.to_string())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "the child failed: {status}");
            return;
        }
        if start.elapsed() > bound {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{threads} scheduler thread(s), {per_thread} writer(s) each made while a fold of its index runs or is \
                 queued: nothing ended within {bound:?} — the waits for the folds kept every thread, and the folds stayed \
                 in the queue"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn test_failpoints_one_scheduler_thread_makes_a_writer_while_its_fold_is_queued() {
    fold_waits_in_a_child("test_failpoints_one_scheduler_thread_makes_a_writer_while_its_fold_is_queued", 1, 1);
}

#[test]
fn test_failpoints_four_scheduler_threads_make_four_writers_while_their_folds_are_queued() {
    fold_waits_in_a_child("test_failpoints_four_scheduler_threads_make_four_writers_while_their_folds_are_queued", 4, 1);
}

#[test]
fn test_failpoints_four_scheduler_threads_make_forty_writers_while_their_folds_are_queued() {
    fold_waits_in_a_child("test_failpoints_four_scheduler_threads_make_forty_writers_while_their_folds_are_queued", 4, 10);
}

#[test]
fn test_failpoints_one_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued() {
    fold_scenario_in_a_child("test_failpoints_one_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued", 1, 1,
        every_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued);
}

#[test]
fn test_failpoints_four_scheduler_threads_wait_while_four_folds_end_and_the_next_are_queued() {
    fold_scenario_in_a_child("test_failpoints_four_scheduler_threads_wait_while_four_folds_end_and_the_next_are_queued", 4, 1,
        every_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued);
}

#[test]
fn test_failpoints_four_scheduler_threads_wait_while_forty_folds_end_and_the_next_are_queued() {
    fold_scenario_in_a_child("test_failpoints_four_scheduler_threads_wait_while_forty_folds_end_and_the_next_are_queued", 4, 10,
        every_scheduler_thread_waits_while_a_fold_ends_and_the_next_is_queued);
}
