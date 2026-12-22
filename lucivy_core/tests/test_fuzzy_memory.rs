//! The memory of a fuzzy `contains` on a real index (incident of 22 December 2026: a host went from 8.9 to 24 GB in ten
//! seconds on one search). Run by hand on a copy of an index:
//! `LUCIVY_MEM_INDEX=<copy> LUCIVY_MEM_VALUE='<text>' LUCIVY_MEM_DISTANCE=1 cargo test --release -p lucivy-core
//! --test test_fuzzy_memory -- --ignored --nocapture`. `LUCIVY_MEM_FIELDS` is a comma list (all text fields by default).

use lucivy_core::query::QueryConfig;
use lucivy_core::sharded_handle::ShardedHandle;

/// The peak resident memory of the process so far, in MiB (`VmHWM`).
fn peak_mib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map(|kb| kb / 1024)
        .unwrap_or(0)
}

#[test]
#[ignore]
fn measure_the_memory_of_a_fuzzy_contains_on_a_real_index() {
    let Ok(path) = std::env::var("LUCIVY_MEM_INDEX") else {
        panic!("LUCIVY_MEM_INDEX names the copy of an index to measure on");
    };
    let value = std::env::var("LUCIVY_MEM_VALUE").unwrap_or_default();
    let distance: u8 = std::env::var("LUCIVY_MEM_DISTANCE").ok().and_then(|d| d.parse().ok()).unwrap_or(1);
    let fields: Vec<String> = std::env::var("LUCIVY_MEM_FIELDS")
        .unwrap_or_else(|_| "content,docstring,name".into())
        .split(',')
        .map(str::to_string)
        .collect();
    let handle = ShardedHandle::open(&path).expect("open the copy");
    // `LUCIVY_MEM_QUERY`: a whole query, as a caller sends it (one exact `contains` per word and field in a `should`,
    // for example); else one `contains` of the value over the fields.
    let query: QueryConfig = match std::env::var("LUCIVY_MEM_QUERY") {
        Ok(json) => serde_json::from_str(&json).expect("LUCIVY_MEM_QUERY is a query"),
        Err(_) => serde_json::from_value(serde_json::json!({
            "type": "contains", "fields": fields, "value": value, "distance": distance,
        }))
        .unwrap(),
    };
    let before = peak_mib();
    for round in 1..=2 {
        let start = std::time::Instant::now();
        ld_lucivy::suffix_fst::briques::profile::reset();
        let hits = handle.search(&query, 3, None).expect("search");
        if std::env::var("V3_PROFILE").is_ok() {
            println!("{}", ld_lucivy::suffix_fst::briques::profile::dump());
        }
        println!(
            "MESURE tour {round} : {} lettres, distance {distance}, {} résultats, {:.2} s, pic {} MiB (avant {before} MiB)",
            value.len(),
            hits.len(),
            start.elapsed().as_secs_f64(),
            peak_mib()
        );
    }
}
