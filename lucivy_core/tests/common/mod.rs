//! What a test does when the corpus it reads is missing (ticket of 8 November
//! 2026, `docs/tickets/2026-11-08-un-test-de-corpus-sans-son-corpus-passe-vert.md`
//! on branch `tickets-2026-11-07`).
//!
//! A ground-truth or parity test that did not find its corpus used to pass:
//! on a synthetic corpus of eleven words, or on nothing at all (the ground-truth
//! panel returned an empty file list and ran in 0.03 s). A test that skips is
//! not green. Without its corpus a test now fails, naming the path, what it
//! found and how to recreate it. `LUCIVY_CORPUS_ABSENT_OK=1` allows the absence
//! — a synthetic corpus where the test has one, a skip said as such otherwise —
//! for the CI jobs that do not carry the corpus.
#![allow(dead_code)]

pub mod corpus;

pub const ABSENT_OK: &str = "LUCIVY_CORPUS_ABSENT_OK";

/// The file a skip for want of a corpus is written to (the CI prints it).
pub const SKIPPED_LOG: &str = "LUCIVY_CORPUS_SKIPPED";

pub fn absent_ok() -> bool {
    std::env::var(ABSENT_OK).is_ok_and(|v| v == "1")
}

/// How to recreate the corpus a test looked for under `root`.
pub fn recipe(root: &str) -> String {
    let kernel = "  git clone --depth=1 --branch v7.2 https://github.com/torvalds/linux ~/lucivy_bench/linux-7.2\n\
                  \x20   (the engine comparison is pinned on commit 8d3ae59288f1)\n\
                  \x20 ln -sfn ~/lucivy_bench/linux-7.2 /tmp/lucivy-cmp\n\
                  \x20 ln -sfn ~/lucivy_bench/linux-7.2 /tmp/lucivy-cmp-90k";
    let repo = format!(
        "  git clone --depth=1 --branch {REPO_CORPUS_TAG} {REPO_CORPUS_URL} {root}\n\
         \x20 or V3_CORPUS=/path/to/another/tree (the CI uses its own checkout: V3_CORPUS=.)"
    );
    let luce = "  build it with the Python binding: create an index with a stored `content` field, add the\n\
                \x20   lucivy sources, commit, drain_merges, then write `index.export_snapshot()` to playground/dataset.luce\n\
                \x20   (lucivy docs/2-avril-2026-12h43/10-knowledge-dump-session-1-2-avril.md, « Build .luce »)";
    let source = if root.contains("lucivy-cmp") { kernel.to_string() } else if root.ends_with(".luce") { luce.to_string() } else { repo };
    format!(
        "{source}\n  the playground corpora: python3 playground/tools/build_corpus.py all\n\
         \x20 or {ABSENT_OK}=1 to run without it (a synthetic corpus or a skip, said as such)"
    )
}

/// The root of the persisted indexes the diagnostics read (`bench_sharding` t01 writes them: `single`,
/// `round_robin`, `token_aware`), from `LUCIVY_DIAG_INDEX`. A diagnostic is `#[ignore]` and run on purpose:
/// without the variable it fails and says so, it does not pass on nothing. No path of one machine here.
pub fn diag_index(sub: &str) -> String {
    match std::env::var("LUCIVY_DIAG_INDEX") {
        Ok(root) => format!("{root}/{sub}"),
        Err(_) => panic!(
            "LUCIVY_DIAG_INDEX=<the directory bench_sharding t01 writes> is needed: this diagnostic reads `{sub}` in it"
        ),
    }
}

/// `found` files were read under `root`, `min` are needed. `true`: go on with
/// the real corpus (its size is printed). `false`: the corpus is missing and
/// `ABSENT_OK` allows it — the caller does `substitute` (printed). Otherwise
/// the test fails with the recipe.
pub fn usable(root: &str, found: usize, min: usize, substitute: &str) -> bool {
    if found >= min {
        eprintln!("corpus: {found} files under {root}");
        return true;
    }
    if absent_ok() {
        eprintln!(
            "CORPUS ABSENT: {found} files under {root}, {min} needed — {substitute}, because {ABSENT_OK}=1"
        );
        // cargo hides the stderr of a passing test: the absence is also written where the CI prints it.
        if let Ok(log) = std::env::var(SKIPPED_LOG) {
            use std::io::Write;
            let test = std::thread::current().name().unwrap_or("?").to_string();
            // One write per line: with O_APPEND a single write is not split by another thread's.
            let line = format!("{test}: corpus absent ({found} files under {root}, {min} needed) — {substitute}\n");
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
                let _ = f.write_all(line.as_bytes());
            }
        }
        return false;
    }
    panic!(
        "the corpus is missing: {found} files under {root}, {min} needed. Recreate it:\n{}",
        recipe(root)
    );
}

// ── Where a test writes (14 November 2026) ───────────────────────────────
//
// Tests used to write their indexes under fixed names in /tmp: never removed,
// overwritten by the next run, and 1.7 GiB of them on one machine (a RAM-backed
// /tmp). The rules, checked by `test_no_residue_under_tmp`:
// - an index or any scratch file: `scratch(label)`, a directory removed when the
//   returned guard drops, panic included;
// - a report a person reads after the run: `report_path(name)`, under the
//   target's own tmp directory (`CARGO_TARGET_TMPDIR`), not /tmp;
// - a corpus a test reads: one of `CORPUS_ROOTS`, or `repo_corpus()`.

/// A fresh directory for one test, removed when the guard drops.
pub fn scratch(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("lucivy-test-{label}-"))
        .tempdir()
        .expect("create a test scratch directory")
}

/// Where an ignored diagnostic test leaves a report to read after the run.
pub fn report_path(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("lucivy-reports");
    std::fs::create_dir_all(&dir).expect("create the report directory");
    dir.join(name)
}

/// **The kernel corpus** (22 December 2026): `LUCIVY_KERNEL_CORPUS` wins; then `/tmp/lucivy-cmp` when it is there; then
/// `~/lucivy_bench/linux-7.2`, where the recipe puts the clone (a reboot empties `/tmp`, not the clone). When none is
/// there, `/tmp/lucivy-cmp`, and `usable` says what to do.
pub fn kernel_corpus() -> String {
    if let Ok(root) = std::env::var("LUCIVY_KERNEL_CORPUS") {
        return root;
    }
    if std::path::Path::new("/tmp/lucivy-cmp").exists() {
        return "/tmp/lucivy-cmp".to_string();
    }
    if let Some(home) = std::env::var_os("HOME") {
        let clone = std::path::PathBuf::from(home).join("lucivy_bench").join("linux-7.2");
        if clone.exists() {
            return clone.display().to_string();
        }
    }
    "/tmp/lucivy-cmp".to_string()
}

/// Corpus roots tests read and never write (see `recipe`).
pub const CORPUS_ROOTS: &[&str] = &[
    "/tmp/lucivy-cmp", "/tmp/lucivy-cmp-90k", "/tmp/rag3db-bench", "/tmp/linux-bench",
    "/tmp/lucivy_parity_native",
];

/// **The repository corpus of the tests that read real code** (12 December 2026): Kuzu, public under the MIT licence,
/// pinned here and nowhere else. It was the rag3db repository until rag3db went private; rag3db descends from Kuzu, so
/// the same C and C++ code. Cloned read only into the user's cache; nothing of it enters our repositories.
pub const REPO_CORPUS_URL: &str = "https://github.com/kuzudb/kuzu.git";
/// The tag cloned, and the commit it must be (checked after the clone).
pub const REPO_CORPUS_TAG: &str = "v0.11.3";
pub const REPO_CORPUS_COMMIT: &str = "27cba5b91423c96a0a0507c92dfe0e1654f7f184";

/// The repository corpus (`LUCIVY_REPO_CORPUS` wins): cloned once at the pinned commit, kept between runs under the
/// user's cache, not in /tmp. A clone that fails is a red test that says the corpus is unreachable, never a skip.
pub fn repo_corpus() -> std::path::PathBuf {
    if let Ok(root) = std::env::var("LUCIVY_REPO_CORPUS") {
        return root.into();
    }
    let path = repo_corpus_path();
    if !path.exists() {
        let parent = path.parent().unwrap();
        std::fs::create_dir_all(parent).expect("create the corpus clone's parent");
        // Several tests of one binary call this at once: each clones into a
        // directory of its own, then renames it into place. The loser of the
        // race throws its copy away and takes the winner's.
        let staging = tempfile::Builder::new().prefix("repo-corpus-").tempdir_in(parent)
            .expect("create the corpus clone's staging directory");
        let target = staging.path().join("repo");
        eprintln!("Cloning {REPO_CORPUS_URL} at {REPO_CORPUS_TAG} into {} ...", path.display());
        let cloned = std::process::Command::new("git")
            .args(["clone", "--quiet", "--depth", "1", "--branch", REPO_CORPUS_TAG, REPO_CORPUS_URL])
            .arg(&target)
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(cloned, "corpus unreachable: git clone of {REPO_CORPUS_URL} at {REPO_CORPUS_TAG} failed — this test fails, it is not skipped");
        let head = std::process::Command::new("git").arg("-C").arg(&target).args(["rev-parse", "HEAD"]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        assert_eq!(head, REPO_CORPUS_COMMIT, "the corpus tag {REPO_CORPUS_TAG} is not the pinned commit any more");
        if std::fs::rename(&target, &path).is_err() {
            assert!(path.exists(), "the corpus clone could not be moved into {}", path.display());
        }
    }
    path
}

/// Where `repo_corpus()` keeps its clone, without `LUCIVY_REPO_CORPUS`: named by the pinned commit.
fn repo_corpus_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("lucivy-tests").join(format!("kuzu-{}", &REPO_CORPUS_COMMIT[..12]))
}

/// The repository corpus if it is already there (`LUCIVY_REPO_CORPUS`, or the cache of `repo_corpus()`), without
/// cloning: for a test that runs by default and must not reach the network.
pub fn repo_corpus_if_present() -> Option<std::path::PathBuf> {
    if let Ok(root) = std::env::var("LUCIVY_REPO_CORPUS") {
        return Some(root.into());
    }
    let path = repo_corpus_path();
    path.exists().then_some(path)
}
