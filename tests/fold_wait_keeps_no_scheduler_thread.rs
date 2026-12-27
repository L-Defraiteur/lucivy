//! **A wait for the dictionary fold keeps no scheduler thread** (27 December 2026).
//!
//! A commit of a shard dictionary (`sfx_version` 4) queues its fold as a task of the scheduler
//! (`dictionary_commit`, `submit_task`), and the fold is marked running from that moment. A new writer waits for the
//! fold of its index before it reads the dictionary (`IndexWriter::new`, `wait_idle`), and that wait slept on a
//! condition variable. Made on a scheduler thread — a commit of a lazy writer, a writer rebuilt after a revert or a
//! delta — the wait kept its thread while the fold it waited for sat in the queue: as many such writers at once as
//! there are scheduler threads, and nothing ran any more, whatever that number.
//!
//! Each test runs in a child with its own number of scheduler threads. Every thread is held by one task of the test
//! (a barrier); each task, for its indexes in turn, commits a document — which queues the fold — drops its writer and
//! makes a new one. The child must end well within its bound.

use std::process::Command;
use std::sync::{mpsc, Arc, Barrier};
use std::time::{Duration, Instant};

use ld_lucivy::actor::scheduler::global_scheduler;
use ld_lucivy::actor::Priority;
use ld_lucivy::indexer::IndexWriterOptions;
use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, Index, IndexWriter};

const CHILD: &str = "LUCIVY_TEST_FOLD_WAIT_CHILD";
const BOUND: Duration = Duration::from_secs(60);

fn writer_of(index: &Index) -> IndexWriter {
    index
        .writer_with_options(
            IndexWriterOptions::builder()
                .memory_budget_per_thread(20_000_000)
                .drop_wait(Duration::from_millis(100))
                .build(),
        )
        .unwrap()
}

/// In the child: one task per scheduler thread, all held together, each making `per_thread` indexes in turn.
fn every_scheduler_thread_makes_a_writer_after_its_commit(threads: usize, per_thread: usize) {
    let barrier = Arc::new(Barrier::new(threads));
    let (tx, rx) = mpsc::channel();
    for t in 0..threads {
        let barrier = barrier.clone();
        let tx = tx.clone();
        let _ = global_scheduler().submit_task(Priority::Low, move || {
            // Every scheduler thread is held by one of these tasks from here on.
            barrier.wait();
            for i in 0..per_thread {
                let mut builder = Schema::builder();
                let text = builder.add_text_field("text", TEXT);
                let index = Index::create_in_ram(builder.build());
                let mut writer = writer_of(&index);
                writer.add_document(doc!(text => format!("quillwort {t} under the lantern {i}"))).unwrap();
                writer.commit().unwrap();
                eprintln!("[child] task {t}, index {i}: fold running after the commit: {}", index.dictionary_fold().in_flight());
                drop(writer);
                // The fold the commit queued is waited for here, on a scheduler thread.
                let writer = writer_of(&index);
                drop(writer);
            }
            tx.send(t).unwrap();
        });
    }
    drop(tx);
    for _ in 0..threads {
        rx.recv().unwrap();
    }
}

/// The test `name` run again in a child with `threads` scheduler threads; it must end, well, within `BOUND`.
fn in_a_child(name: &str, threads: usize, per_thread: usize) {
    if std::env::var(CHILD).is_ok() {
        every_scheduler_thread_makes_a_writer_after_its_commit(threads, per_thread);
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads", "1"])
        .env(CHILD, "1")
        .env("LUCIVY_SCHEDULER_THREADS", threads.to_string())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "the child failed: {status}");
            return;
        }
        if start.elapsed() > BOUND {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{threads} scheduler thread(s), {per_thread} writer(s) each made after a commit: nothing ended within {BOUND:?} — \
                 the waits for the folds kept every thread, and the folds stayed in the queue"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn one_scheduler_thread_makes_a_writer_after_its_commit() {
    in_a_child("one_scheduler_thread_makes_a_writer_after_its_commit", 1, 1);
}

#[test]
fn four_scheduler_threads_make_four_writers_after_their_commits() {
    in_a_child("four_scheduler_threads_make_four_writers_after_their_commits", 4, 1);
}

#[test]
fn four_scheduler_threads_make_forty_writers_after_their_commits() {
    in_a_child("four_scheduler_threads_make_forty_writers_after_their_commits", 4, 10);
}
