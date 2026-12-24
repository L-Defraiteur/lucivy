//! IndexerActor — document indexation via GenericActor.
//!
//! Each IndexerActor receives batches of documents via its mailbox,
//! accumulates them in a segment, and finalizes on Flush or when
//! the memory budget is reached.
//!
//! **Background finalize**: when the memory budget is reached, the segment
//! finalize (SfxCollector.build + remap_and_write) runs in a background
//! FinalizerActor while the IndexerActor immediately starts a new segment.
//! This pipelines the expensive finalize with the next batch of documents.

use std::sync::Arc;

use crate::actor::envelope::{type_tag_hash, Envelope, Message};
use crate::actor::generic_actor::GenericActor;
use crate::actor::handler::TypedHandler;
use crate::actor::mailbox::ActorRef;
use crate::actor::reply::ReplyReceiver;
use crate::actor::scheduler::{global_scheduler, ActorActivity};
use crate::actor::{ActorStatus, Priority};
use crate::index::{Index, Segment};
use crate::indexer::delete_queue::DeleteCursor;
use crate::indexer::index_writer::{finalize_segment, MARGIN_IN_BYTES};

/// How much a segment's SFX collectors may hold before the segment is cut:
/// `LUCIVY_SFX_HEAP`, 128 MB on wasm32 and 1 GB elsewhere.
///
/// This bounds what the FST builder will be asked to allocate when the segment
/// is written — measured at roughly 0.8 MB per kernel document, so 128 MB is
/// about 160 documents, the size the browser was indexing at when it last
/// worked (117 segments for 15 440 documents). Native takes a larger budget
/// because it has the address space and larger segments merge less.
fn sfx_budget() -> usize {
    static BUDGET: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| {
        let explicit_total: Option<usize> = std::env::var("LUCIVY_SFX_HEAP")
            .ok()
            .and_then(|v| v.parse().ok());
        // Divided among the writer threads, the way the postings budget already
        // is: each indexer holds its own collectors and its own segment, so a
        // per-thread budget would multiply the real peak by the thread count —
        // which is exactly how the address space was exhausted before. The
        // total is what must stay bounded.
        // The thread count mirrors `create_writer` in lucivy_core: the
        // variable when set, one on wasm32, and the engine's default of
        // `min(available_parallelism, MAX_NUM_THREAD)` elsewhere.
        let threads = std::env::var("LUCIVY_WRITER_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                if cfg!(target_arch = "wasm32") {
                    1
                } else {
                    std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(1)
                        .min(crate::indexer::index_writer::MAX_NUM_THREAD)
                }
            })
            .max(1);
        // 128 MB per thread natively (1 GB over the 8 threads of before 13
        // September 2026; the per-thread share is what shapes a segment, so
        // it stays as the thread count grows), 128 MB in all in the browser.
        let total = explicit_total.unwrap_or(if cfg!(target_arch = "wasm32") { 128 << 20 } else { (128 << 20) * threads });
        (total / threads).max(8 << 20)
    })
}

/// Documents accepted by an API call and not yet consumed by an indexer.
static DOCS_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many documents may be queued between the API and the indexers:
/// `LUCIVY_MAX_INFLIGHT_DOCS`, 512 on wasm32 and 50 000 elsewhere.
///
/// Two bounds together hold the indexing peak by construction. A segment
/// build takes a permit before it starts (`merge_permits::acquire_build`,
/// `LUCIVY_MAX_PENDING_FINALIZE`) — but an indexer cannot refuse the
/// documents already in its mailbox, and an API that returns as soon as a
/// document is queued lets a caller queue thousands before the first
/// segment is even cut, each one a collector waiting for a build. This is
/// the second bound: the caller's thread waits while the queue is full.
///
/// The first attempt put a blocking wait inside the indexer's handler, which
/// luciole forbids — a handler that blocks holds a scheduler thread the
/// build it waits for may need — and it panicked the first time indexing was
/// fast enough to reach it (mimalloc, 8 threads).
pub fn max_inflight_docs() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LUCIVY_MAX_INFLIGHT_DOCS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(if cfg!(target_arch = "wasm32") { 512 } else { 50_000 })
            .max(1)
    })
}

/// Documents queued between the API and the indexers.
pub fn docs_in_flight() -> usize {
    DOCS_IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire)
}

/// Back-pressure for whoever feeds documents: block **the calling thread**
/// until the queue has room for `n` more, then count them. Never call this
/// from an actor handler. Bounded to ten seconds so an indexer that died
/// with documents in its mailbox cannot hang the caller forever — the
/// error surfaces at the next commit.
pub fn wait_docs_capacity(n: usize) {
    let max = max_inflight_docs();
    if docs_in_flight() + n > max {
        debug_assert!(!crate::actor::scheduler::in_actor_handler(),
            "wait_docs_capacity called inside an actor handler");
        let t0 = std::time::Instant::now();
        while docs_in_flight() + n > max && t0.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    DOCS_IN_FLIGHT.fetch_add(n, std::sync::atomic::Ordering::AcqRel);
}
use crate::indexer::index_writer_status::IndexWriterBomb;
use crate::indexer::segment_updater::SegmentUpdater;
use crate::indexer::{AddBatch, SegmentWriter};
use crate::schema::document::Document;

// ─── Messages ───────────────────────────────────────────────────────────────

/// Batch of documents to index. The AddBatch<D> is in Envelope.local.
pub(crate) struct IndexerDocsMsg;

impl Message for IndexerDocsMsg {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerDocsMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Flush the current segment and reply when done.
pub(crate) struct IndexerFlushMsg;

impl Message for IndexerFlushMsg {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerFlushMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Reply: Ok(()) or error string.
pub(crate) struct IndexerFlushReply;

impl Message for IndexerFlushReply {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerFlushReply") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Internal: finalize task completed during flush — now send the flush reply.
/// The Result<Vec<u8>, Vec<u8>> from the task is in Envelope.local.
struct IndexerFinalizeCompleteMsg;

impl Message for IndexerFinalizeCompleteMsg {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerFinalizeCompleteMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Drain: reply immediately, proving all prior messages were processed (FIFO).
pub(crate) struct IndexerDrainMsg;

impl Message for IndexerDrainMsg {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerDrainMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Drain reply.
pub(crate) struct IndexerDrainReply;

impl Message for IndexerDrainReply {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerDrainReply") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Shutdown the actor cleanly.
pub(crate) struct IndexerShutdownMsg;

impl Message for IndexerShutdownMsg {
    fn type_tag() -> u64 { type_tag_hash(b"IndexerShutdownMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_: &[u8]) -> Result<Self, String> { Ok(Self) }
}


// ─── State ──────────────────────────────────────────────────────────────────

/// Segment currently being written.
struct SegmentInProgress {
    segment: Segment,
    writer: SegmentWriter,
}

/// Maximum documents processed before the indexer yields the scheduler thread.
/// Prevents starvation: drain, flush, finalize tasks can run between chunks.
const YIELD_EVERY_N_DOCS: usize = 64;

/// All state for the indexer, wrapped in a single struct to avoid
/// TypeId collisions in ActorState.
struct IndexerState<D: Document> {
    segment_updater: SegmentUpdater,
    index: Index,
    mem_budget: usize,
    delete_cursor: DeleteCursor,
    bomb: Option<IndexWriterBomb<D>>,
    current: Option<SegmentInProgress>,
    pending_error: Option<crate::LucivyError>,
    /// Pending background finalize (at most one).
    /// Ok(bytes) = success, Err(bytes) = serialized LucivyError.
    /// Segments handed to the scheduler and not yet accounted for.
    ///
    /// This was a single slot: a second finalize submitted before the first was
    /// polled dropped the first receiver, so the drain that a commit waits on
    /// only ever waited for the last segment. It went unnoticed while a segment
    /// held every document of a commit batch — there was never a second one to
    /// lose. With segments cut by memory again, 2 000 documents came back as
    /// 1 551. All of them are kept now.
    pending_finalize: Vec<ReplyReceiver<Result<Vec<u8>, Vec<u8>>>>,
    /// Documents processed since last yield. Reset on Yield.
    docs_since_yield: usize,
    /// Activity tracker — visible in scheduler dumps for diagnostics.
    /// Lazily captured from ActorContext on first handler call.
    activity: Option<Arc<ActorActivity>>,
}

impl<D: Document> IndexerState<D> {
    /// Capture the activity tracker from ActorContext (lazy init).
    fn bind_activity(&mut self, ctx: &crate::actor::scheduler::ActorContext) {
        if self.activity.is_none() {
            self.activity = Some(ctx.activity());
        }
    }

    /// Update the activity label visible in scheduler dumps.
    /// Note: use `set_activity_on` for contexts where &self borrows conflict
    /// (e.g. inside loops that hold &mut self.current).
    fn set_activity(&self, label: impl Into<String>) {
        if let Some(ref activity) = self.activity {
            activity.set(label);
        }
    }

    /// Process a batch of documents. When memory budget is reached,
    /// submit the finalize as a task (runs on a pool thread, NOT in a
    /// handler). The handler returns immediately — thread freed.
    ///
    /// Returns true if a finalize was dispatched (caller should Yield).
    fn handle_docs(&mut self, batch: AddBatch<D>) -> bool {
        if batch.is_empty() || self.pending_error.is_some() {
            return false;
        }

        let batch_len = batch.len();
        // These documents are no longer queued (see `wait_docs_capacity`).
        // `fetch_update` is deprecated for `try_update` since Rust 1.99, which
        // `rust-version` 1.85 does not have: kept, the lint allowed here.
        #[allow(deprecated)]
        let _ = DOCS_IN_FLIGHT.fetch_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |n| Some(n.saturating_sub(batch_len)),
        );
        self.set_activity(format!("poll_finalize batch={batch_len}"));

        // Poll previous background finalize (non-blocking).
        self.poll_pending_finalize();

        let current = match &mut self.current {
            Some(c) => c,
            None => {
                self.set_activity(format!("skip_to batch={batch_len}"));
                self.delete_cursor.skip_to(batch[0].opstamp);
                self.set_activity(format!("new_segment batch={batch_len}"));
                let segment = self.index.new_segment();
                self.set_activity(format!("segment_writer_init batch={batch_len}"));
                let mut writer = match SegmentWriter::for_segment(self.mem_budget, segment.clone()) {
                    Ok(w) => w,
                    Err(e) => {
                        self.set_error(e);
                        return false;
                    }
                };
                // Wire activity reporter so add_document steps are visible in dumps.
                if let Some(ref activity) = self.activity {
                    let a = activity.clone();
                    writer.set_activity_reporter(move |step| {
                        a.set(step);
                    });
                }
                self.current = Some(SegmentInProgress { segment, writer });
                self.current.as_mut().unwrap()
            }
        };

        // Grab a reference to the activity tracker outside the mutable borrow scope.
        // This avoids borrow conflicts with &mut self.current held via `current`.
        let activity = self.activity.clone();
        for (i, doc) in batch.into_iter().enumerate() {
            if i % 16 == 0 {
                if let Some(ref a) = activity { a.set(format!("add_doc {i}/{batch_len}")); }
            }
            if let Err(e) = current.writer.add_document(doc) {
                self.current.take();
                self.set_error(e);
                return false;
            }
        }

        // Two budgets, because a v3 segment has two costs that do not scale
        // together: the postings hash table (`mem_budget`) and what the SFX
        // collectors hold, which is what the FST builder will consume when the
        // segment is written. Only the first was ever checked.
        if current.writer.mem_usage() >= self.mem_budget - MARGIN_IN_BYTES
            || current.writer.sfx_mem_usage() >= sfx_budget()
        {
            if let Some(ref a) = activity { a.set("finalize_submit"); }
            info!(
                "Buffer limit reached, flushing segment with maxdoc={}.",
                current.writer.max_doc()
            );
            self.submit_finalize_task();
            self.docs_since_yield = 0;
            return true; // Yield to free the scheduler thread.
        }

        // Yield periodically to prevent starvation. Without this, the indexer
        // can hold a scheduler thread for thousands of add_document calls,
        // blocking drain/flush/finalize tasks from running.
        self.docs_since_yield += 1;
        if self.docs_since_yield >= YIELD_EVERY_N_DOCS {
            self.docs_since_yield = 0;
            self.set_activity("yield");
            return true; // Yield — scheduler can dispatch other work.
        }
        false
    }

    /// Flush: submit current segment for background finalize.
    ///
    /// Returns the list of pending finalize receivers (0, 1, or 2).
    /// The caller is responsible for waiting on these — NOT this function.
    /// No blocking wait in the handler.
    fn handle_flush(&mut self) -> crate::Result<Vec<ReplyReceiver<Result<Vec<u8>, Vec<u8>>>>> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        // Everything still in flight, plus the segment being written: a
        // commit that waits on fewer than all of them publishes an index
        // missing the documents of the segments it did not wait for.
        let mut rxs = std::mem::take(&mut self.pending_finalize);
        self.submit_finalize_task();
        rxs.append(&mut self.pending_finalize);
        Ok(rxs)
    }

    fn handle_shutdown(&mut self) {
        self.submit_finalize_task();
        let _ = self.wait_pending_finalize();
        if let Some(bomb) = self.bomb.take() {
            bomb.defuse();
        }
    }

    fn set_error(&mut self, err: crate::LucivyError) {
        self.pending_error = Some(err);
        drop(self.bomb.take());
    }

    /// Submit the current segment for finalization on a pool thread.
    ///
    /// The heavy work (SfxCollector.build, remap_and_write, segment_updater
    /// schedule_add_segment) runs on a task thread — NOT in an actor handler.
    /// The handler returns immediately.
    fn submit_finalize_task(&mut self) {
        let current = match self.current.take() {
            Some(c) => c,
            None => return,
        };
        if !self.segment_updater.is_alive() {
            return;
        }

        let segment = current.segment;
        let writer = current.writer;
        let mut delete_cursor = self.delete_cursor.clone();
        let segment_updater = self.segment_updater.clone();

        let scheduler = global_scheduler();
        let rx = scheduler.submit_task(crate::actor::Priority::High, move || {
            // At most `LUCIVY_MAX_PENDING_FINALIZE` builds at once, process-
            // wide: the wait runs other scheduler work meanwhile, like a
            // merge waiting for its permit. A commit flushes every shard's
            // segment at the same moment, and eight builds in flight on
            // eight threads is what exhausted the browser's address space.
            let _permit = crate::indexer::merge_permits::acquire_build();
            finalize_segment(segment, writer, &segment_updater, &mut delete_cursor)
                .map(|_| vec![0u8]) // success marker
                .map_err(|e| e.encode())
        });
        self.pending_finalize.push(rx);
    }

    /// Non-blocking poll: check if the pending finalize completed.
    fn poll_pending_finalize(&mut self) {
        let mut still_running = Vec::with_capacity(self.pending_finalize.len());
        for rx in std::mem::take(&mut self.pending_finalize) {
            if !rx.is_ready() {
                still_running.push(rx);
                continue;
            }
            {
                if let Some(Err(err_bytes)) = rx.take_value() {
                    let err = crate::LucivyError::decode(&err_bytes)
                        .unwrap_or_else(|_| {
                            crate::LucivyError::SystemError("background finalize failed".into())
                        });
                    self.set_error(err);
                }
            }
        }
        self.pending_finalize = still_running;
    }

    /// Blocking wait for pending finalize. Used by handle_flush (after drain).
    fn wait_pending_finalize(&mut self) -> crate::Result<()> {
        let scheduler = global_scheduler();
        let mut first_error = None;
        for rx in std::mem::take(&mut self.pending_finalize) {
            if let Err(err_bytes) = scheduler.wait(rx, "pending_finalize") {
                if first_error.is_none() {
                    first_error = Some(crate::LucivyError::decode(&err_bytes)
                        .unwrap_or_else(|_| {
                            crate::LucivyError::SystemError("background finalize failed".into())
                        }));
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn has_open_segment(&self) -> bool {
        self.current.is_some()
    }
}

// ─── Actor creation ─────────────────────────────────────────────────────────

/// Create a GenericActor for document indexation.
///
/// The type parameter `D` is captured by the handler closures (type erasure).
/// Each IndexerActor gets its own FinalizerActor for background finalization.
pub(crate) fn create_indexer_actor<D: Document>(
    segment_updater: SegmentUpdater,
    index: Index,
    mem_budget: usize,
    delete_cursor: DeleteCursor,
    bomb: IndexWriterBomb<D>,
) -> GenericActor {
    // Spawn a dedicated FinalizerActor for this IndexerActor.
    let mut actor = GenericActor::new("indexer")
        .with_priority_fn(|state| {
            if let Some(s) = state.get::<IndexerState<crate::LucivyDocument>>() {
                if s.has_open_segment() {
                    return Priority::High;
                }
            }
            Priority::Low
        });

    let indexer_state = IndexerState::<D> {
        segment_updater,
        index,
        mem_budget,
        delete_cursor,
        bomb: Some(bomb),
        current: None,
        pending_error: None,
        pending_finalize: Vec::new(),
        docs_since_yield: 0,
        activity: None,
    };
    actor.state_mut().insert::<IndexerState<D>>(indexer_state);

    // Docs handler: AddBatch<D> in Envelope.local
    actor.register(TypedHandler::<IndexerDocsMsg, _>::with_priority(
        |state, _msg, _reply, local, ctx| {
            // Test door: a worker held before it indexes a batch of documents.
            crate::fail_point!("indexer::before_documents");
            let batch = local
                .and_then(|l| l.downcast::<AddBatch<D>>().ok())
                .map(|b| *b);
            if let Some(batch) = batch {
                let s = state.get_mut::<IndexerState<D>>().unwrap();
                s.bind_activity(ctx);
                let did_finalize = s.handle_docs(batch);
                if did_finalize {
                    return ActorStatus::Yield;
                }
            }
            ActorStatus::Continue
        },
        Priority::High,
    ));

    // Flush handler: submit finalize to background, reply when ALL done.
    //
    // handle_flush returns pending finalize receivers. If none, reply
    // immediately. If some, use collect_replies_to on self_ref to get
    // notified when all finalizes complete, then reply.
    actor.register(TypedHandler::<IndexerFlushMsg, _>::with_priority(
        |state, _msg, reply, _local, ctx| {
            let s = state.get_mut::<IndexerState<D>>().unwrap();
            s.bind_activity(ctx);
            s.set_activity("flush");
            match s.handle_flush() {
                Err(e) => {
                    if let Some(reply) = reply { reply.send_err(e); }
                }
                Ok(rxs) if rxs.is_empty() => {
                    // No pending finalize — reply immediately.
                    if let Some(reply) = reply { reply.send(IndexerFlushReply); }
                }
                Ok(rxs) => {
                    // Wait for background finalizes via collect_replies_to
                    // on self_ref. When all complete, send the flush reply.
                    let self_ref = state.get::<ActorRef<Envelope>>().unwrap().clone();
                    crate::actor::reply::collect_replies_to(
                        rxs,
                        &self_ref,
                        "indexer_flush_finalize",
                        move |results| {
                            // Carry the first failure itself, not a bool: a
                            // blob backend that refuses a segment file
                            // reported "background finalize failed" and
                            // nothing else, its message lost on the way.
                            let first_err: Option<Vec<u8>> =
                                results.iter().find_map(|r| r.as_ref().err().cloned());
                            let local: Box<dyn std::any::Any + Send> =
                                Box::new((first_err, reply));
                            Envelope {
                                type_tag: IndexerFinalizeCompleteMsg::type_tag(),
                                payload: IndexerFinalizeCompleteMsg.encode(),
                                reply: None,
                                local: Some(local),
                            }
                        },
                    );
                }
            }
            ActorStatus::Continue
        },
        Priority::Critical,
    ));

    // FinalizeComplete handler: background finalize done, send the flush reply.
    actor.register(TypedHandler::<IndexerFinalizeCompleteMsg, _>::new(
        |_state, _msg, _reply, local, _ctx| {
            let (first_err, flush_reply): (Option<Vec<u8>>, Option<crate::actor::envelope::ReplyPort>) =
                *local.unwrap().downcast().unwrap();
            if let Some(reply) = flush_reply {
                match first_err {
                    None => reply.send(IndexerFlushReply),
                    Some(bytes) => reply.send_err(
                        crate::LucivyError::decode(&bytes).unwrap_or_else(|_| {
                            crate::LucivyError::SystemError("background finalize failed".into())
                        }),
                    ),
                }
            }
            ActorStatus::Continue
        },
    ));

    // Drain handler: reply immediately (FIFO guarantees all prior DocsMsg processed).
    actor.register(TypedHandler::<IndexerDrainMsg, _>::new(
        |state, _msg, reply, _local, ctx| {
            if let Some(s) = state.get_mut::<IndexerState<D>>() {
                s.bind_activity(ctx);
                s.set_activity("drain_reply");
            }
            if let Some(reply) = reply {
                reply.send(IndexerDrainReply);
            }
            ActorStatus::Continue
        },
    ));

    // Shutdown handler
    actor.register(TypedHandler::<IndexerShutdownMsg, _>::new(
        |state, _msg, _reply, _local, _ctx| {
            let s = state.get_mut::<IndexerState<D>>().unwrap();
            s.handle_shutdown();
            ActorStatus::Stop
        },
    ));

    actor
}
