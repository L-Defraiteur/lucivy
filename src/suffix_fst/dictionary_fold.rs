//! The state of a shard dictionary's background fold, shared by the
//! commit that starts it, the task that runs it, and the searches that wait
//! for it (`indexer::dictionary_commit`).
//!
//! One fold at a time per index. A commit names its new segments' pairs as
//! pending parts and, if no fold runs, starts one; the task merges every
//! pending pair into the next generation, swaps the live dictionary (in
//! RAM — `meta.json` follows at the next commit), and loops while pairs
//! remain. Searches call `wait` so that they never walk the pairs on top of
//! the generations: what a query costs never depends on when it runs.

use std::sync::{Condvar, Mutex};

/// A fold claimed and not started yet (`DictionaryFold::begin_queued`).
type QueuedFold = Box<dyn FnOnce() + Send>;

/// Run a queued fold; its panic stays in it (27 December 2026, reviewer-5): it is said, and the wait or the task that
/// ran it goes on. Its slot is already free: the fold's `FoldSlot` released it while unwinding.
fn run_caught(fold: QueuedFold) {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(fold)) {
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".to_string());
        eprintln!("[dictionary] background fold failed: it panicked ({what}); its pairs stay pending");
    }
}

#[derive(Default)]
struct Inner {
    /// A fold task is running.
    in_flight: bool,
    /// **The fold queued and not started yet** (27 December 2026): whoever takes it first runs it — the task queued
    /// for it, or a wait on a scheduler thread (`queued_for_this_wait`). A wait that slept there kept its thread while the
    /// fold sat in the queue behind it: as many such waits at once as scheduler threads, and nothing ran any more.
    queued: Option<QueuedFold>,
    /// The live dictionary was swapped since `wait` last returned true.
    changed: bool,
    /// The task folded something and asked the segment updater to write
    /// `meta.json`; cleared once written.
    persist_pending: bool,
}

/// The fold state of one index: the single fold slot, the "changed" flag
/// searches consume, the pending `meta.json` write, and the meta lock.
#[derive(Default)]
pub struct DictionaryFold {
    inner: Mutex<Inner>,
    done: Condvar,
    /// Held by whoever edits the live dictionary's meta (a commit adding
    /// pending pairs, the task swapping folded ones in), so the two never
    /// interleave a read-modify-write.
    meta_lock: Mutex<()>,
    /// The writers alive on the index (`IndexWriter`, `WriterMark`): only a
    /// writer can hold a dictionary ahead of the disk. Read and changed under
    /// the meta lock.
    writers: std::sync::atomic::AtomicUsize,
    /// A search passed its bound waiting for the running fold and said so (once per fold; cleared by `finish`).
    wait_bound_said: std::sync::atomic::AtomicBool,
    /// The first generation number no fold or compaction of this index has written yet, in this process (24 December
    /// 2026, review of `fc11146`, E3): a number is never written twice, even when a rollback or a revert takes the
    /// meta's `next_generation` back below it — the former files would still be mapped under the same name.
    generation_floor: std::sync::atomic::AtomicU64,
}

/// **The fold slot, released whatever happens** (24 December 2026). Made once `DictionaryFold::begin` succeeded:
/// its drop calls `finish`, after a panic of the fold too, and `persisted` unless the write of `meta.json` the fold
/// asked for was handed to the updater (`sent`). Without it, a fold that panicked left `in_flight` set for good, and
/// every search of the index waited in `DictionaryFold::wait`.
pub struct FoldSlot {
    fold: std::sync::Arc<DictionaryFold>,
    sent: bool,
}

impl FoldSlot {
    /// The slot `fold.begin()` just claimed.
    pub fn claimed(fold: std::sync::Arc<DictionaryFold>) -> Self {
        Self { fold, sent: false }
    }

    /// The write of `meta.json` is handed to the updater, which calls `persisted` itself.
    pub fn persist_sent(&mut self) {
        self.sent = true;
    }
}

impl Drop for FoldSlot {
    fn drop(&mut self) {
        if !self.sent {
            self.fold.persisted();
        }
        self.fold.finish();
    }
}

/// **A writer alive on an index** (24 December 2026): made by `IndexWriter::new`, dropped with the writer. While one
/// lives, a reload never touches the dictionary (the writer's is ahead of the disk or equal to it); with none, a
/// reload always takes the dictionary of the disk.
pub struct WriterMark {
    fold: std::sync::Arc<DictionaryFold>,
}

impl WriterMark {
    /// Mark a writer alive on `fold`'s index, under the meta lock.
    pub fn new(fold: std::sync::Arc<DictionaryFold>) -> Self {
        {
            let _meta_lock = fold.lock_meta();
            fold.writers.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Self { fold }
    }
}

impl Drop for WriterMark {
    fn drop(&mut self) {
        let _meta_lock = self.fold.lock_meta();
        self.fold.writers.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl DictionaryFold {
    /// Take the meta lock (see the field).
    pub fn lock_meta(&self) -> std::sync::MutexGuard<'_, ()> {
        // The lock guards no data: a holder that panicked leaves nothing half done.
        self.meta_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The first generation number to write from `from` (the meta's `next_generation`): never one already written in
    /// this process. Call `served_up_to` as soon as the numbers are taken.
    pub fn first_free_generation(&self, from: u64) -> u64 {
        from.max(self.generation_floor.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// The numbers below `next` are taken: no later fold writes them.
    pub fn served_up_to(&self, next: u64) {
        self.generation_floor.fetch_max(next, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a writer lives on the index (`WriterMark`). Read it under the meta lock to act on it.
    pub fn writer_alive(&self) -> bool {
        self.writers.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// Claim the single fold slot for `fold`, kept here until the task queued for it, or a wait on a scheduler thread,
    /// takes it (`run_queued`): false, and `fold` dropped, when a fold already runs. Slot and fold are set under one
    /// lock: a wait never sees the slot claimed without the fold it could run.
    pub fn begin_queued(&self, fold: QueuedFold) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.in_flight {
            return false;
        }
        inner.in_flight = true;
        inner.queued = Some(fold);
        true
    }

    /// Run here the fold `begin_queued` kept, if nobody took it yet: what its task does.
    pub fn run_queued(&self) {
        let fold = self.inner.lock().unwrap().queued.take();
        if let Some(fold) = fold {
            run_caught(fold);
        }
    }

    /// **The fold this wait runs itself, taken under the lock it sleeps on** (27 December 2026): looked at before each
    /// sleep, so that a fold queued while the wait slept — the former one ended, another commit queued the next before
    /// the wait took its lock again — is never left behind it (reviewer-5's reading of `a213927`). Taken on a thread
    /// that must not sleep while the fold sits in the queue: a scheduler thread, or the only thread of a
    /// single-threaded scheduler. A `bounded` wait (a search's, a dropped writer's) takes it on the only thread of a
    /// single-threaded scheduler alone: elsewhere its bound holds, and past it the wait gives up, as before.
    fn queued_for_this_wait(inner: &mut Inner, bounded: bool) -> Option<QueuedFold> {
        inner.queued.as_ref()?;
        let single = crate::actor::scheduler::global_scheduler().is_single_threaded();
        let scheduler_thread = crate::actor::scheduler::is_scheduler_thread();
        if single || (!bounded && scheduler_thread) {
            inner.queued.take()
        } else {
            None
        }
    }

    /// Test door (`failpoints`): the running fold ends and the next one is queued under one lock — what a commit that
    /// queues its fold between the end of the former one and the wake of a wait does, made certain.
    #[cfg(feature = "failpoints")]
    pub fn finish_then_queue(&self, fold: QueuedFold) {
        let mut inner = self.inner.lock().unwrap();
        self.wait_bound_said.store(false, std::sync::atomic::Ordering::Release);
        inner.in_flight = true;
        inner.queued = Some(fold);
        drop(inner);
        self.done.notify_all();
    }

    /// Claim the single fold slot; false when a fold already runs.
    pub fn begin(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.in_flight {
            return false;
        }
        inner.in_flight = true;
        true
    }

    /// The task swapped the live dictionary.
    pub fn mark_changed(&self) {
        self.inner.lock().unwrap().changed = true;
    }

    /// Whether this is the first search to pass its bound waiting for the running fold: it says so, the next ones do
    /// not, until the fold ends.
    pub fn first_to_pass_the_wait_bound(&self) -> bool {
        !self.wait_bound_said.swap(true, std::sync::atomic::Ordering::AcqRel)
    }

    /// Release the fold slot and wake the waiters.
    pub fn finish(&self) {
        self.wait_bound_said.store(false, std::sync::atomic::Ordering::Release);
        self.inner.lock().unwrap().in_flight = false;
        self.done.notify_all();
    }

    /// A fold is running.
    pub fn in_flight(&self) -> bool {
        self.inner.lock().unwrap().in_flight
    }

    /// The task folded something: `meta.json` is to be rewritten.
    pub fn set_persist_pending(&self) {
        self.inner.lock().unwrap().persist_pending = true;
    }

    /// The segment updater wrote `meta.json` after a fold.
    pub fn persisted(&self) {
        self.inner.lock().unwrap().persist_pending = false;
        self.done.notify_all();
    }

    /// Block while a fold runs or its `meta.json` is not yet written — what
    /// closing a writer waits for, so that a reopen sees the settled parts.
    /// The write is bounded (the updater may be gone): 10 s at most.
    pub fn wait_settled(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut inner = self.inner.lock().unwrap();
        while inner.in_flight {
            if let Some(fold) = Self::queued_for_this_wait(&mut inner, false) {
                drop(inner);
                run_caught(fold);
                inner = self.inner.lock().unwrap();
                continue;
            }
            inner = self.done.wait(inner).unwrap();
        }
        while inner.persist_pending && std::time::Instant::now() < deadline {
            inner = self.done.wait_timeout(inner, std::time::Duration::from_millis(50)).unwrap().0;
        }
    }

    /// `wait_idle`, for `bound` at most: whether no fold runs any more.
    pub fn wait_idle_for(&self, bound: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + bound;
        let mut inner = self.inner.lock().unwrap();
        while inner.in_flight {
            if let Some(fold) = Self::queued_for_this_wait(&mut inner, true) {
                drop(inner);
                run_caught(fold);
                inner = self.inner.lock().unwrap();
                continue;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            inner = self.done.wait_timeout(inner, deadline - now).unwrap().0;
        }
        true
    }

    /// `wait`, for `bound` at most: `None` when a fold still runs past it, else whether the live dictionary changed
    /// since the last time this returned true (the flag is consumed).
    pub fn wait_for(&self, bound: std::time::Duration) -> Option<bool> {
        let deadline = std::time::Instant::now() + bound;
        let mut inner = self.inner.lock().unwrap();
        while inner.in_flight {
            if let Some(fold) = Self::queued_for_this_wait(&mut inner, true) {
                drop(inner);
                run_caught(fold);
                inner = self.inner.lock().unwrap();
                continue;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return None;
            }
            inner = self.done.wait_timeout(inner, deadline - now).unwrap().0;
        }
        Some(std::mem::take(&mut inner.changed))
    }

    /// Block while a fold runs, and leave the "changed" flag to the searches.
    pub fn wait_idle(&self) {
        let mut inner = self.inner.lock().unwrap();
        while inner.in_flight {
            if let Some(fold) = Self::queued_for_this_wait(&mut inner, false) {
                drop(inner);
                run_caught(fold);
                inner = self.inner.lock().unwrap();
                continue;
            }
            inner = self.done.wait(inner).unwrap();
        }
    }

    /// Block while a fold runs; returns whether the live dictionary changed
    /// since the last time this returned true (the flag is consumed).
    pub fn wait(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        while inner.in_flight {
            if let Some(fold) = Self::queued_for_this_wait(&mut inner, false) {
                drop(inner);
                run_caught(fold);
                inner = self.inner.lock().unwrap();
                continue;
            }
            inner = self.done.wait(inner).unwrap();
        }
        std::mem::take(&mut inner.changed)
    }
}
