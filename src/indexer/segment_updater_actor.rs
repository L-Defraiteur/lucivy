//! SegmentUpdaterActor — segment management via GenericActor.
//!
//! All commits and merges go through a single DAG pipeline.
//! No background merge state machine, no drain, no double save_metas.

use std::sync::Arc;

use crate::actor::envelope::{type_tag_hash, Message};
use crate::actor::generic_actor::GenericActor;
use crate::actor::handler::TypedHandler;
use crate::actor::ActorStatus;
use crate::directory::GarbageCollectionResult;
use crate::indexer::events::IndexEvent;
use crate::indexer::merge_operation::MergeOperation;
use crate::indexer::segment_updater::{garbage_collect_files, SegmentUpdaterShared};
use crate::indexer::SegmentEntry;

// ─── Messages ───────────────────────────────────────────────────────────────

pub(crate) struct SuAddSegmentMsg;
impl Message for SuAddSegmentMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuAddSegmentMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

pub(crate) struct SuCommitMsg {
    pub opstamp: crate::Opstamp,
    pub payload: Option<String>,
    /// If true, rebuild suffix FST for deferred segments after commit.
    pub rebuild_sfx: bool,
}
impl Message for SuCommitMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuCommitMsg") }
    fn encode(&self) -> Vec<u8> {
        let mut buf = self.opstamp.to_le_bytes().to_vec();
        match &self.payload {
            Some(p) => { buf.push(1); buf.extend_from_slice(p.as_bytes()); }
            None => { buf.push(0); }
        }
        buf.push(if self.rebuild_sfx { 1 } else { 0 });
        buf
    }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 9 { return Err("too short".into()); }
        let opstamp = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let payload = if bytes[8] == 1 {
            Some(String::from_utf8_lossy(&bytes[9..bytes.len() - 1]).to_string())
        } else { None };
        let rebuild_sfx = bytes.last().copied().unwrap_or(1) == 1;
        Ok(Self { opstamp, payload, rebuild_sfx })
    }
}

pub(crate) struct SuGarbageCollectMsg;
impl Message for SuGarbageCollectMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuGarbageCollectMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Compaction of the shard dictionary's dead texts (`dictionary_commit::
/// compact_dead_texts`): in the actor, so that no commit, merge or fold
/// interleaves. Refused while a merge runs, a fold runs, a pair is pending
/// or a segment is not committed.
pub(crate) struct SuCompactDictionaryMsg;
impl Message for SuCompactDictionaryMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuCompactDictionaryMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// The answer of `SuCompactDictionaryMsg`.
pub(crate) struct SuDeadTextsReply(pub super::dictionary_commit::DeadTextsReport);
impl Message for SuDeadTextsReply {
    fn type_tag() -> u64 { type_tag_hash(b"SuDeadTextsReply") }
    fn encode(&self) -> Vec<u8> {
        let r = &self.0;
        let mut out: Vec<u8> = [r.generation.map_or(0, |g| g + 1), r.texts_before, r.texts_after, r.bytes_before, r.bytes_after,
            r.reprieved, r.revived.len() as u64]
            .iter().flat_map(|v| v.to_le_bytes()).collect();
        for line in &r.revived {
            out.extend((line.len() as u64).to_le_bytes());
            out.extend(line.as_bytes());
        }
        out
    }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 56 { return Err("too short".into()); }
        let v = |i: usize| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
        let mut revived = Vec::new();
        let mut at = 56;
        for _ in 0..v(6) {
            let len = bytes.get(at..at + 8).ok_or("truncated revived")?;
            let len = u64::from_le_bytes(len.try_into().unwrap()) as usize;
            let text = bytes.get(at + 8..at + 8 + len).ok_or("truncated revived")?;
            revived.push(String::from_utf8(text.to_vec()).map_err(|e| e.to_string())?);
            at += 8 + len;
        }
        Ok(Self(super::dictionary_commit::DeadTextsReport {
            generation: v(0).checked_sub(1),
            texts_before: v(1), texts_after: v(2), bytes_before: v(3), bytes_after: v(4),
            reprieved: v(5), revived,
        }))
    }
}

pub(crate) struct SuStartMergeMsg;
impl Message for SuStartMergeMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuStartMergeMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Start several merges at once. The operations travel in `local` as a
/// `Vec<MergeOperation>`; the heavy work runs as scheduler tasks, and the actor
/// is notified through `SuMergesDoneMsg` when all of them have finished.
pub(crate) struct SuStartMergesMsg;
impl Message for SuStartMergesMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuStartMergesMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Compaction: pack the committed segments not already in a merge into
/// groups of at most `max_docs` documents and merge each group. Planned
/// inside the actor — it alone knows which segments a running merge holds,
/// so a plan made here cannot be refused. Answered when the batch is done.
pub(crate) struct SuCompactMsg {
    pub max_docs: u32,
}
impl Message for SuCompactMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuCompactMsg") }
    fn encode(&self) -> Vec<u8> { self.max_docs.to_le_bytes().to_vec() }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 { return Err("too short".into()); }
        Ok(Self { max_docs: u32::from_le_bytes(bytes[..4].try_into().unwrap()) })
    }
}

/// Internal: the merge tasks of one `SuStartMergesMsg` have all completed.
/// `local` carries `MergesDone`.
pub(crate) struct SuMergesDoneMsg;
impl Message for SuMergesDoneMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuMergesDoneMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Internal: the background fold of the shard dictionary swapped the live
/// dictionary; `meta.json` is to be rewritten so that the disk names the
/// generation instead of the segments' pairs (`dictionary_commit`).
pub(crate) struct SuDictionaryFoldedMsg;
impl Message for SuDictionaryFoldedMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuDictionaryFoldedMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// What a finished batch of merge tasks hands back to the actor.
pub(crate) struct MergesDone {
    /// One slot per operation, filled by its task. `None` = the task failed.
    pub results: Arc<std::sync::Mutex<Vec<Option<super::commit_dag::MergeResult>>>>,
    /// First task error, if any.
    pub errors: Vec<String>,
    pub reply: Option<crate::actor::envelope::ReplyPort>,
    /// Every segment the batch took, to release from `merging` whether its
    /// task succeeded or not.
    pub segment_ids: Vec<crate::index::SegmentId>,
}

pub(crate) struct SuKillMsg;
impl Message for SuKillMsg {
    fn type_tag() -> u64 { type_tag_hash(b"SuKillMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

// Reply messages
pub(crate) struct SuOkReply;
impl Message for SuOkReply {
    fn type_tag() -> u64 { type_tag_hash(b"SuOkReply") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

pub(crate) struct SuOpsReply {
    pub opstamp: crate::Opstamp,
}
impl Message for SuOpsReply {
    fn type_tag() -> u64 { type_tag_hash(b"SuOpsReply") }
    fn encode(&self) -> Vec<u8> { self.opstamp.to_le_bytes().to_vec() }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 8 { return Err("too short".into()); }
        Ok(Self { opstamp: u64::from_le_bytes(bytes[..8].try_into().unwrap()) })
    }
}

// ─── State ──────────────────────────────────────────────────────────────────

pub(crate) struct SegmentUpdaterState {
    shared: Arc<SegmentUpdaterShared>,
    /// Segments handed to an in-flight merge task. The merge policy must not
    /// see them again before `handle_merges_done` registers the result.
    merging: std::collections::HashSet<crate::index::SegmentId>,
}

impl SegmentUpdaterState {
    /// Execute a commit via DAG, then schedule merges asynchronously.
    ///
    /// The commit (prepare + save_metas) runs inline — it's fast.
    /// Merges are deferred to a background task via submit_task so the
    /// scheduler thread is freed immediately after commit.
    fn handle_commit(
        &mut self,
        opstamp: crate::Opstamp,
        payload: Option<String>,
        self_ref: Option<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>,
    ) -> crate::Result<crate::Opstamp> {
        let start = std::time::Instant::now();
        self.shared.event_bus.emit(IndexEvent::CommitStarted { opstamp });

        // A shard dictionary folds the new segments' texts into its next
        // generation first, so that the meta.json this commit writes names it.
        super::dictionary_commit::fold_new_texts(&self.shared, self_ref.clone())?;
        // Test door: what happens between the dictionary swapped in RAM with the new pairs and the meta.json naming them.
        crate::fail_point!("commit::after_fold_new_texts");

        // Phase 1: commit without merges (fast — just save_metas).
        let mut dag = super::commit_dag::build_commit_dag(
            self.shared.clone(),
            vec![], // no merges
            opstamp,
            payload.clone(),
            true,
        ).map_err(|e| crate::LucivyError::SystemError(format!("build DAG: {e}")))?;

        let dag_result = match luciole::execute_dag(&mut dag, None) {
            Ok(r) => Some(r),
            // Its meta.json written, the commit is done: what failed after is said, never answered as a failure, and
            // the commit goes on (24 December 2026, G1 bis).
            Err(e) if self.shared.committed_meta.load(std::sync::atomic::Ordering::Acquire) => {
                warn!("commit {opstamp}: meta.json written, a step after it failed: {e}");
                eprintln!("[segment_updater] commit {opstamp}: meta.json written, a step after it failed: {e}");
                None
            }
            Err(e) => return Err(crate::LucivyError::SystemError(format!("execute DAG: {e}"))),
        };

        if crate::diag::is_verbose() {
            if let Some(dag_result) = &dag_result {
                eprintln!("{}", dag_result.display_summary());
            }
        }

        // The meta.json is written: the commit is done (24 December 2026, review of `58a8de5`, G1). What follows —
        // the pairs it no longer names deleted, the merges of the policy — is said in the log when it fails, and never
        // makes the commit answer a failure: its documents are written.
        if let Err(e) = super::dictionary_commit::delete_consumed_pairs(&self.shared) {
            warn!("commit {opstamp}: meta.json written, the consumed pairs not deleted this time: {e}");
            eprintln!("[segment_updater] commit {opstamp}: meta.json written, the consumed pairs not deleted this time: {e}");
        }

        self.shared.event_bus.emit(IndexEvent::CommitCompleted {
            opstamp,
            duration: start.elapsed(),
        });

        if let Some(self_ref) = self_ref {
            if let Err(e) = self.policy_merges(opstamp, None, self_ref) {
                warn!("commit {opstamp}: meta.json written, the merges of the policy not started: {e}");
                eprintln!("[segment_updater] commit {opstamp}: meta.json written, the merges of the policy not started: {e}");
            }
        }

        Ok(opstamp)
    }

    /// Ask the merge policy and start what it proposes. Until 23 August 2026
    /// nothing consulted it: every merge came from an explicit start_merge(),
    /// and a writer left alone produced one segment per commit forever.
    /// Merges no longer block the actor (they are scheduler tasks, see
    /// handle_start_merges), so there is no reason left to defer them.
    /// Segments already in a running merge are skipped; the policy's caps
    /// keep segments from growing past what the v3 encoding can address.
    /// Called after each commit and after each finished batch (cascade).
    /// Returns true when a batch was started.
    fn policy_merges(
        &mut self,
        opstamp: crate::Opstamp,
        payload: Option<String>,
        self_ref: crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>,
    ) -> crate::Result<bool> {
        let policy = self.shared.merge_policy.read().unwrap().clone();
        let metas: Vec<crate::index::SegmentMeta> = self.shared.segment_manager
            .committed_segment_metas()
            .into_iter()
            .filter(|m| !self.merging.contains(&m.id()))
            .collect();
        let ops: Vec<MergeOperation> = policy
            .compute_merge_candidates(&metas)
            .into_iter()
            .filter(|c| c.0.len() > 1)
            .map(|c| MergeOperation::new(opstamp, c.0))
            .collect();
        if ops.is_empty() {
            return Ok(false);
        }
        if crate::diag::is_verbose() {
            eprintln!("[segment_updater] policy: {} merge(s) at opstamp {opstamp}: {:?}",
                ops.len(), ops.iter().map(|o| o.segment_ids().len()).collect::<Vec<_>>());
        }
        let _ = payload;
        self.handle_start_merges(ops, None, self_ref)?;
        Ok(true)
    }

    /// Prepare several merges inline, then run each one as a scheduler task.
    ///
    /// The commit DAG has always had one `merge_i` node per operation, fanned
    /// out from `prepare` — but `execute_dag` runs every level inline when it
    /// is called from an actor, which is exactly where this DAG runs. So the
    /// fan-out was parallel on paper and sequential in practice: twenty merges
    /// of ~700ms cost fourteen seconds, on a machine with twenty-four cores.
    ///
    /// What must stay inside the actor is the bookkeeping: purging, committing
    /// the segment manager, marking segments as merging, and later registering
    /// the results. What does not is the merge itself — reading source segments
    /// and writing a new one — which touches nothing but `shared.index`. That
    /// part goes to the scheduler as one task per operation, and the actor is
    /// told through `SuMergesDoneMsg` when all are done. It never waits.
    fn handle_start_merges(
        &mut self,
        merge_ops: Vec<MergeOperation>,
        reply: Option<crate::actor::envelope::ReplyPort>,
        self_ref: crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>,
    ) -> crate::Result<()> {
        let meta = self.shared.load_meta();
        let opstamp = meta.opstamp;

        let batch_ids: Vec<crate::index::SegmentId> = merge_ops.iter()
            .flat_map(|op| op.segment_ids().iter().copied()).collect();

        // Prepare, exactly as PrepareNode does. A failure here (a segment
        // already in a running merge, typically a caller's explicit merge
        // racing the policy's) must still answer the waiter: an unanswered
        // request is a panic on its side ("actor died without replying").
        let prepare = |this: &mut Self| -> crate::Result<Vec<(MergeOperation, Vec<SegmentEntry>)>> {
            this.refuse_merges_after_a_refused_commit()?;
            this.refuse_if_merging(&batch_ids)?;
            // Validate every operation before marking anything: a plan made
            // a moment ago can name a segment a cascade has merged away, and
            // marking the earlier operations' segments before that failure
            // left them "in merge" forever (no batch would ever release them).
            let mut prepared: Vec<(MergeOperation, Vec<SegmentEntry>)> = Vec::new();
            for op in &merge_ops {
                // Not a commit (`merge_entries_outside_commit`).
                let entries = super::commit_dag::merge_entries_outside_commit(&this.shared, op, opstamp)?;
                prepared.push((MergeOperation::new(op.target_opstamp(), op.segment_ids().to_vec()), entries));
            }
            for op in &merge_ops {
                this.merging.extend(op.segment_ids().iter().copied());
                this.shared.event_bus.emit(IndexEvent::MergeStarted {
                    segment_ids: op.segment_ids().to_vec(),
                    target_opstamp: op.target_opstamp(),
                });
            }
            Ok(prepared)
        };
        let prepared = match prepare(self) {
            Ok(p) => p,
            Err(e) => {
                if let Some(r) = reply {
                    r.send_err(crate::LucivyError::SystemError(format!("start_merges: {e}")));
                }
                return Err(e);
            }
        };

        let results: Arc<std::sync::Mutex<Vec<Option<super::commit_dag::MergeResult>>>> =
            Arc::new(std::sync::Mutex::new((0..prepared.len()).map(|_| None).collect()));

        let scheduler = crate::actor::scheduler::global_scheduler();
        let mut rxs = Vec::with_capacity(prepared.len());
        for (i, (op, entries)) in prepared.into_iter().enumerate() {
            let shared = self.shared.clone();
            let slot = results.clone();
            rxs.push(scheduler.submit_task(crate::actor::Priority::High, move || {
                // One slot per merge (see merge_permits): waiting runs other work.
                let verbose = std::env::var("LUCIVY_VERBOSE").is_ok();
                let sources = entries.len();
                let t_wait = std::time::Instant::now();
                let _permit = super::merge_permits::acquire();
                let waited = t_wait.elapsed();
                let t_run = std::time::Instant::now();
                let result = super::commit_dag::run_merge(&shared, op, entries);
                // Test door: what happens between a merge of the policy written and its registration by the updater.
                crate::fail_point!("merge_task::after_run");
                if verbose {
                    eprintln!("[merge] {sources} segments: waited {:.0} ms for a slot, ran {:.0} ms ({} merges active)",
                        waited.as_secs_f64() * 1e3, t_run.elapsed().as_secs_f64() * 1e3,
                        super::merge_permits::active());
                }
                match result {
                    Ok(r) => {
                        slot.lock().unwrap()[i] = Some(r);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }));
        }

        // One batch more; `handle_merges_done` counts it down, once, whatever happens.
        self.shared.pending_merge_tasks.fetch_add(1, std::sync::atomic::Ordering::AcqRel);

        let payload = meta.payload.clone();
        crate::actor::reply::collect_replies_to(
            rxs,
            &self_ref,
            "start_merges",
            move |task_results: Vec<Result<(), String>>| {
                let errors: Vec<String> = task_results.into_iter()
                    .filter_map(|r| r.err()).collect();
                let local: Box<dyn std::any::Any + Send> =
                    Box::new((MergesDone { results, errors, reply, segment_ids: batch_ids.clone() }, opstamp, payload));
                crate::actor::envelope::Envelope {
                    type_tag: SuMergesDoneMsg::type_tag(),
                    payload: SuMergesDoneMsg.encode(),
                    reply: None,
                    local: Some(local),
                }
            },
        );
        Ok(())
    }

    /// Register finished merges: end_merge per result, save metas, GC. This is
    /// FinalizeNode + SaveMetasNode + GCNode, run inline — all bookkeeping.
    fn handle_merges_done(
        &mut self,
        done: MergesDone,
        opstamp: crate::Opstamp,
        payload: Option<String>,
        self_ref: Option<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>,
    ) -> crate::Result<()> {
        for id in &done.segment_ids { self.merging.remove(id); }
        // `pending_merge_tasks` counts the batches running: drain_merges() waits
        // for zero, and a reader that persists or queries between two batches
        // would see half-written files.
        let r = self.merges_done_inner(done, opstamp, payload.clone());
        // A cascade counts its own batch up before this one is counted down: the count never touches zero between
        // two batches of the same cascade.
        let cascade = match (&r, self_ref) {
            (Ok(()), Some(self_ref)) => self.policy_merges(opstamp, payload, self_ref).map(|_| ()),
            _ => Ok(()),
        };
        self.shared.pending_merge_tasks.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        // Test door: a batch of policy merges is registered (and its meta.json written, or not); it only signals.
        crate::fail_point!("merges_done::after");
        r?;
        cascade
    }

    fn merges_done_inner(
        &mut self,
        done: MergesDone,
        opstamp: crate::Opstamp,
        payload: Option<String>,
    ) -> crate::Result<()> {

        let results: Vec<Option<super::commit_dag::MergeResult>> =
            std::mem::take(&mut *done.results.lock().unwrap());

        let mut first_err: Option<String> = done.errors.first().cloned();
        for result in results.into_iter().flatten() {
            if let Err(e) = super::commit_dag::register_merge_result(&self.shared, result) {
                first_err.get_or_insert(e);
            }
        }
        if let Some(e) = first_err {
            return Err(crate::LucivyError::SystemError(format!("merge: {e}")));
        }

        // The meta of now, not the one of the commit that started these merges: a commit that came in between
        // (lucivy 4.4, a tagged commit) wrote its own opstamp and payload, and rewriting the older ones lost its
        // generation. Like the dictionary fold and compaction, which already read the current meta.
        let _ = (opstamp, payload);
        let current = self.shared.load_meta();
        // Not written (a refused commit): no collection either, and the merges are not a success — a compaction or
        // an explicit merge that waits for them is told so.
        if !self.shared.save_metas(current.opstamp, current.payload.clone())? {
            if self.shared.commit_refused.load(std::sync::atomic::Ordering::Acquire) {
                return Err(crate::LucivyError::SystemError(
                    "merge: meta.json not written, the last commit failed: roll back or commit first".into()));
            }
            return Ok(());
        }
        let _ = garbage_collect_files(&self.shared)?;
        Ok(())
    }

    /// Execute an explicit merge via DAG.
    /// Two merges over one segment corrupt the index: both read it, both
    /// register a replacement, and the second registration drops documents
    /// (measured: 400 → 269 on `v3_merge_preserves_results` the day the
    /// policy was wired to commit). Explicit merges that overlap a running
    /// one are refused, not queued — the caller can retry after
    /// `wait_merging_threads`, or set `NoMergePolicy` to drive merges itself.
    /// An explicit merge or a compaction after a refused commit (24 December 2026): its `meta.json` could not be
    /// written (`commit_refused`), and answering success would hide it. Refused before any work, saying why.
    fn refuse_merges_after_a_refused_commit(&self) -> crate::Result<()> {
        if self.shared.commit_refused.load(std::sync::atomic::Ordering::Acquire) {
            return Err(crate::LucivyError::SystemError(
                "merge refused: the last commit failed and its meta.json was not written: roll back or commit first".into()));
        }
        Ok(())
    }

    fn refuse_if_merging(&self, ids: &[crate::index::SegmentId]) -> crate::Result<()> {
        if let Some(id) = ids.iter().find(|id| self.merging.contains(id)) {
            return Err(crate::LucivyError::InvalidArgument(format!(
                "segment {} is being merged by a running merge", id.short_uuid_string())));
        }
        Ok(())
    }

    fn handle_merge(
        &mut self,
        merge_operation: MergeOperation,
    ) -> crate::Result<()> {
        self.refuse_merges_after_a_refused_commit()?;
        self.refuse_if_merging(merge_operation.segment_ids())?;
        let meta = self.shared.load_meta();

        let mut dag = super::commit_dag::build_commit_dag(
            self.shared.clone(),
            vec![merge_operation],
            meta.opstamp,
            meta.payload.clone(),
            false, // an explicit merge is not a commit
        ).map_err(|e| crate::LucivyError::SystemError(format!("build merge DAG: {e}")))?;

        let dag_result = luciole::execute_dag(&mut dag, None)
            .map_err(|e| crate::LucivyError::SystemError(format!("execute merge DAG: {e}")))?;

        if crate::diag::is_verbose() {
            eprintln!("{}", dag_result.display_summary());
        }

        Ok(())
    }

    fn handle_garbage_collect(&self) -> crate::Result<GarbageCollectionResult> {
        garbage_collect_files(&self.shared)
    }

    /// `SuCompactDictionaryMsg`: the ids every committed segment's `.gmap`
    /// cites, per field, then the dictionary rewritten over them and
    /// `meta.json` with it.
    fn handle_compact_dictionary(&mut self) -> crate::Result<super::dictionary_commit::DeadTextsReport> {
        use crate::suffix_fst::dictionary::DICTIONARY_SFX_VERSION;
        let index = self.shared.index.clone();
        if index.settings().sfx_version != DICTIONARY_SFX_VERSION || index.sfx_dictionary().is_none() {
            return Ok(Default::default());
        }
        let refuse = |why: String| Err(crate::LucivyError::SystemError(format!("dictionary compaction refused: {why}")));
        if !self.merging.is_empty() {
            return refuse(format!("{} segment(s) in a running merge", self.merging.len()));
        }
        let committed = self.shared.segment_manager.committed_segment_metas();
        let all = self.shared.segment_manager.segment_entries().len();
        if all != committed.len() {
            return refuse(format!("{} uncommitted segment(s)", all - committed.len()));
        }
        let fold = index.dictionary_fold().clone();
        if !fold.begin() {
            return refuse("a dictionary fold is running".into());
        }
        // Released whatever happens; this compaction writes its meta.json itself.
        let slot = crate::suffix_fst::dictionary_fold::FoldSlot::claimed(fold.clone());
        let result = (|| -> crate::Result<super::dictionary_commit::DeadTextsReport> {
            let mut live: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
            // Which segment cites what, to name the segment of a text revived from the reprieve.
            let mut cited: Vec<(String, u32, Vec<u32>)> = Vec::new();
            for meta in committed {
                // Test door: a compaction that does not see the committed segments (the lost words of
                // 19 November 2026 came from a segment outside this view).
                #[cfg(feature = "failpoints")]
                if fail::eval("compact_dictionary::hide_segments", |_| ()).is_some() {
                    continue;
                }
                let uuid = meta.id().uuid_string();
                let reader = crate::SegmentReader::open(&index.segment(meta))?;
                let fields: Vec<crate::schema::Field> = reader.sfx_fields().collect();
                for field in fields {
                    let Some(file) = reader.sfx_index_file("gmap", field) else { continue };
                    let bytes = file.read_bytes()?;
                    let gmap = crate::suffix_fst::gmap::GmapReader::open(bytes.as_slice()).ok_or_else(||
                        crate::LucivyError::SystemError(format!("field {}: unreadable .gmap", field.field_id())))?;
                    live.entry(field.field_id()).or_default().extend(gmap.iter());
                    let mut ids: Vec<u32> = gmap.iter().collect();
                    ids.sort_unstable();
                    cited.push((uuid.clone(), field.field_id(), ids));
                }
            }
            for ids in live.values_mut() {
                ids.sort_unstable();
                ids.dedup();
            }
            let mut report = super::dictionary_commit::compact_dead_texts(&index, &live)?;
            for line in report.revived.iter_mut() {
                let mut words = line.split_whitespace().filter_map(|w| w.parse::<u32>().ok());
                let (Some(field), Some(id)) = (words.next(), words.next()) else { continue };
                let segments: Vec<&str> = cited.iter()
                    .filter(|(_, f, ids)| *f == field && ids.binary_search(&id).is_ok())
                    .map(|(uuid, _, _)| uuid.as_str())
                    .collect();
                line.push_str(&format!(", segment {}", segments.join(", segment ")));
                eprintln!("[dictionary] compaction: a text in reprieve is cited again — {line}: the previous compaction did not see this segment");
            }
            if report.generation.is_some() {
                let meta = self.shared.load_meta();
                if !self.shared.save_metas(meta.opstamp, meta.payload.clone())? {
                    return Err(crate::LucivyError::SystemError(
                        "dictionary compaction: meta.json not written, the last commit failed: roll back or commit first".into()));
                }
                super::dictionary_commit::delete_consumed_pairs(&self.shared)?;
                garbage_collect_files(&self.shared)?;
            }
            Ok(report)
        })();
        drop(slot);
        result
    }

}

// ─── Actor creation ─────────────────────────────────────────────────────────

pub(crate) fn create_segment_updater_actor(
    shared: Arc<SegmentUpdaterShared>,
) -> GenericActor {
    let mut actor = GenericActor::new("segment_updater");

    let su_state = SegmentUpdaterState { shared, merging: Default::default() };
    actor.state_mut().insert::<SegmentUpdaterState>(su_state);

    // AddSegment: SegmentEntry in local
    actor.register(TypedHandler::<SuAddSegmentMsg, _>::new(
        |state, _msg, _reply, local, _ctx| {
            let entry = local.and_then(|l| l.downcast::<SegmentEntry>().ok()).map(|e| *e);
            if let Some(entry) = entry {
                let su = state.get_mut::<SegmentUpdaterState>().unwrap();
                su.shared.segment_manager.add_segment(entry);
            }
            ActorStatus::Continue
        },
    ));

    // Commit — inline (cooperative wait inside handler is OK here:
    // downstream actors use Suspend, so no deadlock risk. Will be
    // migrated to submit_task once actor lifecycle management is in place).
    actor.register(TypedHandler::<SuCommitMsg, _>::new(
        |state, msg, reply, _local, _ctx| {
            let self_ref = state
                .get::<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>()
                .cloned();
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            su.shared.committed_meta.store(false, std::sync::atomic::Ordering::Release);
            su.shared.in_commit.store(true, std::sync::atomic::Ordering::Release);
            let result = su.handle_commit(msg.opstamp, msg.payload, self_ref);
            su.shared.in_commit.store(false, std::sync::atomic::Ordering::Release);
            // Refused only when its meta.json was not written: save_metas lowers the flag as it writes (G1).
            if result.is_err() && !su.shared.committed_meta.load(std::sync::atomic::Ordering::Acquire) {
                su.shared.commit_refused.store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(reply) = reply {
                match result {
                    Ok(opstamp) => reply.send(SuOpsReply { opstamp }),
                    Err(e) => reply.send_err(e),
                }
            }
            ActorStatus::Continue
        },
    ));

    // CompactDictionary
    actor.register(TypedHandler::<SuCompactDictionaryMsg, _>::new(
        |state, _msg, reply, _local, _ctx| {
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            let result = su.handle_compact_dictionary();
            if let Some(reply) = reply {
                match result {
                    Ok(report) => reply.send(SuDeadTextsReply(report)),
                    Err(e) => reply.send_err(e),
                }
            }
            ActorStatus::Continue
        },
    ));

    // GarbageCollect
    actor.register(TypedHandler::<SuGarbageCollectMsg, _>::new(
        |state, _msg, reply, _local, _ctx| {
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            let result = su.handle_garbage_collect();
            if let Some(reply) = reply {
                match result {
                    Ok(_gc) => reply.send(SuOkReply),
                    Err(e) => reply.send_err(e),
                }
            }
            ActorStatus::Continue
        },
    ));

    // StartMerge: MergeOperation in local — executes merge DAG inline
    actor.register(TypedHandler::<SuStartMergeMsg, _>::new(
        |state, _msg, reply, local, _ctx| {
            let merge_op = local.and_then(|l| l.downcast::<MergeOperation>().ok()).map(|m| *m);
            if let (Some(merge_op), Some(reply)) = (merge_op, reply) {
                let su = state.get_mut::<SegmentUpdaterState>().unwrap();
                match su.handle_merge(merge_op) {
                    Ok(()) => reply.send(SuOkReply),
                    Err(e) => reply.send_err(e),
                }
            }
            ActorStatus::Continue
        },
    ));

    // StartMerges: Vec<MergeOperation> in local — prepares inline, runs the
    // merges as tasks, replies from the SuMergesDoneMsg handler.
    actor.register(TypedHandler::<SuCompactMsg, _>::new(
        |state, msg, reply, _local, _ctx| {
            let self_ref = state
                .get::<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>()
                .unwrap().clone();
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            let max_docs = msg.max_docs as usize;
            let mut metas: Vec<crate::index::SegmentMeta> = su.shared.segment_manager
                .committed_segment_metas()
                .into_iter()
                .filter(|m| m.num_docs() > 0 && !su.merging.contains(&m.id()))
                .collect();
            metas.sort_by_key(|m| m.num_docs());
            let mut groups: Vec<Vec<crate::index::SegmentId>> = Vec::new();
            let mut current: Vec<crate::index::SegmentId> = Vec::new();
            let mut current_docs = 0usize;
            for m in &metas {
                let n = m.num_docs() as usize;
                if !current.is_empty() && current_docs + n > max_docs {
                    groups.push(std::mem::take(&mut current));
                    current_docs = 0;
                }
                current.push(m.id());
                current_docs += n;
            }
            if !current.is_empty() { groups.push(current); }
            let opstamp = su.shared.load_meta().opstamp;
            // A group of one segment is rewritten when it carries deleted
            // documents: the merge is what purges them, and what drops the
            // ids they alone held (`sfx_dag_v3::live_ids_of`). Until 14
            // November 2026 a shard compacted down to one segment kept its
            // deletions for ever.
            let with_deletes: std::collections::HashSet<crate::index::SegmentId> = metas.iter()
                .filter(|m| m.has_deletes()).map(|m| m.id()).collect();
            let ops: Vec<MergeOperation> = groups.into_iter()
                .filter(|g| g.len() >= 2 || g.iter().any(|id| with_deletes.contains(id)))
                .map(|g| MergeOperation::new(opstamp, g))
                .collect();
            if ops.is_empty() {
                if let Some(r) = reply { r.send(SuOkReply); }
                return ActorStatus::Continue;
            }
            if crate::diag::is_verbose() {
                eprintln!("[segment_updater] compact({max_docs}): {} merge(s): {:?}",
                    ops.len(), ops.iter().map(|o| o.segment_ids().len()).collect::<Vec<_>>());
            }
            if let Err(e) = su.handle_start_merges(ops, reply, self_ref) {
                eprintln!("[segment_updater] compact failed: {e}");
            }
            ActorStatus::Continue
        },
    ));

    actor.register(TypedHandler::<SuStartMergesMsg, _>::new(
        |state, _msg, reply, local, _ctx| {
            let ops = local.and_then(|l| l.downcast::<Vec<MergeOperation>>().ok()).map(|m| *m);
            let Some(ops) = ops else { return ActorStatus::Continue };
            let self_ref = state
                .get::<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>()
                .unwrap().clone();
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            if let Err(e) = su.handle_start_merges(ops, reply, self_ref) {
                // `reply` moved into the call; on a prepare failure it was
                // consumed there and nothing answers. Keep the failure loud.
                eprintln!("[segment_updater] start_merges failed: {e}");
            }
            ActorStatus::Continue
        },
    ));

    actor.register(TypedHandler::<SuMergesDoneMsg, _>::new(
        |state, _msg, _reply, local, _ctx| {
            let Some(local) = local else { return ActorStatus::Continue };
            let Ok(boxed) = local.downcast::<(MergesDone, crate::Opstamp, Option<String>)>()
            else { return ActorStatus::Continue };
            let (mut done, opstamp, payload) = *boxed;
            let reply = done.reply.take();
            let self_ref = state
                .get::<crate::actor::mailbox::ActorRef<crate::actor::envelope::Envelope>>()
                .cloned();
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            match su.handle_merges_done(done, opstamp, payload, self_ref) {
                Ok(()) => { if let Some(r) = reply { r.send(SuOkReply); } }
                Err(e) => { if let Some(r) = reply { r.send_err(e); } }
            }
            ActorStatus::Continue
        },
    ));

    actor.register(TypedHandler::<SuDictionaryFoldedMsg, _>::new(
        |state, _msg, _reply, _local, _ctx| {
            let su = state.get_mut::<SegmentUpdaterState>().unwrap();
            let meta = su.shared.load_meta();
            // After a failed commit, save_metas writes nothing here (`commit_refused`): the fold's generation waits
            // for the next commit's meta.json, and nothing is cleaned up — no pair deleted, no file collected.
            let r = su.shared.save_metas(meta.opstamp, meta.payload.clone())
                .and_then(|wrote| if wrote {
                    super::dictionary_commit::delete_consumed_pairs(&su.shared)
                        .and_then(|()| garbage_collect_files(&su.shared).map(|_| ()))
                } else { Ok(()) });
            if let Err(e) = r {
                eprintln!("[segment_updater] persisting the folded dictionary failed: {e}");
            }
            su.shared.index.dictionary_fold().persisted();
            ActorStatus::Continue
        },
    ));

    // Kill
    actor.register(TypedHandler::<SuKillMsg, _>::new(
        |_state, _msg, _reply, _local, _ctx| {
            ActorStatus::Stop
        },
    ));

    actor
}
