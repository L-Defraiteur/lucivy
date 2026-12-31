// Commits and closes of several indexes at once. `gel <dir> <reopen|pending|lazy> <indexes> <seconds>`
//   reopen   ordinary writer: open, write, commit, search, close, again
//   pending  ordinary writer: the indexes stay open, commits follow each other with new words, closes at the end
//   lazy     the contrary: a writer born at the commit; the known freeze must show here in the versions that have it
// Nothing ended for 60 s: the process writes its own stacks and leaves with code 3.
use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn write(h: &ShardedHandle, k: u64, round: u64, docs: u64) {
    for i in 0..docs {
        let id = round * 1000 + i;
        let body = format!("basket{k}x{round}x{i} reed{i} weaving loom{round} near the shallow ford");
        h.add_document_json(id, &serde_json::json!({ "body": body })).expect("add");
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (dir, mode, indexes, seconds) = (a[1].clone(), a[2].clone(), a[3].parse::<u64>().unwrap(), a[4].parse::<u64>().unwrap());
    unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0); }
    let steps = Arc::new(AtomicU64::new(0));
    let running = Arc::new(AtomicU64::new(indexes));
    let phases: Arc<Vec<std::sync::Mutex<&'static str>>> = Arc::new((0..indexes).map(|_| std::sync::Mutex::new("start")).collect());
    let end = Instant::now() + Duration::from_secs(seconds);
    for k in 0..indexes {
        let (dir, mode, steps, running, phases) = (format!("{dir}/index_{k}"), mode.clone(), steps.clone(), running.clone(), phases.clone());
        std::thread::Builder::new().name(format!("caller-{k}")).spawn(move || {
            let at = |p: &'static str| { *phases[k as usize].lock().unwrap() = p; steps.fetch_add(1, SeqCst); };
            let mut config = serde_json::json!({ "fields": [{ "name": "body", "type": "text", "stored": true }], "sfx_version": 4, "positions": true, "shards": 4 });
            if mode == "lazy" { config["lazy_writer"] = serde_json::json!(true); }
            let config: SchemaConfig = serde_json::from_value(config).unwrap();
            let q: QueryConfig = serde_json::from_value(serde_json::json!({ "type": "contains", "field": "body", "value": "shallow ford" })).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            let mut h = ShardedHandle::create(&dir, &config).expect("create");
            let mut round = 0;
            while Instant::now() < end {
                round += 1;
                at("write"); write(&h, k, round, if mode == "pending" { 64 } else { 12 });
                at("commit"); h.commit().expect("commit");
                if mode != "pending" {
                    at("search"); h.search(&q, 10, None).expect("search");
                    at("write again"); write(&h, k, round + 500_000, 12);
                    at("close"); h.close().expect("close");
                    at("open"); drop(h); h = ShardedHandle::open(&dir).expect("open");
                }
            }
            at("last close"); h.close().expect("close");
            at("ended"); running.fetch_sub(1, SeqCst);
        }).unwrap();
    }
    let (mut last, mut since) = (0, Instant::now());
    while running.load(SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(200));
        let now = steps.load(SeqCst);
        if now != last { last = now; since = Instant::now(); continue; }
        // The last closes may be long without being frozen: the stacks tell.
        if since.elapsed() > Duration::from_secs(60) {
            let seen: Vec<String> = phases.iter().map(|p| p.lock().unwrap().to_string()).collect();
            println!("FROZEN after {now} steps, nothing for 60 s; callers: {seen:?}");
            let out = std::fs::File::create(format!("{}.stacks", a[5])).unwrap();
            let _ = std::process::Command::new("eu-stack").args(["-p", &std::process::id().to_string()]).stdout(out).status();
            std::process::exit(3);
        }
    }
    println!("ended: {} steps, {indexes} indexes, nothing frozen", steps.load(SeqCst));
}
