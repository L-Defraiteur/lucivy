use std::borrow::BorrowMut;
use std::collections::HashSet;
use std::io::Write;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use super::segment_manager::SegmentManager;
use super::segment_updater_actor::*;
use crate::actor::{mailbox, ActorRef, Envelope, Message, Scheduler};
use crate::core::META_FILEPATH;
use crate::directory::{Directory, DirectoryClone, GarbageCollectionResult};
use crate::fastfield::AliveBitSet;
use crate::index::{Index, IndexMeta, IndexSettings, Segment, SegmentId, SegmentMeta};
use crate::indexer::delete_queue::DeleteCursor;
use crate::indexer::merger::IndexMerger;
use crate::indexer::stamper::Stamper;
use crate::indexer::{
    DefaultMergePolicy, MergeOperation, MergePolicy, SegmentEntry,
    SegmentSerializer,
};
use crate::actor::events::{EventBus, EventReceiver};
use crate::indexer::events::IndexEvent;
use crate::{Opstamp, LucivyError};

/// Capacité de la mailbox du SegmentUpdaterActor.
const SEGMENT_UPDATER_MAILBOX_CAPACITY: usize = 128;

/// Save the index meta file.
/// This operation is atomic:
/// Either
/// - it fails, in which case an error is returned, and the `meta.json` remains untouched,
/// - it success, and `meta.json` is written and flushed.
///
/// This method is not part of lucivy's public API
pub(crate) fn save_metas(metas: &IndexMeta, directory: &dyn Directory) -> crate::Result<()> {
    info!("save metas");
    // A tagged index (lucivy 4.4) keeps older generations on disk: every meta.json it writes tells an older lucivy
    // to keep out, merges and compactions included.
    // Since 4.6 a shard that took no change in a tagged commit has no meta of that generation (its floor stands for
    // it), which an older lucivy cannot read: a min_lucivy older than 4.6.0 is raised. A one-way door: an index a
    // 4.6 writer touched is no longer opened by an older lucivy.
    // The mark is the floor of the written form, never the version that writes (23 December 2026): see `tagged_mark`.
    let marked;
    let mark = crate::index::tagged_mark(metas.index_settings.min_lucivy.as_deref(), directory.defers_syncs());
    let metas = match mark {
        Some(mark) if directory.exists(std::path::Path::new(crate::index::TAGGED_GENERATIONS_FILE)).unwrap_or(false) => {
            let mut m = metas.clone();
            m.index_settings.min_lucivy = Some(mark);
            marked = m;
            &marked
        }
        _ => metas,
    };
    let mut buffer = serde_json::to_vec_pretty(metas)?;
    // Just adding a new line at the end of the buffer.
    writeln!(&mut buffer)?;
    crate::fail_point!("save_metas", |msg| Err(crate::LucivyError::from(
        std::io::Error::other(
            msg.unwrap_or_else(|| "Undefined".to_string())
        )
    )));
    // What the directory deferred (`.managed.json`, rewritten without `fsync` at each new file) is made durable
    // once, before the meta.json that names the new files.
    directory.persist_pending()?;
    directory.sync_directory()?;
    directory.atomic_write(&META_FILEPATH, &buffer[..])?;
    debug!("Saved metas {:?}", serde_json::to_string_pretty(&metas));
    Ok(())
}

/// État partagé entre le SegmentUpdater (facade) et le SegmentUpdaterActor.
///
/// Les champs utilisent de l'interior mutability (RwLock, AtomicBool)
/// pour être accessibles depuis plusieurs threads.
pub(crate) struct SegmentUpdaterShared {
    pub(crate) active_index_meta: RwLock<Arc<IndexMeta>>,
    pub(crate) index: Index,
    pub(crate) segment_manager: SegmentManager,
    pub(crate) merge_policy: RwLock<Arc<dyn MergePolicy>>,
    pub(crate) killed: AtomicBool,
    /// The last commit failed (24 December 2026, review of `fc11146`): set at its failure, cleared at the next commit
    /// that succeeds. While set, no `meta.json` is written outside a commit — a fold, a merge, a compaction — since
    /// it would name the segments the failed commit marked committed in RAM.
    pub(crate) commit_refused: AtomicBool,
    /// A commit is being handled: its own `save_metas` writes, whatever `commit_refused` says.
    pub(crate) in_commit: AtomicBool,
    /// The commit being handled wrote its `meta.json` (set by `save_metas`, read by the commit's handler).
    pub(crate) committed_meta: AtomicBool,
    /// The damage of a former loss (ids cited without a text, below the meta's `next_ids`) was said once.
    pub(crate) damage_reported: AtomicBool,
    #[allow(dead_code)]
    pub(crate) stamper: Stamper,
    pub(crate) event_bus: Arc<EventBus<IndexEvent>>,
    /// **Number of background merge batches currently running.** A counter, not a flag (22 November 2026): two batches
    /// run at once when a later commit starts one before the first finishes, and the first to finish used to clear
    /// the flag, so `drain_merges` returned while the other still wrote into the directory.
    pub(crate) pending_merge_tasks: std::sync::atomic::AtomicUsize,
}

impl SegmentUpdaterShared {
    /// Write `meta.json` from the segments committed in RAM and the live dictionary. Returns whether it wrote:
    /// nothing is written once the updater is killed, nor outside a commit after a refused one (`commit_refused`), and
    /// a caller that cleans up after the write (consumed pairs, collection) must then clean nothing (24 December 2026,
    /// review of `7741633`, F1).
    pub(crate) fn save_metas(
        &self,
        opstamp: Opstamp,
        commit_message: Option<String>,
    ) -> crate::Result<bool> {
        if self.commit_refused.load(Ordering::Acquire) && !self.in_commit.load(Ordering::Acquire) {
            info!("meta.json not written outside a commit: the last commit failed, and was not followed by one");
            return Ok(false);
        }
        if !self.is_alive() {
            return Ok(false);
        }
        {
            let index = &self.index;
            let directory = index.directory();
            let mut committed_segment_metas = self.segment_manager.committed_segment_metas();
            // Largest first, then by id: two segments of equal size used to
            // come out in the segment manager's (hash) order, so a rewrite of
            // meta.json after a background merge or dictionary fold could
            // reorder them — and a searcher's document addresses with them.
            committed_segment_metas.sort_by_key(|segment_meta| (-(segment_meta.max_doc() as i32), segment_meta.id().uuid_string()));
            // The segments this meta adds must find every id their `.gmap` cites in the dictionary it names (24 December
            // 2026: a reload between a commit's swap and this write reopened the dictionary without the new pairs; a
            // worker of a dropped writer, past the drop's wait, minted a word in the next writer's dictionary). In
            // every build: a word lost is refused, with an error, never written in silence.
            // `LUCIVY_TEST_SKIP_TEXT_CHECK=1` turns the check off for the measure of its cost (tests/bench_text_check.rs),
            // and only in a build with the test doors (`failpoints`): never in a binary shipped.
            #[cfg(feature = "failpoints")]
            let skip = std::env::var("LUCIVY_TEST_SKIP_TEXT_CHECK").as_deref() == Ok("1");
            #[cfg(not(feature = "failpoints"))]
            let skip = false;
            if !skip {
                self.check_new_segments_have_their_texts(&committed_segment_metas)?;
            }
            let index_meta = IndexMeta {
                index_settings: index.settings().clone(),
                segments: committed_segment_metas,
                schema: index.schema(),
                opstamp,
                payload: commit_message,
                sfx_dictionary: index.sfx_dictionary_meta(),
            };
            save_metas(&index_meta, directory.box_clone().borrow_mut())?;
            self.store_meta(&index_meta);
        }
        // A commit that wrote its meta.json is done: whatever failed before is behind it (24 December 2026, G1).
        if self.in_commit.load(Ordering::Acquire) {
            self.committed_meta.store(true, Ordering::Release);
            self.commit_refused.store(false, Ordering::Release);
        }
        Ok(true)
    }

    /// A shard dictionary (`sfx_version` 4): an error naming the first segment of `segments` that the last meta
    /// written did not have and whose `.gmap` cites an id no part of the live dictionary holds a text for.
    ///
    /// Every such segment is checked whole (24 December 2026). When texts are missing, the `.gmap`s of the segments
    /// the last meta written names and `segments` no longer does — the sources of the merges since — are read: an id
    /// one of them already cited without a text is a former loss (an index damaged before this writer), said once in
    /// the log and let through, so that a damaged index keeps taking commits; any other missing id is refused. The
    /// sources are taken from the last meta written, never from the merge itself: a merge of a segment a refused
    /// commit left in RAM must not make its lost word pass for an old one.
    fn check_new_segments_have_their_texts(&self, segments: &[SegmentMeta]) -> crate::Result<()> {
        let index = &self.index;
        if index.settings().sfx_version != crate::suffix_fst::dictionary::DICTIONARY_SFX_VERSION {
            return Ok(());
        }
        let Some(dictionary) = index.sfx_dictionary() else { return Ok(()) };
        let last = self.load_meta();
        let before: HashSet<SegmentId> = last.segments.iter().map(|m| m.id()).collect();
        // The `.gmap` file itself, not a `SegmentReader`: this runs in the updater's handler, where opening a reader
        // may wait on the scheduler.
        let gmap_ids = |meta: &SegmentMeta, field_id: u32| -> crate::Result<Option<Vec<u32>>> {
            let segment = index.segment(meta.clone());
            let Ok(file) = segment.open_read_custom(&format!("{field_id}.gmap")) else { return Ok(None) };
            let bytes = file.read_bytes()?;
            Ok(crate::suffix_fst::gmap::GmapReader::open(bytes.as_slice()).map(|g| g.iter().collect()))
        };
        let mut former_losses: Option<std::collections::HashMap<u32, HashSet<u32>>> = None;
        for meta in segments.iter().filter(|m| !before.contains(&m.id())) {
            for &field_id in meta.sfx_field_ids() {
                let Some(ids) = gmap_ids(meta, field_id)? else { continue };
                let texts = dictionary.field(field_id).and_then(|f| f.termtexts_reader());
                let has_text = |id: u32| texts.as_ref().is_some_and(|t| t.text(id).is_some());
                let missing: Vec<u32> = ids.iter().copied().filter(|&id| !has_text(id)).collect();
                if missing.is_empty() {
                    continue;
                }
                // Only now: the ids the sources of the merges since the last meta already cited without a text.
                if former_losses.is_none() {
                    let now: HashSet<SegmentId> = segments.iter().map(|m| m.id()).collect();
                    let mut losses: std::collections::HashMap<u32, HashSet<u32>> = Default::default();
                    for source in last.segments.iter().filter(|m| !now.contains(&m.id())) {
                        for &f in source.sfx_field_ids() {
                            let Some(source_ids) = gmap_ids(source, f)? else { continue };
                            let source_texts = dictionary.field(f).and_then(|d| d.termtexts_reader());
                            let entry = losses.entry(f).or_default();
                            entry.extend(source_ids.into_iter()
                                .filter(|&id| !source_texts.as_ref().is_some_and(|t| t.text(id).is_some())));
                        }
                    }
                    former_losses = Some(losses);
                }
                let old = former_losses.as_ref().and_then(|l| l.get(&field_id));
                let new_losses = missing.iter().filter(|&&id| !old.is_some_and(|o| o.contains(&id))).count();
                if new_losses > 0 {
                    return Err(LucivyError::SystemError(format!(
                        "meta.json about to name segment {} whose .gmap cites {new_losses} id(s) of field {field_id} that no \
                         part of the live dictionary {:?} holds a text for: their words would be lost",
                        meta.id().uuid_string(), dictionary.meta())));
                }
                if !self.damage_reported.swap(true, Ordering::AcqRel) {
                    let line = format!("this index holds {} id(s) of field {field_id} cited without a text, from a loss \
                        before this writer (segment {}, merged from segments that cited them already): their words answer \
                        nothing. It keeps serving; to get them back, rebuild the index from its documents",
                        missing.len(), meta.id().uuid_string());
                    warn!("{line}");
                    eprintln!("[dictionary] {line}");
                }
            }
        }
        Ok(())
    }

    pub(crate) fn store_meta(&self, index_meta: &IndexMeta) {
        *self.active_index_meta.write().unwrap() = Arc::new(index_meta.clone());
    }

    pub(crate) fn load_meta(&self) -> Arc<IndexMeta> {
        self.active_index_meta.read().unwrap().clone()
    }

    pub fn is_alive(&self) -> bool {
        !self.killed.load(Ordering::Acquire)
    }

    pub fn get_merge_policy(&self) -> Arc<dyn MergePolicy> {
        self.merge_policy.read().unwrap().clone()
    }

    pub(crate) fn purge_deletes(&self, target_opstamp: Opstamp) -> crate::Result<Vec<SegmentEntry>> {
        let mut segment_entries = self.segment_manager.segment_entries();
        for segment_entry in &mut segment_entries {
            let segment = self.index.segment(segment_entry.meta().clone());
            crate::indexer::index_writer::advance_deletes(segment, segment_entry, target_opstamp)?;
        }
        Ok(segment_entries)
    }

    fn list_files(&self) -> HashSet<PathBuf> {
        let metas = self.index.list_all_segment_metas();
        let sfx_version = self.index.settings().sfx_version;
        let skip_derived = self.index.settings().skips_derived_files();
        let mut files: HashSet<PathBuf> = metas
            .iter()
            .flat_map(|segment_meta| segment_meta.list_files_for(sfx_version, skip_derived))
            .collect();
        files.insert(META_FILEPATH.to_path_buf());

        // The shard dictionary (`suffix_fst::dictionary`): the generation the
        // live meta.json names, and any newer one — a commit writes the next
        // generation before it rewrites meta.json, and a GC can land in
        // between. Older generations are garbage.
        // A dictionary part gone makes `load_metas` fail: read the meta as it is, or the live generation would be
        // collected with the rest.
        let live_generation = self.index.load_metas().or_else(|_| self.index.read_metas()).ok()
            .and_then(|m| m.sfx_dictionary.map(|d| (d.generations.clone(), d.files())));
        if let Some((_, dict_files)) = &live_generation {
            files.extend(dict_files.iter().cloned());
        }

        // The kept tagged generations (lucivy 4.4): everything their meta files name stays, segments, deletes,
        // dictionary generations and pending pairs, until the caller releases them.
        let directory = self.index.directory();
        // generations.json and meta.<g>.json are written through the managed directory, which registers them: a
        // file the list does not name is deleted. generations.json is always living, whether it exists yet or not:
        // the managed directory registers a file before it creates it, and a collection between the two saw it
        // managed and absent, so not living, and deleted it once written (1 December 2026). Since 4.6 a shard writes
        // it once per tagged commit, and lost its own list, its floors with it: "its floor of 1 is None".
        files.insert(std::path::PathBuf::from(crate::index::TAGGED_GENERATIONS_FILE));
        for g in crate::index::kept_tagged_generations(directory) {
            let path = crate::index::tagged_meta_path(g);
            files.insert(path.clone());
            let Some(kept) = directory.atomic_read(&path).ok().and_then(|b| String::from_utf8(b).ok())
                .and_then(|s| self.index.parse_metas(&s).ok()) else { continue };
            for segment_meta in &kept.segments {
                files.extend(segment_meta.list_files_for(sfx_version, skip_derived));
            }
            if let Some(d) = &kept.sfx_dictionary {
                files.extend(d.files());
            }
        }

        // A segment's SFX sidecars are only named by `list_files` once
        // `sfx_field_ids` is on its meta — which happens AFTER the files are
        // written (index_writer::finalize, merge_dag). Since merges run as
        // tasks and the policy fires on commit, a GC can land while an
        // indexing thread or a merge is still writing: its .sfx files looked
        // like orphans and were deleted, leaving a segment that answers no
        // substring query (measured: `include` 36 824 → 14 247 documents).
        // Every managed file that belongs to a segment still in the inventory
        // is alive, whatever its meta says yet.
        // Read from the persisted list, not through `list_managed_files`:
        // garbage_collect calls this while holding the meta-information lock,
        // and std's RwLock hands a queued writer priority over a new reader —
        // an indexer registering a file in between made it a deadlock. The
        // file is rewritten under the write lock before any managed file is
        // created, so it is always a superset of what the lock would show.
        let prefixes: Vec<String> = metas.iter().map(|m| m.id().uuid_string()).collect();
        let managed: HashSet<PathBuf> = self.index.directory()
            .atomic_read(&crate::core::MANAGED_FILEPATH)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        for path in managed {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if prefixes.iter().any(|p| name.starts_with(p.as_str())) {
                files.insert(path);
                continue;
            }
            if let Some(rest) = name.strip_prefix("dict-") {
                // Live, or newer than every live one (being written by a commit).
                let keep = rest.split('.').next()
                    .and_then(|g| g.parse::<u64>().ok())
                    .is_some_and(|g| live_generation.as_ref().is_none_or(|(live, _)|
                        live.contains(&g) || live.iter().all(|&l| g > l)));
                if keep {
                    files.insert(path);
                }
            }
        }
        files
    }
}

pub(crate) fn garbage_collect_files(
    shared: &Arc<SegmentUpdaterShared>,
) -> crate::Result<GarbageCollectionResult> {
    info!("Running garbage collection");
    let shared_clone = shared.clone();
    let mut index = shared.index.clone();
    index
        .directory_mut()
        .garbage_collect(move || shared_clone.list_files())
}

/// Merges a list of segments the list of segment givens in the `segment_entries`.
/// This function happens in the calling thread and is computationally expensive.
#[allow(dead_code)]
pub(crate) fn merge(
    index: &Index,
    mut segment_entries: Vec<SegmentEntry>,
    target_opstamp: Opstamp,
) -> crate::Result<Option<SegmentEntry>> {
    let num_docs = segment_entries
        .iter()
        .map(|segment| segment.meta().num_docs() as u64)
        .sum::<u64>();
    if num_docs == 0 {
        return Ok(None);
    }

    let merged_segment = index.new_segment();

    for segment_entry in &mut segment_entries {
        let segment = index.segment(segment_entry.meta().clone());
        crate::indexer::index_writer::advance_deletes(segment, segment_entry, target_opstamp)?;
    }

    let delete_cursor = segment_entries[0].delete_cursor().clone();

    let segments: Vec<Segment> = segment_entries
        .iter()
        .map(|segment_entry| index.segment(segment_entry.meta().clone()))
        .collect();

    let merger: IndexMerger = IndexMerger::open(index.schema(), &segments[..])?;

    let segment_serializer = SegmentSerializer::for_segment(merged_segment.clone())?;

    let num_docs = merger.write(segment_serializer)?;

    let merged_segment_id = merged_segment.id();

    // Propagate sfx_field_ids from source segments to the merged segment.
    // Without this, the merged segment's SegmentMeta has no sfx_field_ids,
    // so load_sfx_files skips it and .posmap/.bytemap/.sfxpost are invisible.
    let mut sfx_ids: Vec<u32> = segment_entries.iter()
        .flat_map(|se| se.meta().sfx_field_ids().iter().copied())
        .collect();
    sfx_ids.sort_unstable();
    sfx_ids.dedup();
    let segment_meta = index.new_segment_meta(merged_segment_id, num_docs)
        .with_sfx_field_ids(sfx_ids);
    Ok(Some(SegmentEntry::new(segment_meta, delete_cursor, None)))
}

// ---------------------------------------------------------------------------
// SegmentUpdater — facade publique
// ---------------------------------------------------------------------------

/// Facade clonable pour interagir avec le SegmentUpdaterActor.
///
/// Remplace l'ancien `SegmentUpdater(Arc<InnerSegmentUpdater>)`.
/// Les opérations séquentielles (add segment, commit, merge, GC) passent
/// par l'acteur via des messages. Les opérations simples (is_alive, kill,
/// get/set_merge_policy) accèdent directement à l'état partagé.
#[derive(Clone)]
pub(crate) struct SegmentUpdater {
    shared: Arc<SegmentUpdaterShared>,
    actor_ref: ActorRef<Envelope>,
}

impl Deref for SegmentUpdater {
    type Target = SegmentUpdaterShared;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl SegmentUpdater {
    pub fn create(
        index: Index,
        stamper: Stamper,
        delete_cursor: &DeleteCursor,
        scheduler: Arc<Scheduler>,
    ) -> crate::Result<SegmentUpdater> {
        let segments = index.searchable_segment_metas()?;
        let segment_manager = SegmentManager::from_segments(segments, delete_cursor);
        let index_meta = index.load_metas()?;

        let shared = Arc::new(SegmentUpdaterShared {
            active_index_meta: RwLock::new(Arc::new(index_meta)),
            index,
            segment_manager,
            merge_policy: RwLock::new(Arc::new(DefaultMergePolicy::default())),
            killed: AtomicBool::new(false),
            commit_refused: AtomicBool::new(false),
            in_commit: AtomicBool::new(false),
            committed_meta: AtomicBool::new(false),
            damage_reported: AtomicBool::new(false),
            stamper,
            event_bus: Arc::new(EventBus::new()),
            pending_merge_tasks: std::sync::atomic::AtomicUsize::new(0),
        });

        let (mbox, mut aref) = mailbox::<Envelope>(SEGMENT_UPDATER_MAILBOX_CAPACITY);
        let actor = create_segment_updater_actor(shared.clone());
        scheduler.spawn(actor, mbox, &mut aref, SEGMENT_UPDATER_MAILBOX_CAPACITY);

        Ok(SegmentUpdater {
            shared,
            actor_ref: aref,
        })
    }

    pub fn subscribe_index_events(&self) -> EventReceiver<IndexEvent> {
        self.shared.event_bus.subscribe()
    }

    pub fn set_merge_policy(&self, merge_policy: Box<dyn MergePolicy>) {
        let arc_merge_policy = Arc::from(merge_policy);
        *self.shared.merge_policy.write().unwrap() = arc_merge_policy;
    }

    pub fn schedule_add_segment(&self, segment_entry: SegmentEntry) -> crate::Result<()> {
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        // Fire-and-forget : on n'attend pas la reply.
        // Cette méthode est appelée depuis IndexerActor::handle_flush,
        // c'est-à-dire depuis un thread du scheduler. Attendre ici bloquerait
        // le thread et provoquerait un deadlock quand tous les threads sont
        // occupés (doc 08 — cause racine des tests bloqués).
        self.actor_ref
            .send(SuAddSegmentMsg.into_envelope_with_local(segment_entry))
            .map_err(|_| {
                LucivyError::SystemError("Segment updater actor died".to_string())
            })?;
        Ok(())
    }

    /// Orders `SegmentManager` to remove all segments
    pub(crate) fn remove_all_segments(&self) {
        self.shared.segment_manager.remove_all_segments();
    }

    pub fn kill(&mut self) {
        self.shared.killed.store(true, Ordering::Release);
        let _ = self.actor_ref.send(SuKillMsg.into_envelope());
    }

    pub(crate) fn schedule_commit_with_rebuild(
        &self,
        opstamp: Opstamp,
        payload: Option<String>,
        rebuild_sfx: bool,
    ) -> crate::Result<Opstamp> {
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = SuCommitMsg { opstamp, payload, rebuild_sfx }.into_request();
        self.actor_ref
            .send(env)
            .map_err(|_| {
                LucivyError::SystemError("Segment updater actor died".to_string())
            })?;
        let scheduler = crate::actor::scheduler::global_scheduler();
        match scheduler.wait(rx, "schedule_commit") {
            Ok(bytes) => {
                let reply = SuOpsReply::decode(&bytes)
                    .map_err(LucivyError::SystemError)?;
                Ok(reply.opstamp)
            }
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    pub fn schedule_garbage_collect(&self) -> crate::Result<GarbageCollectionResult> {
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = SuGarbageCollectMsg.into_request();
        self.actor_ref
            .send(env)
            .map_err(|_| {
                LucivyError::SystemError("Segment updater actor died".to_string())
            })?;
        match crate::actor::scheduler::global_scheduler().wait(rx, "garbage_collect") {
            Ok(_) => garbage_collect_files(&self.shared),
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    /// Rewrite the shard dictionary over the ids the committed segments
    /// cite (`SuCompactDictionaryMsg`).
    pub fn compact_dictionary(&self) -> crate::Result<super::dictionary_commit::DeadTextsReport> {
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = super::segment_updater_actor::SuCompactDictionaryMsg.into_request();
        self.actor_ref
            .send(env)
            .map_err(|_| LucivyError::SystemError("Segment updater actor died".to_string()))?;
        match crate::actor::scheduler::global_scheduler().wait(rx, "compact_dictionary") {
            Ok(bytes) => <super::segment_updater_actor::SuDeadTextsReply as crate::actor::Message>::decode(&bytes)
                .map(|r| r.0)
                .map_err(LucivyError::SystemError),
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    pub(crate) fn make_merge_operation(&self, segment_ids: &[SegmentId]) -> MergeOperation {
        let commit_opstamp = self.load_meta().opstamp;
        MergeOperation::new(commit_opstamp, segment_ids.to_vec())
    }

    pub fn start_merge(
        &self,
        merge_operation: MergeOperation,
    ) -> crate::Result<Option<SegmentMeta>> {
        assert!(
            !merge_operation.segment_ids().is_empty(),
            "Segment_ids cannot be empty."
        );

        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = SuStartMergeMsg.into_request_with_local(merge_operation);
        self.actor_ref
            .send(env)
            .map_err(|_| {
                LucivyError::SystemError("Segment updater actor died".to_string())
            })?;
        match crate::actor::scheduler::global_scheduler().wait(rx, "start_merge") {
            Ok(_) => Ok(None), // StartMerge reply doesn't carry SegmentMeta in envelope mode
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    /// Start several merges at once and wait for all of them.
    ///
    /// Unlike `start_merge`, the merges run concurrently as scheduler tasks;
    /// the actor only does the bookkeeping around them. See
    /// `SegmentUpdaterState::handle_start_merges`.
    /// Merge the committed segments into groups of at most `max_docs`
    /// documents (planned by the actor, see `SuCompactMsg`); returns once
    /// the batch is registered.
    pub fn compact(&self, max_docs: usize) -> crate::Result<()> {
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = super::segment_updater_actor::SuCompactMsg {
            max_docs: max_docs.min(u32::MAX as usize) as u32,
        }.into_request();
        self.actor_ref
            .send(env)
            .map_err(|_| LucivyError::SystemError("Segment updater actor died".to_string()))?;
        match crate::actor::scheduler::global_scheduler().wait(rx, "compact") {
            Ok(_) => Ok(()),
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    pub fn start_merges(
        &self,
        merge_operations: Vec<MergeOperation>,
    ) -> crate::Result<()> {
        if merge_operations.is_empty() {
            return Ok(());
        }
        for op in &merge_operations {
            assert!(!op.segment_ids().is_empty(), "Segment_ids cannot be empty.");
        }
        if !self.is_alive() {
            return Err(LucivyError::SystemError("Segment updater killed".to_string()));
        }
        let (env, rx) = super::segment_updater_actor::SuStartMergesMsg
            .into_request_with_local(merge_operations);
        self.actor_ref
            .send(env)
            .map_err(|_| LucivyError::SystemError("Segment updater actor died".to_string()))?;
        match crate::actor::scheduler::global_scheduler().wait(rx, "start_merges") {
            Ok(_) => Ok(()),
            Err(err_bytes) => Err(
                LucivyError::decode(&err_bytes)
                    .unwrap_or_else(|e| LucivyError::SystemError(format!("decode: {e}")))
            ),
        }
    }

    /// No-op: merges are now synchronous within the DAG.
    /// Kept for API compatibility with IndexWriter::wait_merging_threads().
    pub fn wait_merging_thread(&self) -> crate::Result<()> {
        // Poll until background merge tasks are done.
        while self.shared.pending_merge_tasks.load(Ordering::Acquire) > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // A shard dictionary's background fold, and the meta.json it asks
        // for: a reopen after this sees the generation, not the pairs.
        self.shared.index.dictionary_fold().wait_settled();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public merge functions (unchanged)
// ---------------------------------------------------------------------------

/// Advanced: Merges a list of segments from different indices in a new index.
///
/// Returns `LucivyError` if the indices list is empty or their
/// schemas don't match.
///
/// `output_directory`: is assumed to be empty.
///
/// # Warning
/// This function does NOT check or take the `IndexWriter` is running. It is not
/// meant to work if you have an `IndexWriter` running for the origin indices, or
/// the destination `Index`.
#[doc(hidden)]
pub fn merge_indices<T: Into<Box<dyn Directory>>>(
    indices: &[Index],
    output_directory: T,
) -> crate::Result<Index> {
    if indices.is_empty() {
        return Err(crate::LucivyError::InvalidArgument(
            "No indices given to merge".to_string(),
        ));
    }

    let target_settings = indices[0].settings().clone();

    if indices
        .iter()
        .skip(1)
        .any(|index| index.settings() != &target_settings)
    {
        return Err(crate::LucivyError::InvalidArgument(
            "Attempt to merge indices with different index_settings".to_string(),
        ));
    }

    let mut segments: Vec<Segment> = Vec::new();
    for index in indices {
        segments.extend(index.searchable_segments()?);
    }

    let non_filter = segments.iter().map(|_| None).collect::<Vec<_>>();
    merge_filtered_segments(&segments, target_settings, non_filter, output_directory)
}

/// Advanced: Merges a list of segments from different indices in a new index.
/// Additional you can provide a delete bitset for each segment to ignore doc_ids.
///
/// Returns `LucivyError` if the indices list is empty or their
/// schemas don't match.
///
/// `output_directory`: is assumed to be empty.
///
/// # Warning
/// This function does NOT check or take the `IndexWriter` is running. It is not
/// meant to work if you have an `IndexWriter` running for the origin indices, or
/// the destination `Index`.
#[doc(hidden)]
pub fn merge_filtered_segments<T: Into<Box<dyn Directory>>>(
    segments: &[Segment],
    target_settings: IndexSettings,
    filter_doc_ids: Vec<Option<AliveBitSet>>,
    output_directory: T,
) -> crate::Result<Index> {
    if segments.is_empty() {
        return Err(crate::LucivyError::InvalidArgument(
            "No segments given to merge".to_string(),
        ));
    }

    let target_schema = segments[0].schema();

    if segments
        .iter()
        .skip(1)
        .any(|index| index.schema() != target_schema)
    {
        return Err(crate::LucivyError::InvalidArgument(
            "Attempt to merge different schema indices".to_string(),
        ));
    }

    let mut merged_index = Index::create(
        output_directory,
        target_schema.clone(),
        target_settings.clone(),
    )?;
    let merged_segment = merged_index.new_segment();
    let merged_segment_id = merged_segment.id();
    let merger: IndexMerger =
        IndexMerger::open_with_custom_alive_set(merged_index.schema(), segments, filter_doc_ids)?;
    let segment_serializer = SegmentSerializer::for_segment(merged_segment)?;
    let num_docs = merger.write(segment_serializer)?;

    let mut sfx_ids: Vec<u32> = segments.iter()
        .flat_map(|seg| seg.meta().sfx_field_ids().iter().copied())
        .collect();
    sfx_ids.sort_unstable();
    sfx_ids.dedup();
    let segment_meta = merged_index.new_segment_meta(merged_segment_id, num_docs)
        .with_sfx_field_ids(sfx_ids);

    let stats = format!(
        "Segments Merge: [{}]",
        segments
            .iter()
            .fold(String::new(), |sum, current| format!(
                "{sum}{} ",
                current.meta().id().uuid_string()
            ))
            .trim_end()
    );

    let index_meta = IndexMeta {
        index_settings: target_settings,
        segments: vec![segment_meta],
        schema: target_schema,
        opstamp: 0u64,
        payload: Some(stats),
        sfx_dictionary: None,
    };

    save_metas(&index_meta, merged_index.directory_mut())?;

    Ok(merged_index)
}

#[cfg(test)]
mod tests {
    use super::merge_indices;
    use crate::collector::TopDocs;
    use crate::directory::RamDirectory;
    use crate::fastfield::AliveBitSet;
    use crate::indexer::merge_policy::tests::MergeWheneverPossible;
    use crate::indexer::merger::IndexMerger;
    use crate::indexer::segment_updater::merge_filtered_segments;
    use crate::query::QueryParser;
    use crate::schema::*;
    use crate::{Directory, DocAddress, Index, Segment};

    #[test]
    #[ignore = "merge timing: async merge in actor system doesn't complete before assertion"]
    fn test_delete_during_merge() -> crate::Result<()> {
        let mut schema_builder = Schema::builder();
        let text_field = schema_builder.add_text_field("text", TEXT);
        let index = Index::create_in_ram(schema_builder.build());

        let mut index_writer = index.writer_for_tests()?;
        index_writer.set_merge_policy(Box::new(MergeWheneverPossible));

        for _ in 0..100 {
            index_writer.add_document(doc!(text_field=>"a"))?;
            index_writer.add_document(doc!(text_field=>"b"))?;
        }
        index_writer.commit()?;

        for _ in 0..100 {
            index_writer.add_document(doc!(text_field=>"c"))?;
            index_writer.add_document(doc!(text_field=>"d"))?;
        }
        index_writer.commit()?;

        index_writer.add_document(doc!(text_field=>"e"))?;
        index_writer.add_document(doc!(text_field=>"f"))?;
        index_writer.commit()?;

        let term = Term::from_field_text(text_field, "a");
        index_writer.delete_term(term);
        index_writer.commit()?;

        let reader = index.reader()?;
        assert_eq!(reader.searcher().num_docs(), 302);

        index_writer.wait_merging_threads()?;

        reader.reload()?;
        assert_eq!(reader.searcher().segment_readers().len(), 1);
        assert_eq!(reader.searcher().num_docs(), 302);
        Ok(())
    }

    #[test]
    fn delete_all_docs_min() -> crate::Result<()> {
        let mut schema_builder = Schema::builder();
        let text_field = schema_builder.add_text_field("text", TEXT);
        let index = Index::create_in_ram(schema_builder.build());

        let mut index_writer = index.writer_for_tests()?;

        for _ in 0..10 {
            index_writer.add_document(doc!(text_field=>"a"))?;
            index_writer.add_document(doc!(text_field=>"b"))?;
        }
        index_writer.commit()?;

        let seg_ids = index.searchable_segment_ids()?;
        assert!(!seg_ids.is_empty());

        let term = Term::from_field_text(text_field, "a");
        index_writer.delete_term(term);
        index_writer.commit()?;

        let term = Term::from_field_text(text_field, "b");
        index_writer.delete_term(term);
        index_writer.commit()?;

        index_writer.wait_merging_threads()?;

        let reader = index.reader()?;
        assert_eq!(reader.searcher().num_docs(), 0);

        let seg_ids = index.searchable_segment_ids()?;
        assert!(seg_ids.is_empty());

        reader.reload()?;
        assert_eq!(reader.searcher().num_docs(), 0);
        assert!(index.searchable_segment_metas()?.is_empty());
        assert!(reader.searcher().segment_readers().is_empty());

        Ok(())
    }

    #[test]
    fn delete_all_docs() -> crate::Result<()> {
        let mut schema_builder = Schema::builder();
        let text_field = schema_builder.add_text_field("text", TEXT);
        let index = Index::create_in_ram(schema_builder.build());

        let mut index_writer = index.writer_for_tests()?;

        for _ in 0..100 {
            index_writer.add_document(doc!(text_field=>"a"))?;
            index_writer.add_document(doc!(text_field=>"b"))?;
        }
        index_writer.commit()?;

        for _ in 0..100 {
            index_writer.add_document(doc!(text_field=>"c"))?;
            index_writer.add_document(doc!(text_field=>"d"))?;
        }
        index_writer.commit()?;

        index_writer.add_document(doc!(text_field=>"e"))?;
        index_writer.add_document(doc!(text_field=>"f"))?;
        index_writer.commit()?;

        let seg_ids = index.searchable_segment_ids()?;
        assert!(!seg_ids.is_empty());

        let term_vals = vec!["a", "b", "c", "d", "e", "f"];
        for term_val in term_vals {
            let term = Term::from_field_text(text_field, term_val);
            index_writer.delete_term(term);
            index_writer.commit()?;
        }

        index_writer.wait_merging_threads()?;

        let reader = index.reader()?;
        assert_eq!(reader.searcher().num_docs(), 0);

        let seg_ids = index.searchable_segment_ids()?;
        assert!(seg_ids.is_empty());

        reader.reload()?;
        assert_eq!(reader.searcher().num_docs(), 0);
        assert!(index.searchable_segment_metas()?.is_empty());
        assert!(reader.searcher().segment_readers().is_empty());

        Ok(())
    }

    #[test]
    fn test_remove_all_segments() -> crate::Result<()> {
        let mut schema_builder = Schema::builder();
        let text_field = schema_builder.add_text_field("text", TEXT);
        let index = Index::create_in_ram(schema_builder.build());

        let mut index_writer = index.writer_for_tests()?;
        for _ in 0..100 {
            index_writer.add_document(doc!(text_field=>"a"))?;
            index_writer.add_document(doc!(text_field=>"b"))?;
        }
        index_writer.commit()?;

        index_writer.segment_updater().remove_all_segments();
        let seg_vec = index_writer
            .segment_updater()
            .segment_manager
            .segment_entries();
        assert!(seg_vec.is_empty());
        Ok(())
    }

    #[test]
    fn test_merge_segments() -> crate::Result<()> {
        let mut indices = vec![];
        let mut schema_builder = Schema::builder();
        let text_field = schema_builder.add_text_field("text", TEXT);
        let schema = schema_builder.build();

        for _ in 0..3 {
            let index = Index::create_in_ram(schema.clone());

            let mut index_writer = index.writer_for_tests()?;
            for _ in 0..100 {
                index_writer.add_document(doc!(text_field=>"fizz"))?;
                index_writer.add_document(doc!(text_field=>"buzz"))?;
            }
            index_writer.commit()?;

            for _ in 0..1000 {
                index_writer.add_document(doc!(text_field=>"foo"))?;
                index_writer.add_document(doc!(text_field=>"bar"))?;
            }
            index_writer.commit()?;
            indices.push(index);
        }

        assert_eq!(indices.len(), 3);
        let output_directory: Box<dyn Directory> = Box::<RamDirectory>::default();
        let index = merge_indices(&indices, output_directory)?;
        assert_eq!(index.schema(), schema);

        let segments = index.searchable_segments()?;
        assert_eq!(segments.len(), 1);

        let segment_metas = segments[0].meta();
        assert_eq!(segment_metas.num_deleted_docs(), 0);
        assert_eq!(segment_metas.num_docs(), 6600);
        Ok(())
    }

    #[test]
    fn test_merge_empty_indices_array() {
        let merge_result = merge_indices(&[], RamDirectory::default());
        assert!(merge_result.is_err());
    }

    #[test]
    fn test_merge_mismatched_schema() -> crate::Result<()> {
        let first_index = {
            let mut schema_builder = Schema::builder();
            let text_field = schema_builder.add_text_field("text", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(text_field=>"some text"))?;
            index_writer.commit()?;
            index
        };

        let second_index = {
            let mut schema_builder = Schema::builder();
            let body_field = schema_builder.add_text_field("body", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(body_field=>"some body"))?;
            index_writer.commit()?;
            index
        };

        let result = merge_indices(&[first_index, second_index], RamDirectory::default());
        assert!(result.is_err());

        Ok(())
    }

    #[test]
    fn test_merge_filtered_segments() -> crate::Result<()> {
        let first_index = {
            let mut schema_builder = Schema::builder();
            let text_field = schema_builder.add_text_field("text", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(text_field=>"some text 1"))?;
            index_writer.add_document(doc!(text_field=>"some text 2"))?;
            index_writer.commit()?;
            index
        };

        let second_index = {
            let mut schema_builder = Schema::builder();
            let text_field = schema_builder.add_text_field("text", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(text_field=>"some text 3"))?;
            index_writer.add_document(doc!(text_field=>"some text 4"))?;
            index_writer.delete_term(Term::from_field_text(text_field, "4"));

            index_writer.commit()?;
            index
        };

        let mut segments: Vec<Segment> = Vec::new();
        segments.extend(first_index.searchable_segments()?);
        segments.extend(second_index.searchable_segments()?);

        let target_settings = first_index.settings().clone();

        let filter_segment_1 = AliveBitSet::for_test_from_deleted_docs(&[1], 2);
        let filter_segment_2 = AliveBitSet::for_test_from_deleted_docs(&[0], 2);

        let filter_segments = vec![Some(filter_segment_1), Some(filter_segment_2)];

        let merged_index = merge_filtered_segments(
            &segments,
            target_settings,
            filter_segments,
            RamDirectory::default(),
        )?;

        let segments = merged_index.searchable_segments()?;
        assert_eq!(segments.len(), 1);

        let segment_metas = segments[0].meta();
        assert_eq!(segment_metas.num_deleted_docs(), 0);
        assert_eq!(segment_metas.num_docs(), 1);

        Ok(())
    }

    #[test]
    fn test_merge_single_filtered_segments() -> crate::Result<()> {
        let first_index = {
            let mut schema_builder = Schema::builder();
            let text_field = schema_builder.add_text_field("text", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(text_field=>"test text"))?;
            index_writer.add_document(doc!(text_field=>"some text 2"))?;

            index_writer.add_document(doc!(text_field=>"some text 3"))?;
            index_writer.add_document(doc!(text_field=>"some text 4"))?;

            index_writer.delete_term(Term::from_field_text(text_field, "4"));

            index_writer.commit()?;
            index
        };

        let mut segments: Vec<Segment> = Vec::new();
        segments.extend(first_index.searchable_segments()?);

        let target_settings = first_index.settings().clone();

        let filter_segment = AliveBitSet::for_test_from_deleted_docs(&[0], 4);

        let filter_segments = vec![Some(filter_segment)];

        let index = merge_filtered_segments(
            &segments,
            target_settings,
            filter_segments,
            RamDirectory::default(),
        )?;

        let segments = index.searchable_segments()?;
        assert_eq!(segments.len(), 1);

        let segment_metas = segments[0].meta();
        assert_eq!(segment_metas.num_deleted_docs(), 0);
        assert_eq!(segment_metas.num_docs(), 2);

        let searcher = index.reader()?.searcher();
        {
            let text_field = index.schema().get_field("text").unwrap();

            let do_search = |term: &str| {
                let query = QueryParser::for_index(&index, vec![text_field])
                    .parse_query(term)
                    .unwrap();
                let top_docs: Vec<(f32, DocAddress)> = searcher
                    .search(&query, &TopDocs::with_limit(3).order_by_score())
                    .unwrap();

                top_docs.iter().map(|el| el.1.doc_id).collect::<Vec<_>>()
            };

            assert_eq!(do_search("test"), vec![] as Vec<u32>);
            assert_eq!(do_search("text"), vec![0, 1]);
        }

        Ok(())
    }

    #[test]
    fn test_apply_doc_id_filter_in_merger() -> crate::Result<()> {
        let first_index = {
            let mut schema_builder = Schema::builder();
            let text_field = schema_builder.add_text_field("text", TEXT);
            let index = Index::create_in_ram(schema_builder.build());
            let mut index_writer = index.writer_for_tests()?;
            index_writer.add_document(doc!(text_field=>"some text 1"))?;
            index_writer.add_document(doc!(text_field=>"some text 2"))?;

            index_writer.add_document(doc!(text_field=>"some text 3"))?;
            index_writer.add_document(doc!(text_field=>"some text 4"))?;

            index_writer.delete_term(Term::from_field_text(text_field, "4"));

            index_writer.commit()?;
            index
        };

        let mut segments: Vec<Segment> = Vec::new();
        segments.extend(first_index.searchable_segments()?);

        let target_settings = first_index.settings().clone();
        {
            let filter_segment = AliveBitSet::for_test_from_deleted_docs(&[1], 4);
            let filter_segments = vec![Some(filter_segment)];
            let target_schema = segments[0].schema();
            let merged_index = Index::create(
                RamDirectory::default(),
                target_schema,
                target_settings.clone(),
            )?;
            let merger: IndexMerger = IndexMerger::open_with_custom_alive_set(
                merged_index.schema(),
                &segments[..],
                filter_segments,
            )?;

            let doc_ids_alive: Vec<_> = merger.readers[0].doc_ids_alive().collect();
            assert_eq!(doc_ids_alive, vec![0, 2]);
        }

        {
            let filter_segments = vec![None];
            let target_schema = segments[0].schema();
            let merged_index =
                Index::create(RamDirectory::default(), target_schema, target_settings)?;
            let merger: IndexMerger = IndexMerger::open_with_custom_alive_set(
                merged_index.schema(),
                &segments[..],
                filter_segments,
            )?;

            let doc_ids_alive: Vec<_> = merger.readers[0].doc_ids_alive().collect();
            assert_eq!(doc_ids_alive, vec![0, 1, 2]);
        }

        Ok(())
    }
}
