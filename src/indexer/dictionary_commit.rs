//! The shard dictionary's generations, written around the commit.
//!
//! On a `sfx_version` 4 index every segment writes, next to its postings,
//! the pair `<uuid>.<field>.minted.sfx` / `.minted.termtexts` (`.newsfx` / `.newtexts` before 4.3): the suffix FST and the
//! texts of the ids it minted, built on its own build thread — the same
//! shape as a generation of the dictionary. A commit does **not** merge
//! them: it names the new segments in `SfxDictionaryMeta::pending_segments`,
//! so that readers see the pairs as parts of the dictionary next to the
//! generations, and it starts a background task (`run_fold`) that merges
//! every pending pair into the next generation in streams
//! (`dictionary_compact::compact_parts`), compacts past
//! `LUCIVY_DICT_MAX_GENERATIONS` live generations, and swaps the live
//! dictionary in RAM; the next commit writes that to `meta.json` and the
//! consumed pairs are deleted once no `meta.json` names them.
//!
//! Why: the fold was 8.8 s of the commit path on 30 000 kernel files,
//! serial with the document stream — half the gap to a v3 index. Now the
//! commit pays the ids' read and a reopen.
//!
//! What a search sees: by default (`IndexSettings::dictionary_wait`) a
//! search waits for the running fold (`Index::wait_dictionary_fold`), so a
//! query never walks the pairs and its cost never depends on when it runs.
//!
//! Bounds: one fold at a time per index; past `LUCIVY_DICT_MAX_PENDING`
//! (64) pending segments a commit waits for the running fold and folds the
//! rest itself, synchronously; `LUCIVY_DICT_SYNC_FOLD=1` folds every commit
//! synchronously — the default on wasm32, where the background fold gains
//! no time and costs memory (see `sync_fold`).
//!
//! Ids are stable and append-only, so a fold changes no segment.

use std::collections::HashSet;
use std::sync::Arc;

use crate::directory::error::LockError;
use crate::directory::{Directory, Lock, META_LOCK};
use crate::index::Index;
use crate::suffix_fst::dictionary::{decode_minted_texts, find_pair_checked, open_part, pair_file_names, DICTIONARY_SFX_VERSION, SfxDictionary, LEGACY_MINTED_SFX_EXT, LEGACY_MINTED_TEXTS_EXT, MINTED_SFX_EXT, MINTED_TEXTS_EXT};
use crate::suffix_fst::dictionary_compact::{choose_compaction, compact_generations, compact_parts, compact_parts_keeping, generation_bytes, generation_sfx_bytes, remove_leftovers, write_generation};
use crate::suffix_fst::termtexts_v3::TermTextsReaderV3;
use common::OwnedBytes;

use super::segment_updater::SegmentUpdaterShared;

/// Pending pairs a commit tolerates before folding synchronously. 64: a
/// commit of 10 000 kernel files names 18 to 41 pairs, and at 16 every
/// commit from the third folded on the caller's thread — 1.8 to 2.9 s
/// each, 10 s for the one that compacted, 25 s of the 97 s the whole
/// kernel took (13 September; 76 s at 64, the lookups no slower).
fn max_pending() -> usize {
    std::env::var("LUCIVY_DICT_MAX_PENDING").ok().and_then(|v| v.parse().ok()).filter(|&n| n >= 1).unwrap_or(64)
}

fn max_generations() -> usize {
    std::env::var("LUCIVY_DICT_MAX_GENERATIONS").ok().and_then(|v| v.parse().ok()).filter(|&n| n >= 1).unwrap_or(8)
}

/// Fold at the commit, synchronously, instead of in the background. The
/// default on wasm32: measured on Linux 2.6.0 in the browser (6 September),
/// the background fold gained nothing (41 → 42 s, few threads) and raised
/// the memory high-water mark 2 023 → 2 279 MB, the fold's buffers and the
/// compaction's reads landing on top of the segment builds; at the commit
/// the same work runs when nothing else does. `LUCIVY_DICT_SYNC_FOLD=1`
/// natively, `=0` on wasm to try the background fold.
fn sync_fold() -> bool {
    match std::env::var("LUCIVY_DICT_SYNC_FOLD") {
        Ok(v) => v != "0",
        Err(_) => cfg!(target_arch = "wasm32"),
    }
}

/// Name the not-yet-committed segments' pairs as pending parts of the live
/// dictionary and start the background fold. No-op on other indexes.
pub(crate) fn fold_new_texts(
    shared: &Arc<SegmentUpdaterShared>,
    self_ref: Option<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>,
) -> crate::Result<()> {
    let index = &shared.index;
    if index.settings().sfx_version != DICTIONARY_SFX_VERSION {
        return Ok(());
    }
    let verbose = crate::diag::is_verbose();
    let t_commit = std::time::Instant::now();
    let committed: HashSet<_> = shared.segment_manager.committed_segment_metas()
        .iter().map(|m| m.id()).collect();

    // The new segments and their pair — built now, from the texts, for a
    // segment written before the minted FST existed. (The pending texts they
    // minted are released by epoch, `forget_committed_pending`: no set of
    // their ids to build.)
    let mut new_pending: Vec<String> = Vec::new();
    let mut new_texts: usize = 0;
    let mut new_fields: Vec<u32> = Vec::new();
    for entry in shared.segment_manager.segment_entries() {
        let meta = entry.meta();
        if committed.contains(&meta.id()) {
            continue;
        }
        let mut segment = index.segment(meta.clone());
        let uuid = meta.id().uuid_string();
        let mut has_pair = false;
        for &field_id in meta.sfx_field_ids() {
            // The current name, or the one before 4.3 (a segment written by
            // an older writer and folded by this one).
            // Only "absent" means no texts minted here; any other error to read them stops the commit.
            let read = |ext: &str| -> crate::Result<Option<crate::directory::FileSlice>> {
                match segment.open_read_custom(&format!("{field_id}.{ext}")) {
                    Ok(slice) => Ok(Some(slice)),
                    Err(crate::directory::error::OpenReadError::FileDoesNotExist(_)) => Ok(None),
                    Err(e) => Err(e.into()),
                }
            };
            let Some((legacy, slice)) = (match read(MINTED_TEXTS_EXT)? {
                Some(s) => Some((false, s)),
                None => read(LEGACY_MINTED_TEXTS_EXT)?.map(|s| (true, s)),
            }) else { continue };
            let texts = slice.read_bytes()?;
            let Some(reader) = TermTextsReaderV3::open(&texts) else { continue };
            if reader.num_terms() == 0 { continue; }
            new_texts += reader.num_terms() as usize;
            has_pair = true;
            if !new_fields.contains(&field_id) { new_fields.push(field_id); }
            let sfx_ext = if legacy { LEGACY_MINTED_SFX_EXT } else { MINTED_SFX_EXT };
            if segment.open_read_custom(&format!("{field_id}.{sfx_ext}")).is_err() {
                let entries = decode_minted_texts(&texts).unwrap_or_default();
                let sfx = generation_sfx_bytes(&entries).map_err(|e| crate::LucivyError::SystemError(
                    format!("segment {uuid} field {field_id}: dictionary FST: {e}")))?;
                let mut w = segment.open_write_custom(&format!("{field_id}.{sfx_ext}"))?;
                use std::io::Write;
                use common::TerminatingWrite;
                w.write_all(&sfx)?;
                w.terminate()?;
            }
        }
        if has_pair {
            new_pending.push(uuid);
        }
    }
    if new_pending.is_empty() {
        if verbose {
            eprintln!("[dictionary] commit: nothing new; {}", crate::suffix_fst::dictionary::stats::take());
        }
        return Ok(());
    }

    let fold = index.dictionary_fold().clone();
    let mut meta = {
        let _meta_lock = fold.lock_meta();
        let dictionary = live_dictionary(index)?;
        let mut meta = dictionary.meta().clone();
        meta.next_ids = dictionary.next_ids();
        for f in new_fields {
            if !meta.field_ids.contains(&f) { meta.field_ids.push(f); }
        }
        meta.field_ids.sort_unstable();
        // Once each: a commit that failed after this swap and is played again names the same pairs again.
        for uuid in new_pending {
            if !meta.pending_segments.contains(&uuid) {
                meta.pending_segments.push(uuid);
            }
        }
        let next = SfxDictionary::open(index.directory(), &meta, Some(&dictionary));
        if !next.missing_parts().is_empty() {
            return Err(crate::LucivyError::SystemError(format!(
                "the dictionary to swap in lacks parts its meta names: {}", next.missing_parts().join(", "))));
        }
        next.forget_committed_pending();
        index.set_sfx_dictionary(Some(Arc::new(next)));
        meta
    };
    let named_ms = t_commit.elapsed().as_secs_f64() * 1e3;

    // Too many pairs for the readers to walk, or asked to: fold here.
    let mut sync_ms = 0.0;
    if sync_fold() || meta.pending_segments.len() > max_pending() {
        let t = std::time::Instant::now();
        fold.wait();
        meta = live_dictionary(index)?.meta().clone();
        if (sync_fold() || meta.pending_segments.len() > max_pending()) && fold.begin() {
            let slot = crate::suffix_fst::dictionary_fold::FoldSlot::claimed(fold.clone());
            let r = fold_once(index, verbose);
            drop(slot);
            r?;
        }
        sync_ms = t.elapsed().as_secs_f64() * 1e3;
    } else {
        // The fold stays with its slot until its task, or a wait on a scheduler thread, runs it (27 December 2026).
        let shared = shared.clone();
        if fold.begin_queued(Box::new(move || run_fold(&shared.index, self_ref))) {
            let queued = fold.clone();
            submit_fold_task(Box::new(move || queued.run_queued()));
        }
    }
    if verbose {
        eprintln!("[dictionary] commit: {new_texts} new texts in {} pair(s) named in {named_ms:.0} ms{}; since last commit: {}",
            meta.pending_segments.len(),
            if sync_ms > 0.0 { format!(", folded synchronously in {sync_ms:.0} ms") } else { String::new() },
            crate::suffix_fst::dictionary::stats::take());
    }
    Ok(())
}

/// The task that runs a fold, queued on the scheduler.
fn submit_fold_task(task: Box<dyn FnOnce() + Send>) {
    // Test door: the task is kept out of the queue until the test lets it in (`release_held_fold_tasks`), the fold
    // marked running meanwhile — what a fold queued behind busy scheduler threads is.
    #[cfg(feature = "failpoints")]
    if fail::eval("dictionary_commit::hold_fold_task", |_| ()).is_some() {
        held_fold_tasks().lock().unwrap().push(task);
        return;
    }
    crate::actor::scheduler::global_scheduler().submit_task(crate::actor::Priority::High, move || {
        task();
        Ok::<(), crate::LucivyError>(())
    });
}

#[cfg(feature = "failpoints")]
fn held_fold_tasks() -> &'static std::sync::Mutex<Vec<Box<dyn FnOnce() + Send>>> {
    static HELD: std::sync::OnceLock<std::sync::Mutex<Vec<Box<dyn FnOnce() + Send>>>> = std::sync::OnceLock::new();
    HELD.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// The fold tasks the door `dictionary_commit::hold_fold_task` kept, queued now on the scheduler: how many.
#[cfg(feature = "failpoints")]
pub fn release_held_fold_tasks() -> usize {
    let held: Vec<_> = std::mem::take(&mut *held_fold_tasks().lock().unwrap());
    let n = held.len();
    for task in held {
        crate::actor::scheduler::global_scheduler().submit_task(crate::actor::Priority::High, move || {
            task();
            Ok::<(), crate::LucivyError>(())
        });
    }
    n
}

fn live_dictionary(index: &Index) -> crate::Result<Arc<SfxDictionary>> {
    index.sfx_dictionary().ok_or_else(|| crate::LucivyError::SystemError(
        "sfx_version 4 index without a shard dictionary".to_string()))
}

/// The background task: fold while pairs are pending, then release the slot.
/// The caller holds the slot (`DictionaryFold::begin`).
pub(crate) fn run_fold(
    index: &Index,
    updater: Option<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>,
) {
    let fold = index.dictionary_fold().clone();
    // The slot the caller claimed, released whatever happens, a panic of the fold included.
    let mut slot = crate::suffix_fst::dictionary_fold::FoldSlot::claimed(fold.clone());
    let verbose = crate::diag::is_verbose();
    let mut folded = false;
    loop {
        // One slot of the merge pool: a fold reads whole generations.
        let _permit = super::merge_permits::acquire();
        match fold_once(index, verbose) {
            Ok(true) => folded = true,
            Ok(false) => break,
            Err(e) => {
                eprintln!("[dictionary] background fold of {:?} failed: {e}; its pairs stay pending", index.directory());
                break;
            }
        }
    }
    // The disk should name the generation, not the pairs: ask the updater
    // to rewrite meta.json (as a finished merge does), then release.
    if folded {
        if let Some(updater) = updater {
            fold.set_persist_pending();
            let sent = updater.send(crate::actor::envelope::Envelope {
                type_tag: <super::segment_updater_actor::SuDictionaryFoldedMsg as crate::actor::Message>::type_tag(),
                payload: vec![],
                reply: None,
                local: None,
            });
            if sent.is_ok() {
                slot.persist_sent();
            }
        }
    }
    drop(slot);
}

/// Merge every pending pair of the live dictionary into the next generation
/// (and compact), then swap the live dictionary. Returns false when nothing
/// was pending.
fn fold_once(index: &Index, verbose: bool) -> crate::Result<bool> {
    // Test door: a fold that panics.
    crate::fail_point!("fold_once::panic");
    // Test door: a turn of the fold that fails before it reads anything.
    crate::fail_point!("fold_once::start", |_| Err(crate::LucivyError::SystemError("injected fold failure".into())));
    let fold = index.dictionary_fold().clone();
    let directory = index.directory();
    let dictionary = live_dictionary(index)?;
    let snapshot = dictionary.meta().clone();
    if snapshot.pending_segments.is_empty() {
        return Ok(false);
    }
    let t = std::time::Instant::now();
    let field_ids = snapshot.field_ids.clone();
    let mut next_generation = fold.first_free_generation(snapshot.next_generation.max(1));
    let generation = next_generation;
    next_generation += 1;
    fold.served_up_to(next_generation);
    // A pending pair absent in every field is gone, not empty (a segment is named pending only for a pair it
    // minted): stop the fold, the pair stays named, the readers say it is missing.
    for uuid in &snapshot.pending_segments {
        let mut any = false;
        for &field_id in &field_ids {
            any |= find_pair_checked(directory, uuid, field_id)?.is_some();
        }
        if !any {
            return Err(crate::LucivyError::SystemError(format!(
                "dictionary fold: the pending pair of segment {uuid} is in no field: it stays pending")));
        }
    }
    remove_leftovers(directory, generation, &field_ids)?;
    let mut texts_folded: u32 = 0;
    for &field_id in &field_ids {
        let mut sfx_parts: Vec<OwnedBytes> = Vec::new();
        let mut termtexts_parts: Vec<OwnedBytes> = Vec::new();
        for uuid in &snapshot.pending_segments {
            // Only an absent pair is skipped (a segment that minted nothing in this field); a pair the directory
            // cannot read stops the fold, and stays pending (24 December 2026).
            let Some((sfx_path, texts_path)) = find_pair_checked(directory, uuid, field_id)? else { continue };
            let Some((sfx, termtexts)) = open_part(directory, &sfx_path, &texts_path)? else { continue };
            sfx_parts.push(sfx.read_bytes()?);
            termtexts_parts.push(termtexts.read_bytes()?);
        }
        if sfx_parts.is_empty() {
            write_generation(directory, generation, field_id, &[])?;
            continue;
        }
        let report = compact_parts(directory, sfx_parts, termtexts_parts, field_id, generation)?;
        texts_folded += report.texts;
    }
    let fold_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut generations = snapshot.generations.clone();
    generations.push(generation);

    // Too many generations to walk: the smallest ones merge into one.
    let t_compact = std::time::Instant::now();
    let sizes: Vec<(u64, u64)> = generations.iter()
        .map(|&g| (g, generation_bytes(directory, g, &field_ids))).collect();
    let mut compacted: Option<usize> = None;
    if let Some(merged) = choose_compaction(&sizes, max_generations()) {
        compacted = Some(merged.len());
        let compact = next_generation;
        next_generation += 1;
        fold.served_up_to(next_generation);
        remove_leftovers(directory, compact, &field_ids)?;
        for &field_id in &field_ids {
            compact_generations(directory, &merged, field_id, compact)?;
        }
        generations.retain(|g| !merged.contains(g));
        generations.push(compact);
    }
    let compact_ms = t_compact.elapsed().as_secs_f64() * 1e3;

    // Test door: what happens between a fold's new generation written and its swap into the live dictionary.
    crate::fail_point!("fold_once::before_swap");

    // Swap: the live meta may have gained pairs since the snapshot.
    let t_open = std::time::Instant::now();
    let live_pairs = {
        let _meta_lock = fold.lock_meta();
        let current = live_dictionary(index)?;
        let mut meta = current.meta().clone();
        meta.next_ids = current.next_ids();
        meta.generations = generations;
        meta.next_generation = next_generation;
        meta.pending_segments.retain(|u| !snapshot.pending_segments.contains(u));
        let live_pairs = meta.pending_segments.len();
        let next = SfxDictionary::open(directory, &meta, Some(&current));
        if !next.missing_parts().is_empty() {
            return Err(crate::LucivyError::SystemError(format!(
                "the dictionary to swap in lacks parts its meta names: {}", next.missing_parts().join(", "))));
        }
        index.set_sfx_dictionary(Some(Arc::new(next)));
        fold.mark_changed();
        live_pairs
    };
    if verbose {
        let compaction = match compacted {
            Some(n) => format!("compaction of {n} generations {compact_ms:.0} ms"),
            None => format!("no compaction ({compact_ms:.0} ms sizing)"),
        };
        eprintln!("[dictionary] fold: generation {generation} from {} pair(s), {texts_folded} texts, {fold_ms:.0} ms; {compaction}; reopened {:.0} ms; {live_pairs} pair(s) still pending",
            snapshot.pending_segments.len(), t_open.elapsed().as_secs_f64() * 1e3);
    }
    Ok(true)
}

/// What `compact_dead_texts` did.
#[derive(Debug, Default, Clone)]
pub struct DeadTextsReport {
    /// The generation written, or `None` when there was nothing to do.
    pub generation: Option<u64>,
    /// Texts in the live generations before.
    pub texts_before: u64,
    /// Texts in the generation written.
    pub texts_after: u64,
    /// Bytes of the live generations before.
    pub bytes_before: u64,
    /// Bytes of the generation written.
    pub bytes_after: u64,
    /// Dead texts kept one more cycle in the reprieve generation.
    pub reprieved: u64,
    /// Texts of the reprieve that a live segment cites again: `field <f> id <id>, segment <uuid>` — a
    /// segment the previous compaction did not see. Each is also written to stderr.
    pub revived: Vec<String>,
}

/// Merge every live generation into one that keeps only the ids `live`
/// names per field — the ids the live segments' `.gmap`s cite — then swap
/// the live dictionary. A text no live document holds any more leaves the
/// dictionary; no id is renumbered and no segment changes. The caller holds
/// the fold slot, has checked that no pair is pending and that nothing can
/// mint or merge meanwhile, and writes `meta.json` afterwards
/// (`segment_updater_actor`, `SuCompactDictionaryMsg`).
pub(crate) fn compact_dead_texts(
    index: &Index,
    live: &std::collections::HashMap<u32, Vec<u32>>,
) -> crate::Result<DeadTextsReport> {
    let directory = index.directory();
    let dictionary = live_dictionary(index)?;
    let snapshot = dictionary.meta().clone();
    if !snapshot.pending_segments.is_empty() {
        return Err(crate::LucivyError::SystemError(format!(
            "dictionary compaction: {} pending pair(s) — fold first", snapshot.pending_segments.len())));
    }
    let field_ids = snapshot.field_ids.clone();
    let mut report = DeadTextsReport {
        bytes_before: snapshot.generations.iter().map(|&g| generation_bytes(directory, g, &field_ids)).sum(),
        ..DeadTextsReport::default()
    };
    if snapshot.generations.is_empty() {
        return Ok(report);
    }
    let fold = index.dictionary_fold().clone();
    let mut next_generation = fold.first_free_generation(snapshot.next_generation.max(1));
    let generation = next_generation;
    let reprieve = next_generation + 1;
    next_generation += 2;
    fold.served_up_to(next_generation);
    remove_leftovers(directory, generation, &field_ids)?;
    remove_leftovers(directory, reprieve, &field_ids)?;
    // The reprieve of the last compaction, if a fold has not merged it away since.
    let old_reprieve = snapshot.reprieve_generation.filter(|g| snapshot.generations.contains(g));
    let empty: Vec<u32> = Vec::new();
    let mut dropped: Vec<(u32, Vec<u32>)> = Vec::new();
    for &field_id in &field_ids {
        let mut sfx_parts: Vec<OwnedBytes> = Vec::new();
        let mut termtexts_parts: Vec<OwnedBytes> = Vec::new();
        for &g in &snapshot.generations {
            let Some((sfx, texts)) = open_part(directory,
                std::path::Path::new(&crate::suffix_fst::dictionary::dictionary_file_name(g, field_id, "sfx")),
                std::path::Path::new(&crate::suffix_fst::dictionary::dictionary_file_name(g, field_id, "termtexts")))? else { continue };
            let texts = texts.read_bytes()?;
            if let Some(r) = TermTextsReaderV3::open(texts.as_slice()) {
                report.texts_before += r.num_terms() as u64;
            }
            sfx_parts.push(sfx.read_bytes()?);
            termtexts_parts.push(texts);
        }
        let ids = live.get(&field_id).unwrap_or(&empty);
        if sfx_parts.is_empty() {
            write_generation(directory, generation, field_id, &[])?;
            write_generation(directory, reprieve, field_id, &[])?;
            continue;
        }
        // The ids of the reprieve: a cited one comes back (`revived`), the others go.
        let reprieved_before: std::collections::HashSet<u32> = old_reprieve
            .and_then(|g| directory.open_read(std::path::Path::new(
                &crate::suffix_fst::dictionary::dictionary_file_name(g, field_id, "termtexts"))).ok())
            .and_then(|f| f.read_bytes().ok())
            .map(|b| TermTextsReaderV3::open(b.as_slice()).map(|r| r.ids().collect()).unwrap_or_default())
            .unwrap_or_default();
        for &id in ids {
            if reprieved_before.contains(&id) {
                report.revived.push(format!("field {field_id} id {id}"));
            }
        }
        // The texts of the last reprieve no one cites leave the dictionary now: their ids leave the pending
        // table too, below, once the new dictionary is live.
        let mut gone: Vec<u32> = reprieved_before.iter().copied().filter(|id| ids.binary_search(id).is_err()).collect();
        gone.sort_unstable();
        dropped.push((field_id, gone));
        let keep = |id: u32| ids.binary_search(&id).is_ok();
        let compacted = compact_parts_keeping(directory, sfx_parts.clone(), termtexts_parts.clone(), field_id, generation, Some(&keep))?;
        report.texts_after += compacted.texts as u64;
        // The dead texts, but those of the last reprieve: one more cycle, still read.
        let spare = |id: u32| ids.binary_search(&id).is_err() && !reprieved_before.contains(&id);
        let spared = compact_parts_keeping(directory, sfx_parts, termtexts_parts, field_id, reprieve, Some(&spare))?;
        report.reprieved += spared.texts as u64;
    }
    report.bytes_after = generation_bytes(directory, generation, &field_ids) + generation_bytes(directory, reprieve, &field_ids);
    report.generation = Some(generation);

    let fold = index.dictionary_fold().clone();
    let _meta_lock = fold.lock_meta();
    let current = live_dictionary(index)?;
    let mut meta = current.meta().clone();
    if !meta.pending_segments.is_empty() || meta.generations != snapshot.generations {
        return Err(crate::LucivyError::SystemError(
            "dictionary compaction: the live dictionary changed meanwhile".to_string()));
    }
    meta.next_ids = current.next_ids();
    meta.generations = vec![generation, reprieve];
    meta.reprieve_generation = Some(reprieve);
    meta.next_generation = next_generation;
    let next = SfxDictionary::open(directory, &meta, Some(&current));
    if !next.missing_parts().is_empty() {
        return Err(crate::LucivyError::SystemError(format!(
            "the dictionary to swap in lacks parts its meta names: {}", next.missing_parts().join(", "))));
    }
    for (field_id, gone) in &dropped {
        next.forget_pending_ids(*field_id, &|id| u32::try_from(id).is_ok_and(|id| gone.binary_search(&id).is_ok()));
    }
    index.set_sfx_dictionary(Some(Arc::new(next)));
    fold.mark_changed();
    Ok(report)
}

/// After `save_metas`: delete the pairs of committed segments that the
/// `meta.json` just written no longer names — folded into a generation it
/// does name. A pair still named on disk stays, whatever the live
/// dictionary says: a crash before the next commit reopens from the disk.
///
/// **Under the meta lock, tried, never waited for** (24 December 2026). A
/// reader reloading holds `META_LOCK` from its read of `meta.json` to the
/// opening of the dictionary it names: deleted in between, a pair that meta
/// still named was skipped, and the reader answered nothing for its words,
/// without an error, until its next reload (ticket
/// `2026-12-24-un-dictionnaire-ouvert-pendant-un-repli-peut-perdre-des-paires-en-silence`).
/// A busy lock deletes nothing this turn, as the collection does
/// (`ManagedDirectory::garbage_collect`, never blocking since 4.6.1): the
/// pairs no meta names wait for the next call — the next commit, fold or
/// compaction — which walks the committed segments again. A pair left so is
/// never read: no meta names it, and only named pairs are opened.
pub(crate) fn delete_consumed_pairs(shared: &Arc<SegmentUpdaterShared>) -> crate::Result<()> {
    let index = &shared.index;
    if index.settings().sfx_version != DICTIONARY_SFX_VERSION {
        return Ok(());
    }
    let try_meta_lock = Lock { filepath: META_LOCK.filepath.clone(), is_blocking: false };
    let _meta_lock = match index.directory().acquire_lock(&try_meta_lock) {
        Ok(lock) => lock,
        Err(LockError::LockBusy) => {
            log::info!("Consumed dictionary pairs kept this turn: a reader holds the meta lock");
            return Ok(());
        }
        Err(err) => return Err(crate::LucivyError::from(err)),
    };
    let written = shared.load_meta();
    let Some(dict) = written.sfx_dictionary.as_ref() else { return Ok(()) };
    let mut named: HashSet<String> = dict.pending_segments.iter().cloned().collect();
    // A kept tagged generation (lucivy 4.4) may still name pairs as pending: they stay with it.
    for g in crate::index::kept_tagged_generations(index.directory()) {
        let kept = index.directory().atomic_read(&crate::index::tagged_meta_path(g)).ok()
            .and_then(|b| String::from_utf8(b).ok()).and_then(|s| index.parse_metas(&s).ok());
        if let Some(d) = kept.and_then(|m| m.sfx_dictionary) {
            named.extend(d.pending_segments);
        }
    }
    // The segments of the meta written, not those committed in RAM (24 December 2026, review of `7741633`, F1): a
    // segment a refused commit marked committed in RAM is not in it, its pair is pending in the live dictionary, and
    // deleting it left a later meta naming a pair gone.
    for meta in written.segments.iter() {
        let uuid = meta.id().uuid_string();
        if named.contains(&uuid) {
            continue;
        }
        for &field_id in meta.sfx_field_ids() {
            for path in pair_file_names(&uuid, field_id).into_iter().flat_map(|(a, b)| [a, b]) {
                match index.directory().delete(&path) {
                    Ok(()) | Err(crate::directory::error::DeleteError::FileDoesNotExist(_)) => {}
                    Err(e) => return Err(crate::LucivyError::SystemError(
                        format!("cannot delete consumed {}: {e}", path.display()))),
                }
            }
        }
    }
    Ok(())
}
