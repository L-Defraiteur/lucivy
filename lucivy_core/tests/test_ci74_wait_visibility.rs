//! Diagnostic witness on CI74's source, without changing the runtime.
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use ld_lucivy::suffix_fst::dictionary_fold::DictionaryFold;

#[test]
fn a_held_fold_is_not_a_luciole_reply_edge() {
    let fold = Arc::new(DictionaryFold::default());
    assert!(fold.begin());
    let (fold_started_tx, fold_started_rx) = mpsc::channel();
    let (fold_done_tx, fold_done_rx) = mpsc::channel();
    let observed_fold = fold.clone();
    let fold_thread = std::thread::Builder::new().name("ci74_fold_waiter".into()).spawn(move || {
        fold_started_tx.send(()).unwrap();
        observed_fold.wait_settled();
        fold_done_tx.send(()).unwrap();
    }).unwrap();
    let (reply_tx, reply_rx) = luciole::reply::<()>();
    let (reply_done_tx, reply_done_rx) = mpsc::channel();
    let reply_thread = std::thread::Builder::new().name("ci74_reply_waiter".into()).spawn(move || {
        luciole::scheduler::global_scheduler().wait(reply_rx, "ci74_controlled_reply");
        reply_done_tx.send(()).unwrap();
    }).unwrap();
    fold_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    while !luciole::dump_wait_graph_text().contains("ci74_controlled_reply") && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = luciole::dump_wait_graph_text();
    eprintln!("CI74 before release: fold.in_flight={}, graph={}\nactors={} preliminary_not_a_cycle", fold.in_flight(), before, luciole::scheduler::global_scheduler().dump_state());
    // Cross the external Reply diagnostic's fixed ten-second threshold.
    std::thread::sleep(Duration::from_millis(10_500));
    let during = luciole::dump_wait_graph_text();
    let fold_blocked = matches!(fold_done_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    let reply_blocked = matches!(reply_done_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    let fold_active = fold.in_flight();
    eprintln!("CI74 held: fold.in_flight={fold_active}, fold_blocked={fold_blocked}, reply_blocked={reply_blocked}, graph={during}");
    // These are the known producers. Release them before assertions.
    reply_tx.send(());
    fold.finish();
    fold_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    reply_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    fold_thread.join().unwrap();
    reply_thread.join().unwrap();
    let after = luciole::dump_wait_graph_text();
    eprintln!("CI74 released: fold.in_flight={}, graph={after}", fold.in_flight());
    assert!(before.contains("ci74_controlled_reply"));
    assert!(during.contains("ci74_controlled_reply"));
    assert!(!during.contains("ci74_fold_waiter"), "fold condition unexpectedly traced: {during}");
    assert!(fold_active && fold_blocked && reply_blocked);
    assert!(!after.contains("ci74_controlled_reply"));
    assert!(!fold.in_flight());
}
