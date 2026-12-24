//! **The cost of the check that a commit's new segments find their texts** (24 December 2026). `save_metas` refuses a
//! segment whose `.gmap` cites an id no part of the live dictionary holds a text for; this measures a large indexing
//! with and without it (`LUCIVY_TEST_SKIP_TEXT_CHECK=1`). Run by hand, in release:
//! `cargo test --release --features failpoints --test bench_text_check -- --ignored --nocapture` (the switch is read
//! only in a build with the test doors), with `BENCH_TEXT_CHECK_DOCS` and `BENCH_TEXT_CHECK_COMMITS` to change the
//! corpus (6 000 documents in 60 commits by default).
#![cfg(feature = "failpoints")]

use std::time::{Duration, Instant};

use ld_lucivy::schema::{Schema, TEXT};
use ld_lucivy::{doc, IndexWriter};

/// An invented word: syllables drawn from `n`, never a real one.
fn word(mut n: u64) -> String {
    const SYLLABLES: [&str; 16] = ["ka", "lo", "mi", "rup", "sen", "tha", "vor", "quel", "dri", "ny", "bel", "osk", "fa", "gim", "zu", "pre"];
    let mut w = String::new();
    for _ in 0..3 {
        w.push_str(SYLLABLES[(n % 16) as usize]);
        n /= 16;
    }
    w
}

fn one_run(docs: usize, commits: usize) -> (Duration, Vec<Duration>) {
    let dir = tempfile::tempdir().unwrap();
    let mut schema_builder = Schema::builder();
    let text = schema_builder.add_text_field("text", TEXT);
    let settings = ld_lucivy::IndexSettings { sfx_version: 4, ..Default::default() };
    let index = ld_lucivy::IndexBuilder::new().schema(schema_builder.build()).settings(settings).create_in_dir(dir.path()).unwrap();
    let mut writer: IndexWriter = index.writer_with_num_threads(2, 100_000_000).unwrap();
    let per_commit = docs / commits;
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut each = Vec::with_capacity(commits);
    let t_all = Instant::now();
    for c in 0..commits {
        for _ in 0..per_commit {
            let words: Vec<String> = (0..40).map(|_| {
                seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
                word(seed % 6_000 + (c as u64) * 50)
            }).collect();
            writer.add_document(doc!(text => words.join(" "))).unwrap();
        }
        let t = Instant::now();
        writer.commit().unwrap();
        each.push(t.elapsed());
    }
    index.dictionary_fold().wait_settled();
    (t_all.elapsed(), each)
}

#[test]
#[ignore]
fn the_cost_of_the_text_check_on_a_large_indexing() {
    let docs: usize = std::env::var("BENCH_TEXT_CHECK_DOCS").ok().and_then(|v| v.parse().ok()).unwrap_or(6_000);
    let commits: usize = std::env::var("BENCH_TEXT_CHECK_COMMITS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let mut lines = Vec::new();
    for round in 0..3 {
        for with in [true, false] {
            // Edition 2024: the environment is changed by one thread only, before each run.
            if with { unsafe { std::env::remove_var("LUCIVY_TEST_SKIP_TEXT_CHECK") } } else { unsafe { std::env::set_var("LUCIVY_TEST_SKIP_TEXT_CHECK", "1") } }
            let (total, each) = one_run(docs, commits);
            let commit_sum: Duration = each.iter().sum();
            let line = format!("round {round} {}: total {:.3} s, commits {:.3} s, {:.2} ms per commit ({docs} documents, {commits} commits)",
                if with { "with the check   " } else { "without the check" },
                total.as_secs_f64(), commit_sum.as_secs_f64(), commit_sum.as_secs_f64() * 1e3 / commits as f64);
            eprintln!("{line}");
            lines.push((with, total, commit_sum));
        }
    }
    unsafe { std::env::remove_var("LUCIVY_TEST_SKIP_TEXT_CHECK") };
    let mean = |with: bool, pick: fn(&(bool, Duration, Duration)) -> Duration| -> f64 {
        let v: Vec<f64> = lines.iter().filter(|l| l.0 == with).map(|l| pick(l).as_secs_f64()).collect();
        v.iter().sum::<f64>() / v.len() as f64
    };
    let (with_total, without_total) = (mean(true, |l| l.1), mean(false, |l| l.1));
    let (with_commits, without_commits) = (mean(true, |l| l.2), mean(false, |l| l.2));
    eprintln!("mean: total {with_total:.3} s with, {without_total:.3} s without ({:+.1} %); commits {with_commits:.3} s with, {without_commits:.3} s without ({:+.1} %)",
        (with_total / without_total - 1.0) * 100.0, (with_commits / without_commits - 1.0) * 100.0);
}
