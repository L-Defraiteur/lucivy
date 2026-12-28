Lucivy 4.6.9 — 28 December 2026
===============================

- **Fix: commits of several indexes at once could freeze the whole process.** A commit of an index with a shared
  dictionary queues the fold of that dictionary as a task of the scheduler. A writer made on a scheduler thread — the
  commit of a lazy writer, a writer rebuilt after a revert or a delta — waited for that fold and kept its thread while
  the fold sat in the queue: as many such writers at once as scheduler threads, and nothing ran any more, whatever
  the number of threads (`LUCIVY_SCHEDULER_THREADS` only moved the threshold). Now a wait on a scheduler thread runs
  the queued fold of its own index itself, and looks for it again before each sleep; a bounded wait keeps its bound.
  A fold's panic stays in the fold: it is logged, its pairs stay pending, and the wait goes on. Witnesses with one,
  four and four threads for forty writers, frozen before, green now.
- **Fix: a delete file left by a refused commit no longer stops the next commits.** A commit refused after its
  preparation could leave `<segment>.<opstamp>.del`, which no meta names; the next delete in that segment, at the
  same opstamp, failed on `FileAlreadyExists` at every commit, even after a reopen. The write now removes such a file
  first, never one the live `meta.json` or a kept tagged generation names. An index already in that state takes its
  next delete without a rebuild.
- **Fix: a search is prepared and run in one view of each shard.** A merge between the preparation of a search and its
  run replaced prepared segments by one the search did not know, and its documents were dropped without an error.
  The view is now taken once per shard at the start of the search, and everything the search reads uses it. A
  prepared query that meets a segment its preparation never saw now answers an error naming it, never an empty
  result.
- **Fix: `DisjunctionMaxQuery`, `BoostQuery` and `ConstScoreQuery` hand their preparation down to the queries they
  wrap.** Over several shards, a `contains`, fuzzy or regex query inside a `disjunction_max` was prepared on the first
  shard alone, and the other shards answered an error. `BoostQuery` and `ConstScoreQuery` had the same defect for Rust
  code that prepares them by hand over the segments of several indexes.
- **Known, not new**: a fold that failed resumes only at the next commit that brings new texts; ticket
  `docs/tickets/2026-12-27-un-pli-rate-ne-reprend-qu-au-prochain-commit-qui-apporte-des-textes.md`.
- **The form of an index does not change**: an index written by 4.6.8 opens as it is, and 4.6.8 opens what 4.6.9
  writes.

Lucivy 4.6.8 — 25 December 2026
===============================

- **Visible change: `ShardedSearchResult` has a new public field, `view`.** A search's results now keep the view of
  the index they were found in, and everything that reads them reads in that view. Code that builds a
  `ShardedSearchResult` by hand adds `view: None`, which keeps the former behaviour (the view of the moment). New:
  `ShardedHandle::view_of` and `ShardedHandle::segment_id_of`. **What it costs**: a result weighs 32 bytes instead of
  24, and while results live, the segment files of their view stay open even if a merge has deleted them since
  (measured: 117 files, 2.58 MB, for 10 results kept across a merge of 9 segments into 1; none once the results are
  dropped). Code that keeps results for a long time keeps those files until then. The Python, Node.js, C++ and
  browser bindings turn results into plain values within the call and keep no view.
- **Fix: a search's results were read in another view than their own.** `node_ids_of`, `fetch_docs`,
  `search_with_docs` and the repair pass of the highlights read each result's segment by its number in the view of
  the moment. A commit, a merge or another search that reloaded the reader between the search and the read changed
  the segments: the read panicked (a segment number out of range), or, worse, **silently returned the document of
  another segment**. Each case has its witness, forced by a door (`ShardedHandle::before_resolving_results`) or by
  a merge between the two calls: red on 4.6.7 in the ten cases, green now. `Searcher::doc` now returns an error for
  a segment number out of range instead of panicking. The defect is older than 4.6.7.
- **The load witness of the dictionary says which thread panicked**, with its message, instead of aborting as if it
  were frozen; it calls a thread frozen only past 120 s, well beyond `LUCIVY_DICT_WAIT_MS`.
- **Known, not new**: twelve benches of the engine no longer compile (`cargo check --all-targets`); the CI does not
  build them; ticket `docs/tickets/2026-12-24-douze-benches-ne-compilent-plus.md`.
- **The form of an index does not change**: an index written by 4.6.7 opens as it is, and 4.6.7 opens what 4.6.8
  writes.

Lucivy 4.6.7 — 24 December 2026
===============================

- **Fix: the words of a shard dictionary are no longer lost, nor answered for in silence, when reloads, searches,
  folds, merges, rollbacks, reverts or deltas cross** (`sfx_version` 4). Each fix has its witness under
  `tests/failpoints` (ld-lucivy) or `lucivy_core/tests/test_failpoints.rs`:
  - **Only a writer can be ahead of the disk.** While an `IndexWriter` lives on an index, a reload never touches its
    dictionary; with none, the dictionary is always the one `meta.json` names, opened afresh, under the index's meta
    lock. A reload of the writer's own index between a commit's swap and its `meta.json` lost the commit's pairs on
    disk; a search through `residency` did the same.
  - The pairs a fold consumed are deleted under `META_LOCK`, tried without waiting, and only those the last written
    `meta.json` no longer names; nothing is cleaned when that meta was not written.
  - A part `meta.json` names and the disk lacks, or cannot read, is no longer skipped in silence: the meta is read
    once more, then an error names the part (`SfxDictionary::missing_parts`, new). Only "the file does not exist"
    is skipped; any other read error stops the fold, the compaction or the commit, and the pair stays pending.
  - A new writer starts from the disk, after the former fold; the drop of a writer waits for its workers and its
    fold at most `IndexWriterOptions::drop_wait` (5 s, new) and says so past it.
  - A rollback kills the updater first; after a refused commit no `meta.json` is written outside a commit, and a
    compaction or an explicit merge fails saying so. A commit that wrote its `meta.json` answers success, whatever
    fails after (the collection, the merges of the policy), saying it in the log.
  - `save_metas` refuses, in every build, a new segment that cites an id without a text, so that a lost word is an
    error, never written in silence; an id a merge's source already lacked (an index damaged before) is said once in
    the log and let through.
  - A generation number is never written twice in a process; `MmapDirectory::delete` drops the mapping it deletes.
  - `revert_to` and `apply_sharded_delta` write `meta.json` and reload the dictionary under `META_LOCK`.
  - The fold slot is released whatever happens, a panic of the fold included; a search waits for a fold at most
    `LUCIVY_DICT_WAIT_MS` (30 s), then answers over the pending pairs, the same documents.
- **The form of an index does not change**: no change to `index_meta.rs`, `INDEX_FORMAT_VERSION`, the footers or the
  segment components, no new file written. An index written by 4.6.6 opens as it is, and that version
  opens what this one writes. One difference: an index that already lacks a dictionary part its `meta.json` names
  (left by the former loss) no longer opens amputated in silence, but fails naming the part.
- **An index that opens may still have lost words before this version**: in the main loss the written `meta.json` no
  longer named the lost texts, so nothing is missing at opening. `ShardedHandle::check_dictionary()` (also in Python,
  and `checkDictionary()` in Node.js; not in the C++ and browser bindings yet) counts them, read only; if it finds
  any, rebuild the index from its documents.
- **Known issue, not new**: when a writer is dropped or stopped while a segment is still being finished, the log may
  show a caught panic, `cooperative wait ("pending_finalize") inside actor handler`. It comes before this version (it
  shows on 4.7.2 unchanged); the panic is caught and nothing is lost in our tests, but the segment in progress may
  finish after the writer's actor stopped. It is tracked in a ticket and not fixed in 4.6.7.

Lucivy 4.6.6 — 24 December 2026
===============================

- **Fix: each published crate takes its sibling crates at their exact version.** `lucivy-core`, `ld-lucivy`,
  `luciole`, `lucistore` and `sparse-vector` took each other by a range (`ld-lucivy = "4.6.5"` reads as `^4.6.5`), so
  cargo gave every published `lucivy-core` the newest engine of the 4.x line: asking for `lucivy-core = "=4.6.3"`
  brought `ld-lucivy 4.7.1`, a mix nobody had tested. On 4.6.5 the mix no longer built, and crates.io refused
  `lucivy-core 4.6.5`: the 4.6.5 crates on crates.io are incomplete (`ld-lucivy`, `luciole` and `lucistore` are there,
  `lucivy-core` and `sparse-vector` are not), while npm and PyPI have 4.6.5 whole. 4.6.6 is the code of 4.6.5 with
  every sibling taken at `=` its version; the CI now checks the pins and packages the crates as crates.io sees them.

Lucivy 4.6.5 — 23 December 2026
===============================

- **Fix: an older lucivy can open an index a newer one created, when it reads its form.** Since 4.6.0, a new index
  with tagged generations (`commit_tagged`) recorded, as the oldest lucivy allowed to open it (`min_lucivy`), the
  version that created it. Going back one version therefore refused the index: an index created by 4.6.4 could not be
  opened by 4.6.3, which reads every one of its files; one created by 4.7.1 could not be opened by 4.7.0. Who is
  touched: anyone who goes back to an older version on an index a newer one created. What happens: opening it fails
  with "this index needs lucivy X or newer"; lucivy deletes and changes nothing, and the index stays whole for the
  newer version. What 4.6.5 changes: the mark is now the oldest version that reads the written form (4.6.3 for
  this line), and a commit by 4.6.5 lowers a mark that 4.6.0 to 4.6.4 set too high. An index already marked stays
  refused by the versions older than its mark until 4.6.5 commits on it once. An application that opens an index
  and, on failure, creates a new one in its place must tell a refusal from an absent index: the refusal is an error,
  never a sign that there is no index.
- **4.6.4 was tagged but never published**: its release stopped at the build, for want of an arm64 Mac, before any
  registry. Rereading it then showed that its npm tag, `v4.6`, would have been refused: npm reads it as a version
  range. 4.6.5 carries the changes of 4.6.4 below, plus the fix above, under the npm tag `maintenance-4.6`; `latest`
  stays on the 4.7 line, and a registry that does not answer now stops the publication rather than giving `latest`.
  The release's npm tag and the releases page's Latest come from one script (`.github/scripts/release-channel.sh`),
  which the CI checks through `npm publish --dry-run` for a version below the last one and above.

The changes below, first tagged 4.6.4:

- **Fix: a long value no longer explodes the memory of a search.** On an index without positions, a `contains` of a
  long value built a chain for every way of cutting it into tokens of the vocabulary, a number exponential in its
  length: 2 GB at 40 letters, past 24 GB at 48 (a host was killed on one search). The index wants only the chains'
  documents, which it then checks on the stored text; their union is now taken offset by offset of the query, without
  building one chain, and is exactly the same set. On a copy of that index, 48 letters take 0.01 s. Witness
  `a_long_literal_does_not_enumerate_its_cuts_without_positions`.
- **Fix: a strict passage through an indentation no longer explodes either.** On an index with positions, a strict
  `contains` anchored on its second token built its chunk chains for every way of cutting a run of spaces: 9.9 million
  walk steps at 28 spaces, past 10 GB at 32. A chain now dies at its first position that no text carries, the check
  its resolution made anyway. Witness `a_strict_passage_through_an_indentation_does_not_enumerate_its_cuts`.
- Nothing written on disk changes: an index written by 4.6.4 opens with 4.6.3.
- Release: a version below the published `latest` never takes the npm tag `latest`.
- Docs: the equal-chunk tokenizer's example imports only what it uses (its doctest failed).
- **Fix: a search ignoring separators no longer misses a document beside a longer word.** On an index without
  positions (`positions: false`, since 4.1.0), a `contains` with separators ignored could miss a document holding the
  value word for word, when another word of the index extended one of its words — `as` beside `ast`, `texte` beside
  `textes`, `1` beside `10`. Indexes with positions, the default setting, returned the right documents. The search
  now follows every length a next word may take. Nothing written on disk changes: no index has to be rebuilt.
  Witnesses `a_passage_is_found_beside_a_document_with_a_longer_word` and `every_copied_passage_finds_its_document`.

Lucivy 4.6.3 — 15 December 2026
===============================

- **Fix: `close()` after a tagged commit cut before the root.** A `commit_tagged(g)` that failed after some shards
  committed `g` and before the root named it leaves those shards ahead. `close()` used to commit every shard under the
  current generation `g - 1`; the shard holding the document of the failed commit then said `g - 1`,
  `tagged_generations` saw nothing wrong, and the document stayed served under a generation the caller never validated
  with it. `close()` now leaves such a shard as it is, as a death would, and returns an error naming it; reopened,
  `tagged_generations` says it, and `revert_to` brings it back. Witness
  `a_close_after_a_tagged_commit_cut_before_the_root_leaves_the_shard_ahead` (feature `failpoints`).
- **The C++ binding speaks tagged generations**: `commit_tagged`, `commit_keeping_generation`, `revert_to`,
  `release_below`, `tagged_generations`, `is_tagged`, and `lucivy_tagged_generations_at(path)` without opening the
  index. Its `rollback()` now drops the changes not yet committed (it was a stub that always failed). What a host
  engine needs to keep an index in step with its own transactions (rag3db's full-text extension).
- Tests: the repository corpus is Kuzu pinned at `v0.11.3`, in place of a repository that went private.

Lucivy 4.6.2 — 5 December 2026
==============================

- **Fix: the first write into a small index keeps little memory.** On a shard-dictionary index (sfx v4, the default)
  every token lookup went through a fixed table of 2²² slots, 64 MB per index, sized for the whole Linux kernel; the
  first inserts touched its pages, and a small base kept ~24 MiB per written shard after its first write (a host
  holding a thousand tenant bases measured +68 MiB per base). The table now starts at 4 096 slots (64 KB), or twice
  the texts of a written index, and doubles as it fills, up to 2²² (2¹⁸ on wasm32). `lookup_cache_min_slots` and
  `lookup_cache_max_slots` in the schema config declare both per index, fixed at creation, absent from `meta.json`
  when not set: a 4.6.1 reads such an index unchanged. Witness `lucivy_core/tests/test_first_write_memory.rs` (ten
  small bases: 23.8 MiB per base before, under 12 after); indexing 30 000 kernel files takes the same time.

Lucivy 4.6.1 — 5 December 2026
==============================

- **Fix: the garbage collection never waits for the meta lock.** It ran on a scheduler thread and took `META_LOCK`
  blocking, while a reloading reader holds that lock and waits for its segment readers, opened as scheduler tasks;
  with two scheduler threads — one in the collection, the other in a merge waiting for the managed list the collection
  held — no thread was left for the reader, and everything stopped (lucivy's CI froze six hours on
  `test_merge_drops_dead_ids`; reproduced on two cores, 3rd run). The collection now tries the lock and skips its turn
  when it is held; the next one collects. Witness `tests/gc_never_blocks_on_meta_lock.rs`; with the fix, 60 runs out of
  60 on two cores. Present in 4.6.0 and earlier.
- **A writer born at the first write, and a writer budget per index.** `SchemaConfig` takes `lazy_writer` (the writer,
  its lock and its indexing workers are made at the first write or commit, not at the opening), `writer_threads` and
  `writer_heap` (its budget, declared per index; `LUCIVY_WRITER_THREADS` and `LUCIVY_WRITER_HEAP` stay diagnostic
  overrides). Stored in the index's config and kept at every reopen. Nothing changes without them. Measured: an open
  base of two entities × four shards and 1 000 documents costs 4.4 MiB, 2.9 with one writer thread.
- **Fix: `dictionary_wait` comes back from the stored config.** `SchemaConfig::from_stored_json` keeps an allowlist of
  keys; `dictionary_wait` was missing from it (as `lazy_writer`, `writer_threads` and `writer_heap` were before their
  release), and the config of a reopened index no longer said it — the index itself kept the setting in its
  `meta.json`. Witness `tests/test_stored_config_round_trip.rs` names every field of `SchemaConfig` without
  `..Default::default()`: a field added later breaks its build until it is listed, then fails it until the allowlist
  keeps it.
- The logo at the top of the README (`assets/`, excluded from the crate package).

Lucivy 4.6.0 — 30 November 2026
===============================

Fewer writes and fewer `fsync` for a small commit, measured on a copy of rag3db's full-text index (one document of
one entity: 40 to 650 ms, and 44 to 71 files for the caller to make durable).

- **A tagged commit writes nothing in a shard that took no change.** `commit_tagged(g)` committed every shard and
  wrote, in each, `meta.json`, `generations.json` twice, `meta.<g>.json` and `.managed.json`. Only the shards whose
  writer took an add or a delete commit now (a new `written` flag, set by the shard actor; `has_uncommitted` is set on
  every shard before the router picks one). A shard's state at `g` is its `meta.<floor>.json`, the highest of its own
  generations at or below `g` that the root keeps, or older than all the root keeps. `revert_to(g)` brings each shard to
  its floor (untouched if already there), `open_read_only_at(g)` reads it, `release_below(g)` keeps each shard's floor
  of the lowest generation left, and `tagged_generations` accepts a shard between its floor and the current generation.
  A `meta.<g>.json` left by a commit cut before the root names `g` is never read; if `g` is used again by a commit that
  leaves that shard untouched, it is deleted.
- **`.managed.json` is made durable once per commit.** `ManagedDirectory` rewrote it with `atomic_write` (an `fsync`
  under `MmapDirectory`) at every new file: 14 times for a one-document commit. It is now rewritten without `fsync`
  (`Directory::atomic_write_unsynced`, new, defaults to `atomic_write`) and made durable once before `meta.json`
  (`Directory::persist_pending`, new, nothing by default). A killed process loses nothing; a power loss in the middle
  of a commit may leave files no list names, never read, which no garbage collection takes yet.
- **One-way door:** a tagged `meta.json` written by 4.6 says `min_lucivy` 4.6.0, raised from an older value. An older
  lucivy refuses the index; going back to it means reindexing. `revert_to` raises it too in the meta it brings back: a meta kept from an older lucivy was put back
  verbatim, and the index said nowhere that an older lucivy must keep out.
- **`ShardedHandle::discard_uncommitted()`**, new: drops the adds and deletes not yet committed on every shard (the
  writer's `rollback`) and brings the router back to its last commit. For a caller whose tagged commit failed before
  the shards committed: discard, then `revert_to` the generation its database keeps (a revert refuses uncommitted
  documents). Test doors `tagged::before_commit` and `tagged::before_root` (`--features failpoints`).
- **`lucivy_core::tagged::tagged_generations_at(path)`**, new: the kept generations and the current one of an index
  directory, without opening it (the root's `_generations.json`, written last by `commit_tagged`). For a caller's open
  guard that must see a directory ahead of its database.
- **Fix: a writer recreated under an open handle keeps its lock.** `reopen_writer_after` (`revert_to`, deltas,
  snapshots) dropped the shard's writer, which released `.lucivy-writer.lock`, and created a new one, which took it
  again. The lock is a `flock`, held by the open file description: a child process forked meanwhile by another thread
  kept a copy until its `exec`, and the revert failed with "Failed to acquire Lockfile: LockBusy" (seen once in
  rag3weaver under a loaded test suite; present in 4.5.1). New `IndexWriter::into_held_lock()` stops a writer and keeps
  its lock, `HeldWriterLock::reopen(&index)` makes the next writer with it. Witness
  `tests/test_writer_keeps_its_lock.rs` (Linux: a `dup` of the lock's descriptor held across `revert_to`).
- **Forward compatibility:** an index tagged by 4.5.1 is read by 4.6 bit for bit at every kept generation, reverted,
  reopened, committed and released (`tests/test_tagged_compat_4_5_1.rs`, on an index written by 4.5.1 kept in
  `tests/compat_data/tagged_4_5_1`).
- Witnesses: `tests/managed_json_once_per_commit.rs` (ld-lucivy), `lucivy_core/tests/test_tagged_floors.rs` (nothing
  written in the other shards; every kept generation back bit for bit through `open_read_only_at`, `revert_to`, a
  reopen and `release_below`), `a_tagged_commit_cut_before_the_root_comes_back_bit_for_bit` (`--features failpoints`:
  a child process dies at the door between the shards' metas and the root, the parent reopens).

Lucivy 4.5.1 — 22 November 2026
===============================

Two fixes to the queries of 4.5.0, found by rag3weaver (one document of six came back). The index format is unchanged.

- **`ErrorBudgetQuery` and `BestFieldQuery` hand the prescan to their sub-queries**, as `BooleanQuery` does. Over
  several shards the search DAG prescans the segments of every shard through the top query; the two composites kept
  the defaults, so their `contains` prescanned themselves on shard 0 alone. `contains` over several `fields` and
  `contains_split` under a `budget` other than `sum` lost the documents of the other shards.
- **`contains` reads `fields` at any distance**: at distance 0, or with a single field given as `fields`, 4.5.0 refused
  the query. The warning "'fields' is not read" no longer targets a `contains` without `field`.
- Witnesses in `tests/test_fuzzy_error_budget.rs`: six documents over four shards (distances 0/1/2, plain, highlights,
  admitted ids), every budget over four shards, the exact multi-field `contains`, the warning.

Lucivy 4.5.0 — 22 November 2026
===============================

Error budgets for fuzzy queries over several words or fields (Lucie's choice, 22 November 2026). Nothing changes by
default; the index format is unchanged.

- **One error budget for the words of a fuzzy query.** `contains_split` with a `distance` takes a `budget`: `sum`
  (the default, unchanged: the boolean sum of 4.4.1), `flat` (`-1000 × (errors of the words found + (distance + 1) per
  word missing) + sum of their BM25`, so that finding more words with typos ranks higher), `idf` (a missing word costs
  by its rarity: a stop word costs nothing), `window` (the budget counted in the best window of the document, so that
  gathered words rank above scattered ones), `soft` (tiers of a few BM25 points).
- **`contains` over several `fields`, with a distance, counts one typo per document**: the errors of the best field,
  the BM25 of every field found. A typo present in two fields is no longer paid twice.
- **A boolean of fuzzy `contains` says so**: with two fuzzy clauses or more, `query_warnings` explains that their
  penalties add up and points to `contains_split`.
- A single `contains` scores as before.
- Witnesses: `tests/test_fuzzy_error_budget.rs` (8), `tests/test_exact_phrase_separators.rs` (an exact `contains`
  relaxes separators, their absence included, case and repeated spaces).
- **Fix: `close()` no longer returns while a merge still writes.** `pending_merge_tasks` was a flag: when a commit
  started a merge batch before the previous one finished, the first to finish cleared it, so `drain_merges` — and
  `close()` — returned while the other batch still wrote segment files into the directory (and recreated it if it had
  been deleted). It now counts the batches running. Witness `tests/test_close_is_quiet.rs`; `main` had been red twice
  on a temp dir left behind by `test_fuzzy_monotonicity`.

Lucivy 4.4.1 — 21 November 2026
===============================

Three fixes to the tagged generations of 4.4.0. The index format is unchanged.

- **A background merge no longer erases a tagged generation.** A merge kept the opstamp and payload of the commit
  that started it, and rewrote `meta.json` with them when it finished: a `commit_tagged(g)` that came in between lost
  its generation in that shard. The end of a merge now rewrites the current meta, as the dictionary fold and
  compaction already did.
- **`close` keeps the generation.** On a tagged index it commits under the current generation, as
  `commit_keeping_generation`; it used to write a `meta.json` without one.
- **`commit_fast` and `commit_direct` are refused on a tagged index**: they bypassed the generation.
- Witnesses in `tests/test_tagged_generations.rs`: `a_merge_finished_after_a_tagged_commit_keeps_its_generation`,
  `close_keeps_the_generation`, `the_bypassing_commits_are_refused_on_a_tagged_index`.

Lucivy 4.4.0 — 21 November 2026
===============================

Tagged generations, for a caller whose database names a version of the
full-text index (rag3weaver keeps the last version its database validated and
the one in progress). Indexes that are never tagged are unchanged.

- **Tagged generations** (`lucivy-core`, on `ShardedHandle`), for a caller whose database names a version of the full-text index. `commit_tagged(g)` commits the shards as generation `g`; `release_below(g)` lets the generations below `g` go once the caller validated `g`; `revert_to(g)` brings the four shards back to a kept generation, all or nothing; `tagged_generations()` lists them and names a shard left at another generation; `open_read_only_at(path, g)` reads a kept generation without writing anything. `commit_keeping_generation()` commits a change that is no new version (a rebuild, documents set aside); maintenance and compaction commit that way.

- **On a tagged index, `commit()` is refused**, and `maintain` / `compact` refuse to start while documents are uncommitted. An index never tagged behaves as before.

- **Older versions keep out.** A tagged index carries `min_lucivy`: 4.3.13 refuses to open it and names the version it needs, instead of collecting its kept generations. Versions before 4.3.13 do not know the field: do not open a tagged index with them.

- Inside ld-lucivy: the garbage collection and the deletion of consumed
  dictionary pairs spare whatever a kept generation's meta names;
  `Index::reload_sfx_dictionary` reopens the dictionary from the meta on disk.
- Witnesses: `tests/test_tagged_generations.rs` (seven) and
  `revert_to_is_all_or_nothing` in `tests/test_failpoints.rs`.
- Fixed on the way: a tagged commit now waits for the dictionary fold before
  copying a shard's meta, and checks it names the generation.

Lucivy 4.3.13 — 20 November 2026
================================

One safeguard, ahead of 4.4; the index format is unchanged.

- **An index that a newer lucivy marked is refused, by name.** The index
  settings gain `min_lucivy`, the oldest lucivy that may open the index.
  An older version refuses to open it while reading `meta.json`, before any
  writer or garbage collection, and the error names both versions. lucivy 4.4
  will write it on the indexes whose tagged generations an older garbage
  collector would take for garbage. Absent on every index written so far:
  nothing changes for them. Witness `tests/min_lucivy.rs`.
- Tests: after a failed flush, no accepted document is lost without the commit
  saying so (`test_failpoints_documents_accepted_after_a_failed_flush_are_indexed_or_the_commit_fails`);
  the old witness, which required a later `add_document` to fail, is gone.

Lucivy 4.3.12 — 19 November 2026
================================

One fix, with its safety net and a report; the index format is unchanged (an
older lucivy reads a 4.3.12 index: the reprieve is one more generation to it).

- **Fixed: a word removed by the dictionary compaction came back with its old
  id and no text.** A new word enters the shard dictionary's pending table,
  which forgets it once a commit has named its texts — by the commit epoch,
  which only `IndexWriter::prepare_commit` turned. The shards' commit
  (`drain_workers`, `flush_workers`, `finalize_flush_and_prepare`) never did,
  so the table kept every word for good, and it answers without checking that
  the text still exists. Once `maintain` with `compact` had removed the text
  of a word no live document cited, the next document holding that word took
  the old id back: no generation held its text, and the document no longer
  came out for that word, exact or fuzzy, silently. rag3weaver's code index
  had lost some 7 500 words this way. `flush_workers` now turns the epoch, and
  the compaction removes the ids it drops from the pending table. Witnesses
  `a_word_removed_by_the_compaction_comes_back_with_a_text` (2 words lost
  before) and `files_rewritten_under_a_tight_compaction_loop_lose_no_word`
  (383 before). Words lost before 4.3.12 come back only by rebuilding the
  index.
- **A safety net: dead texts get one cycle of reprieve.** The compaction no
  longer drops a dead text at once: it goes to a reprieve generation, read
  like the others; the next compaction keeps those cited again and lets the
  others go. A dead text now leaves at the second compaction instead of the
  first. `check_dictionary` counts the ids held only by the reprieve apart
  (`FieldCheck::in_reprieve`).
- **`maintain` names the texts taken back from the reprieve**, with their
  shard and the segment that cites them (`MaintenanceReport::dictionary_revived`,
  and in `summary()`).

Lucivy 4.3.11 — 19 November 2026
================================

One fix; the index format is unchanged.

- **Fixed: a long fuzzy query on an index without positions read every
  candidate value whole.** An index without positions verifies its
  candidates on the stored text. A fuzzy query is cut into `d + 1` pieces
  (one of them is intact in every occurrence), and the cheapest cut is often
  a short piece: `ledic | …` for a 230-byte query, held by a third of the
  documents of a code index, each of them run whole through the edit distance
  of a needle too long to be bit-parallel — 23 MB and 6.5 s per segment, for
  no hit. The distance now runs only in windows around the occurrences of the
  pieces (`briques::stored::piece_windows`), wide enough for every end offset
  to keep the distance the whole value gives: the same occurrences, the same
  spans. 6.8 s → 0.19 s on 20 000 files. Witness
  `test_no_positions_long_fuzzy`; measurement `test_no_positions_queries`.

Lucivy 4.3.10 — 18 November 2026
================================

One fix and one warning; the index format is unchanged.

- **Fixed: one ulp of score between two indexes of the same documents.** A
  union of clauses (`parse` of plain words, `boolean` of `should` clauses)
  summed their scores in f32 in the order of its live clauses, and that order
  moved: a clause that ran out was taken out by `swap_remove`, which put the
  last clause in its place. Whether a clause runs out before a document
  depends on what its segment holds, so the same document summed `w4 + w2 + w3`
  in one index and `w2 + w3 + w4` in another. `SumCombiner`, the sum of
  `DisjunctionMaxCombiner` and the pivot sum of `block_wand` now add in f64
  and round once. Witness `test_parse_scores_identical_across_layouts` (41
  documents in one segment or two, scores equal to the bit; 4 of 41 differed).
- **`indexed: false` on a `text` or `string` field is reported**, not
  silently ignored: `build_schema` prints one warning per such field, and
  `lucivy_core::handle::schema_warnings(&SchemaConfig) -> Vec<String>` returns
  them. These fields stay indexed. Tests `test_text_field_indexed_false`.
- Ignored measurement test: `test_compare_two_indexes` gains
  `LUCIVY_CMP_DETAIL` (the top 20 of both sides, each document marked as found
  on both sides or one) and `LUCIVY_CMP_ONLY_OUT` (the ids of the documents
  only one side holds).

Lucivy 4.3.9 — 16 November 2026
================================

One fix; the index format is unchanged.

- **Fixed: a filtered search kept the corpus's average field length.** Since
  4.3.7 a search restricted to `allowed_ids` scores with N and the document
  frequencies of the allowed subset (`with_subset_docs`), but the token count
  was the corpus's scaled to N: the average field length stayed the whole
  index's. With documents the filter hides — the closed versions rag3weaver
  keeps — the length normalisation of BM25 moved for every hit (on the code
  index of a repository, 31.6 M tokens of history against 9.4 M visible: 11 of
  15 queries ranked differently from an index of the visible documents alone,
  scores up to 69 % off). The tokens of each field are now summed over the
  admitted documents while their filter is built
  (`AggregatedBm25StatsOwned::with_subset`, `search_dag::view_tokens`), each
  length read at the middle of its field-norm step and the sum corrected by
  the segment's exact total. Ranks now match the subset indexed alone; scores
  within 2e-3 (the subset indexed alone counts its tokens exactly, the view
  estimates them from field norms). Unfiltered searches are unchanged.
- Ignored measurement test: `test_compare_two_indexes`, two indexes that
  should hold the same documents compared by stored content.

Lucivy 4.3.8 — 15 November 2026
================================

Two fixes and an addition; the index format is unchanged.

- **Fixed: merges kept the ids of deleted documents' words.** The `.gmap` of a
  merged segment was the union of its inputs': the global id of a word whose
  every document had been deleted stayed, with empty postings, and nothing ever
  learned it was dead (`merge_segments_dict`). A merge now keeps only the ids
  that still have a live document (`live_ids_of`, a pass over the documents of
  the postings, not their positions). Cost, measured on a 90 000-document copy:
  indexing unchanged (within noise), a compaction of segments carrying
  deletions about 12 % longer.
- **Fixed: a lone segment never dropped its deletions.** Compaction
  (`SuCompactMsg`) only merged groups of two segments or more; a shard reduced
  to one segment kept its deleted documents for ever. A one-segment group is
  now merged when it carries deletions.
- **Added: the dictionary compaction.** `IndexWriter::compact_dictionary`
  rewrites the shard dictionary (sfx v4) over the ids the committed segments'
  `.gmap`s cite: a parent no live document holds is dropped from its key's
  record, a key left without one leaves the FST, a dead text leaves the
  `.termtexts`. No id is renumbered and no segment changes. It runs in the
  segment updater, refused while a merge or a fold runs, a pair is pending or a
  segment is uncommitted.
- **Added: `ShardedHandle::maintain` (lucivy-core).** Purge a list of
  `_node_id`, compact (segments and dictionaries), and get `index_report` before
  and after in one call. A purge of more than `max_purge_ratio` (0.5) of the
  live documents is refused before anything is deleted. `live_node_ids()` lists
  the live ids. On the code index of a repository (`Lucivy_Scope`, 88 471
  documents, 8 809 of them stale): 4.27 GB → 1.16 GB, the dictionary
  513.8 → 400.7 MB.
- **Added: `index_report` (lucivy-core)**: segments with written and deleted
  documents, per text field the count, bytes, size distribution, largest
  documents and exact duplicates, the bytes by family and the index-to-text
  ratio. Read-only.
- **Fixed (cpp): the cache directory of an index on a `BlobBackend` is removed**
  when the `BlobCache` is dropped, also when creating or opening fails.
- Tests write in their own temporary directories, never under a fixed path of
  `/tmp`; ignored measurement tests for the light profile, the cost of a
  filtered search and the anatomy of a dictionary.

Lucivy 4.3.7 — 14 November 2026
================================

One fix: the index format is unchanged.

- **Fixed: a filtered search did not rank like its subset.** A search
  restricted to `allowed_ids` is meant to score as if the index held only the
  allowed documents (`with_subset_docs`): N is the subset's size, the document
  frequencies are counted in the subset. But a reader filtered by
  `set_alive_bitset` kept the whole segment's document count, so the subset was
  sized as the whole index, and the IDF mixed the corpus's N with the subset's
  frequencies: on 100 documents filtered to 10, a hit scored 2.26 where the 10
  documents indexed alone give 0.047, for `term`, `contains`, `phrase` and
  `parse` alike. `set_alive_bitset` now updates the reader's document count.
  The matching documents were always the right ones; only their scores, and so
  their order against other queries' scores, were off.

Lucivy 4.3.6 — 13 November 2026
================================

One addition: the index format is unchanged.

- **New: check an index for words lost before 4.3.5.** `check_dictionary()`
  (Rust: `LucivyHandle` and `ShardedHandle`; Node.js: `index.checkDictionary()`;
  Python: `index.check_dictionary()`) counts the word ids the committed
  segments reference and the shard dictionary no longer knows: the words a
  merge between two commits could lose before 4.3.5. It says whether the index
  must be rebuilt (`needs_rebuild` / `needsRebuild`) and why, in plain words
  (`summary`), with one count per field (and per shard). Read-only: it opens no
  writer and changes nothing. An index without a shard dictionary (sfx version
  other than 4) is reported as not concerned. On the index saved when the
  defect was found it reports 31 862 lost ids in `content` and 480 in `path`;
  on a healthy index, 0. To rebuild: add the documents again to a new index
  with 4.3.5 or later.

Lucivy 4.3.5 — 13 November 2026
================================

One fix. The index format is unchanged, but **an index written by 4.3.4 or
earlier with the shard dictionary (the default, sfx v4) may have lost words if
background merges ran while documents were being added between two commits.
Such an index keeps the loss: rebuild it.** An index written without
background merges, or with a single commit, is not affected.

- **Fixed: a merge between two commits lost the words of the new segments.**
  Starting a merge (from the merge policy, or an explicit `merge`) committed
  every segment in the segment manager, the ones written since the last commit
  included, without folding their texts into the shard dictionary. The next
  commit folds only the segments not committed yet, so it skipped them, and
  their minted words were then deleted as consumed: they were in no dictionary
  generation, while the segments still referenced them. A fuzzy `contains`
  (distance 1 or more) needs a document's text around a match to check the
  edit distance, could not rebuild it, and dropped the document whatever the
  word searched: on a clone of the rag3db repository, "rag3weaver" found 1 229
  files at distance 1 instead of 1 235, and two files were found by no fuzzy
  query at all. An exact `contains` still found such documents through the
  words known elsewhere, but not through a word only they contained.
  Preparing a merge no longer changes which segments are committed; deletes
  are applied to the merged segments only. Merging segments that are not
  committed yet is refused on a shard-dictionary index (`InvalidArgument`:
  commit first), since a merged segment has no word list of its own; the
  merge policy only proposes committed segments. An explicit merge also no
  longer makes durable the documents added since the last commit.

- **Tests.** The tests that compare two searches do it by a stable identity
  (path, `_node_id`, or the document's first line), no longer by
  `DocAddress`, which is only meaningful for the reader it came from; on a
  failure, the playground monotonicity test now names the missing files, the
  hit counts and the segment layout. The Node.js test closes its indexes
  before removing their directory.

Lucivy 4.3.4 — 13 November 2026
================================

Fixes about closing an index and stopping actors: the index format is
unchanged, and indexes written by 4.3.3 or earlier answer as before.

- **Fixed: `close()` returned before its actors were destroyed.** An actor
  acknowledged its shutdown, then was destroyed: `close()` (and
  `Pool::shutdown`) returned on the acknowledgement, so a shard, its writer
  lock and its storage could still be held for a moment after `close()`
  returned. A program that reopened the same index right after closing it
  could find it busy. Each actor now completes only once the actor itself, its
  mailbox and every message still queued to it have been destroyed, even if a
  message destructor panics; `Pool::shutdown` and `close()` wait for that
  completion, and `close()` also waits for the router. New:
  `ActorRef::wait_stopped`.

- **Sends to a stopping actor are refused.** Once an actor's mailbox starts
  closing, `send` and `try_send` return an error instead of queuing a message
  that would be dropped. Admission is a single atomic counter with a closing
  bit, without a lock on the send path: on a microbenchmark of empty messages
  (one actor, one to four producers), sending costs 2.5 to 4 % more on a
  pinned actor and up to 13 % more on a worker actor with one producer.

- **Fixed: stopping a scheduler could hang.** `SchedulerHandle` notified its
  worker threads without holding the queue lock; a worker that had just found
  the queue empty could miss the notification and sleep forever, so the join
  never returned (about once in 100 to 150 stops in a test). The notification
  is now sent under the lock.

- **Behaviour change: shutting down a pool from inside an actor handler
  panics.** Waiting there for the destruction of actors would wait on the
  thread that has to run them. `ActorRef::wait_stopped` returns an error in the
  same situation.

Lucivy 4.3.3 — 11 November 2026
================================

One fix: the index format is unchanged, and indexes written by 4.3.2 or
earlier answer as before.

- **Fixed: a failed `close()` left the index running.** `ShardedHandle::close()`
  returned on the first write that failed (committing the shards, saving the
  router state, closing the shards), before shutting down its thread pools: the
  shard actors stayed on the global scheduler until the process ended, each
  holding its shard and the storage behind it. This happened when the index
  directory had been deleted under a live index, and a host process could crash
  at exit. `close()` now attempts every write, keeps the first error, shuts down
  and joins the reader pool, the router (whose `Shutdown` is now awaited instead
  of fire-and-forget) and the shard pool, marks the handle closed, and only then
  returns the error. A handle whose close failed is as inert as one closed
  successfully.

- **Tests: a corpus test without its corpus is red.** The ground-truth and
  parity tests that read the Linux kernel corpus passed green when it was
  missing; they now fail with the path, the file count found and the recipe to
  rebuild it. `LUCIVY_CORPUS_ABSENT_OK=1` allows the absence by name (the CI
  sets it). No change to the library.

Lucivy 4.3.2 — 7 November 2026
===============================

Fixes only: the index format is unchanged, and indexes written by 4.3.1 or
earlier answer as before.

- **Fixed: an exact passage of a document stopped being found past 42 to 54
  bytes.** A `contains` of a sentence copied from a document did not find it,
  whatever its text, strict or relaxed, on one shard as on four: the chain of
  chunks that spells the query was cut at eight positions. The chain may now
  grow to the length of the query (each position consumes at least a byte, so
  the walk still ends). A 300-byte passage is now found at every length; it
  was missed from 44 bytes (strict) and 56 (relaxed).

- **Fixed: a long fuzzy query cost in O(n²) of its length.** On a sharded
  index, the planner of a fuzzy query counted every substring of the query in
  the dictionary before searching, where only prefixes and suffixes can be used
  at distance 1. A 200-word text searched whole at distance 1, on two documents
  and four shards, took 15.8 s; it takes 96 ms (877 ms → 13 ms at 64 words,
  3.8 s → 39 ms at 128). The planner now prepares only the pieces the search can
  price. At distance 2 and more, a query longer than 64 bytes looks for its
  piece cuts within 16 bytes of the even split instead of everywhere: same
  passages found with two typos (14 of 14, 24 to 300 bytes), 561 → 35 ms at
  300 bytes.

- **Fixed: a typographic apostrophe did not match a straight one.** The
  straight `'` is a separator and the typographic `’` content, so
  « Vue d'ensemble » did not find « Vue d’ensemble », even at distance 1. A
  value with an apostrophe (`'` `’` `‘` `ʼ`) is now searched under both forms,
  at query time: existing indexes benefit without a rebuild.

- **Unknown query keys are no longer dropped silently.** `boost`, `offset`,
  `slop` or a misspelt key were accepted and ignored, and the caller believed
  them applied. They still have no effect, but `query_warnings` now names each
  of them (with what to do instead for the first three), as it does for `terms`
  and `max_expansions`, accepted but never read. Refusing them outright would
  break a caller that sends one today: that is for a minor version.

Lucivy 4.3.1 — 25 October 2026
===============================

- **Fixed: a commit could freeze under concurrent searches.** A shard's
  commit finalizes on a task that holds the writer lock while it waits
  cooperatively for the segment updater; that wait could run, on the same
  thread, another message of the same shard that asks for the lock again —
  an insert, a delete, the fast commit a search sends to see pending writes,
  or the finalization of a second, interleaved commit. The thread waited on
  itself and the shard never answered again (seen by rag3db during a reindex
  read concurrently, three times out of three). One commit at most is now in
  flight per shard: the inserts, deletes, commits and drains that arrive
  meanwhile are deferred and handled when it ends, in their order and ahead
  of anything that arrived after (sent back behind it, a deferred delete of
  an updated document's old version ran after the insert of its new one and
  removed it); a drain is deferred too, or its acknowledgement let the
  caller's next commit run before the deferred inserts.

- **Fixed: a search under concurrent commits could panic and take a shard
  down with it.** BM25 statistics gathered while commits run can come from
  two states of the index — a term seen in 788 documents, a count of 775 read
  a moment earlier — and the inverse document frequency asserted the
  opposite. The panic hit the shard actor running the search: its mailbox
  and deferred writes went with it, so documents disappeared behind commits
  that answered `Ok`, and later commits and searches waited forever. Under
  load, with searches looping during commits, 11 runs out of 80 lost between
  200 and 1 300 documents of 1 550, every one of them after this panic; none
  out of 160 once bounded. The document frequency is now bounded by the count,
  and a search that panics answers an error instead of killing the shard.

- **Fixed: writes to a shard without a writer were dropped silently.** An
  insert sent to a shard whose writer had been closed was thrown away, a
  delete skipped, an error from `add_document` ignored, and `add_document`
  then `commit` returned `Ok`. The shard now keeps every write it could not
  apply, and the next commit still makes the writes that did apply durable,
  then returns an error with the count and the first three.

- **Fixed: dropping an index lost the writes still queued.** Closing commits
  — `close()` always did, and the bindings say so — but dropping the handle
  without `close()` closed the shards directly: what the shard actors had
  already applied was committed, what was still in their mailbox was lost.
  With 500 documents added right before the drop, 377 to 381 of 501 came
  back on reopen. The drop now goes through `close()`, queued writes
  included. The Python test that expected a dropped index to lose its
  uncommitted document (it passed by timing) now expects it to keep it.

- **The playground starts its engine only on a cross-origin isolated page.**
  GitHub Pages sends no COOP/COEP headers; the page's service worker adds
  them, but only to a page it controls, and after a hard reload it did not
  always reload the page: the threaded engine started anyway and failed with
  `DataCloneError` (SharedArrayBuffer transfer). The page now waits for that
  reload, reloads once itself if it does not come, and says so if isolation
  still fails.

Lucivy 4.3.0 — 14 September 2026
================================

- **A segment's dictionary pair is named for what it is.** With the shared
  dictionary, a segment writes next to itself the texts it minted first and
  the suffix FST over them, for the commit's background fold to merge into
  the next generation. They were `<uuid>.<field>.newtexts` and `.newsfx`
  ("new" said when, not what); they are `<uuid>.<field>.minted.termtexts`
  and `.minted.sfx` now. Every reader — the dictionary, the fold, the
  inventory the garbage collector keeps, the snapshot, the sync — still
  opens the old names, so an index written by 4.0 to 4.2 with pairs pending
  (a writer that did not close cleanly) folds as before. The one thing 4.2
  cannot do is fold the pairs a 4.3 writer left pending after a crash; a
  cleanly closed index has none.

- **The pending texts are probed before the FST parts.** A text minted since
  the last fold is in no part yet, and a lookup walked every part — up to 8
  generations and 64 pairs — before asking the pending table: 6.6 M such
  lookups on the kernel. One hash probe under the stripe's lock first, when
  the Bloom filter says maybe. Whole kernel: FST walks 68 → 38 s of CPU,
  lookups 175 → 157 s, wall within noise (the writers are the plateau);
  `pending` now also counts the stale entries a fold has not forgotten yet.

- **Fixed: relaxed matches that ended inside a multi-byte character.** `de`
  with relaxed separators reported `D\n,,“` on the kernel (six spans over 8.2 M,
  every one a letter, separators, then a non-ASCII character), none of them
  an occurrence. Two causes, both fixed at indexing and at query time. A
  word's content overlap — the first two bytes of the next word, which lets
  a relaxed query cross the boundary — came from the word *after* the next
  one when the next word's first character did not fit in two bytes
  (`“underscan`, `文件`), so the entry `den` claimed an adjacency the text
  does not have; the overlap is now empty in that case, as for the last
  word of a value. And a chain whose previous position had no overlap to
  check the remainder against continued into any word *containing* the
  remainder: the anchored candidates of the word partition are now the words
  that start with it. Test `test_relaxed_multibyte` (the kernel's three
  shapes, their ASCII twins, every layout); the whole kernel's `de` relaxed
  is exact. Indexes written before carry the wrong overlap in those words
  until they are rewritten: the query-side fix alone removes the false
  spans on them.

- **Fixed: a segment small against a candidate list lost the repeated
  occurrences of a needle inside one token.** The `.gmap` cut of a shard-wide
  candidate list (dictionary indexes, since 4.0) has three strategies; the
  one for a segment holding few of the list's ids kept one item per id, and a
  list holds one item per (ordinal, suffix) — `0xdedede00` for `de` is three
  items of one id. Whether a segment took that branch depended on its size
  against the list, so the same corpus answered exactly at 16 writer threads
  and lost 3 spans of `de` over 7.9 M at 24 (and 33 in relaxed mode). Every
  item of a repeated id is kept now; unit test on the three branches; the
  whole kernel at 24 threads answers exactly. Found on 13 September at night
  while measuring writer threads — one more reason every shape change
  replays the query panel.

- **The suffix collector allocates per token, not per occurrence.** Every
  word of every value pushed a word entry with two `String`s (the FST builder
  deduplicated them afterwards), grouped its chunks through a `BTreeMap` with a
  `Vec` per word, and formatted a `String` per chunk; a per-ordinal
  `content_overlap` was computed, cloned and never read. One entry per
  word-stripped ordinal now, ranges instead of maps, reused buffers, the dead
  field gone. Whole kernel 39 → 35 s, same segments, same ids, same query
  results; single-threaded, 3 000 files 2.6 → 1.8 s. One visible change on
  disk, for the better: a word followed by different separators is one
  ordinal, and its FST record now carries the first occurrence's separator
  length — the one `.termtexts` records — instead of whichever the builder
  saw last.

- **The commit no longer stops the world to forget its pending texts.** With
  the shard dictionary, the texts a writer minted since the last fold live in
  a pending table until a commit names their segments' pairs; forgetting them
  was a `retain` over a map keyed by `String`, millions of `String` drops, and
  a set of every folded id read back from the segments — 6.7 s of the whole
  kernel's 48, on the serial path where the main thread waits and one pool
  thread works. The table is now kept by commit epoch (keys in an arena, one
  hash table per epoch and stripe): `prepare_commit` turns the epoch before
  any writer flushes, and once the commit has named its pairs every earlier
  epoch is dropped whole. Whole kernel: 48.2 → 39.9 s (with the group index
  below), same segments, same ids minted, same query results; the commit's
  naming step 6 731 → 63 ms. Found with `benches/gdb_timeline.py`, the pool's
  utilization over time from the gdb samples.

- **A derived group index next to every dictionary generation
  (`dict-<g>.<field>.pidx`).** A parents record of many overlap groups was
  read group header by group header until the wanted one: on the kernel's
  largest generation 10 306 records hold 256 groups or more (40 M of its
  73 M parents), and the most frequent texts are exactly those. The new file
  keeps one checkpoint per 16 groups of every record over 16 groups (13 bytes
  each: overlap, header position, previous first ordinal); a lookup binary
  searches the record and the checkpoints, then reads at most 16 headers and
  stops at the first overlap past the one it wants. Written by the compactions
  and folds as they write the table (compaction time unchanged, output
  byte-identical), 2.5 % of the `.sfx`, +0.5 % on the kernel index. A
  generation without it — an index written before 4.3 — is read as before,
  the index rebuilt in RAM, and gains the file at its next compaction; a
  4.2 reader ignores it (the container format does not change). Whole kernel,
  same machine state, 4.2.0 rebuilt beside: parents decoding 52 → 23 s of
  CPU, FST walks 96 → 69 s, wall 48.2 → 47.4 s, same segments, same query
  times. Not an option. `docs/13-09-2026/07-indexation-profil.md` § 5 sexies.

Lucivy 4.2.0 — 13 September 2026
================================

- `lucivy-fst` 0.1.1 (the FST fork): `MapBuilder::with_registry`, the node
  registry's size, which `ld-lucivy` 4.2.0 needs. The release workflow
  publishes it first, and a re-run skips every version already on PyPI, npm
  or crates.io.

- **Up to 16 indexing threads.** The writer used at most 8; it now follows
  the cores up to 16, with the postings heap and the suffix collector's
  budget expressed **per thread** (25 MB and 128 MB natively, as before per
  thread) so that segments keep their size as the thread count grows. On a
  24-core machine the whole kernel indexes in 48 s instead of 59, the same
  peak memory, 308 segments instead of 263 and equal query times on the
  comparison panel; an 8-core machine sees no change; the browser keeps its
  single thread. `LUCIVY_WRITER_THREADS`, `LUCIVY_WRITER_HEAP` and
  `LUCIVY_SFX_HEAP` still override. With the day's other changes the kernel
  goes from 97 s to 48; the whole Linux 2.6.0 tree from 23 s to 9 natively,
  and from 41 s to 35 in the browser, on its one thread, from the cache and
  the compaction alone. The engine comparison was regenerated on the pinned
  kernel (`docs/compare-engines-2026-09-13.md`): the four lucivy layouts index
  in 46-51 s, sizes and query times unchanged.

- **Compacting the shard dictionary: 8.4 → 2.6 s on four kernel generations,
  the same bytes out.** The merge sorted and deduplicated the parents of a
  key held by several generations before the encoder sorted them again —
  nothing can repeat across generations, their ids are disjoint — and that
  was 40 % of the pass. The rest is now a pipeline: the union of the input
  FSTs, two encoders, and the writer (FST insertion, serial by nature),
  batches over bounded channels, one allocation per batch instead of one
  per key (with one per key the threads spent a quarter of the time on the
  allocator's lock). The browser build runs the same stages in sequence.
  `LUCIVY_FST_REGISTRY` sizes the FST builder's node registry for
  experiments (a larger one shrinks the FST and slows the build).

- **Indexing the whole kernel: 97 → 66 s, same index.** Profiled for the
  first time since the deferred fold (13 September, a gdb-based sampler,
  `benches/gdb_sample.sh`): from the third commit on, every commit of 10 000
  files folded the shard dictionary on the caller's thread because it named
  more pairs than `LUCIVY_DICT_MAX_PENDING` allowed (16) — 25 s of the 97 —
  and the collector threads spent 190 s of CPU walking every live part's FST
  for texts that existed (46.9 M walks of 4.1 µs). Two changes: the pending
  cap defaults to **64** (the folds stay in the background; the lookups are
  no slower), and a **shared, lock-free cache of found ids** in front of the
  walks — a fixed table of atomic pairs, two slots per hash, whose every hit
  is verified against `.termtexts` before use, so torn or stale entries can
  never hand out another text's id (64 MB per index natively, 4 MB in the
  browser). 71 % of the walks gone; 30 000 files 19.5 → 14.5 s. The id
  counter is atomic instead of a mutex per mint, and the collector interns
  without allocating a key (neutral in time, half the interning memory).
  Nothing changes in the files: same documents, same spans, same scores.

- **Reading the documents of a hit list: nothing read unless asked, and read
  in parallel when it is.** Every binding (Python, Node, C++, the browser) and
  `ShardedHandle::search_with_docs` fetched the whole stored document of every
  hit — decompressing its block — just to read `_node_id`, a fast field, even
  when the caller had not asked for the fields. Measured on the pinned kernel,
  `mutex_lock`, 5 202 hits weighing 147 MB of text: 114 ms of fetch for 1.6 ms
  of fast field. Now `_node_id` comes from the fast field and the documents are
  read only for `fields: true`, through `ShardedHandle::fetch_docs`: sequential
  under 64 hits, one scheduler task per shard and segment above (luciole, never
  raw threads — the browser build keeps its single pool). The same 5 202
  documents: 114 → 15 ms in a fresh process, 14 → 7.5 ms warm; a top-200 costs
  0.6 ms. Same documents, same order, same fields (`test_fetch_docs`). The
  document store itself is untouched: LZ4 blocks of 16 KB, and a document
  larger than its block is its block — the cost of a fetch is the text it
  decompresses, nothing else (`docs/13-09-2026/06-document-store.md`, bench
  `bench_docstore_fetch`).

- **The byte spans are only built when someone asks for them.** The prescan
  always materialised one `(document, from, to)` triple per match and cached it,
  whether or not a highlight sink was attached — `de` on the kernel built 7.9
  million of them for a caller that wanted documents. It now builds them only
  when a sink is there (`highlights: false`, already the default of every
  binding, is what asks for documents alone). Measured on the pinned kernel
  (101 373 files): `de` 574 → 442 ms with the shared dictionary and **337 → 190
  ms without positions**, `ude` 87 → 77 ms, `mutex_lock` 13 → 12 ms — the same
  documents and the same counts, since the term frequency counts the matches,
  not the spans. Nothing new in the API: what was already the default is now
  honest. `V3_SPANS=0` forces them off, for measuring.

Lucivy 4.1.0 — 13 September 2026
================================

- **`positions: false`: an index without positions, half the size.** An
  option of creation, in every binding — Python `Index.create(...,
  positions=False)` and `create_with_blob_store`, Node `Index.create(path,
  fields, { positions: false })` and the `BlobIndex` option `positions`, C++ and the browser in the schema
  object. The postings keep each token's documents and term frequencies
  (`SFP6`, `WSP6`) instead of its positions, and `.posmap`, `.word_pos_map`
  and `.sibling_v3` are not written. The whole Linux kernel (Linux 7.2,
  101 141 files, 941 MB of text): **5 289 MB → 2 603 MB, ×2.77 the text**
  (−37 % on 10 000 files, −41 % on 30 000: the gain grows with the corpus).
  A query takes its candidate documents from the index — the FST phase reads
  no position — and verifies every one on the stored text with the ground
  truth's own definitions: same documents, same spans, same scores (the
  ground-truth panel 10/10 on 10 000 files, 30 000 and the kernel;
  `test_positions_off`; the Python, Node and C++ binding tests). Literal
  queries cost more as they find more documents — each is read again for its
  positions: ×2-3 on the kernel, 27-56 ms — and so does a fuzzy query whose
  pigeonhole piece is common (×4); a regex (×0.09), a fuzzy query at two edits
  (×0.45) and the two-character `de` (100 166 documents, 7.9 M spans, ×0.5)
  are faster. Every text field must be stored (the default); excludes `derived_in_ram`.
  Fixed at creation; an index created with it cannot be searched by 4.0.x (it opens, and every search fails: `sfxpost: invalid V2 format`).
- **Node: `Index.create(path, fields, { positions: false, shards: 4, … })`** — the
  options as one object (`IndexOptions`, typed) in place of the positional
  arguments after `fields`; giving both is refused. The positional form stays.
- **`stored` left out means stored** for `positions: false`: the check refused a
  text field without an explicit `"stored": true`, while the index stores such a
  field by default; only `"stored": false` is refused now.
- **Playground `?nopos`**: the page's index built without positions. Checked in
  Chrome with the WASM build: 2 000 kernel files 268 → 174 MB, 10 000 files
  1 052 → 638 MB (indexed in 37 s instead of 43, memory peak unchanged, the
  merges past 2 000 documents fine); the 21-query parity panel returns the same
  counts, top 10, scores and spans on both indexes, except equal scores ordered
  otherwise and spans the default index returned twice (the fix below).
- **Fix: one occurrence, one span (default index, relaxed mode).** A needle
  that ends a word cut into chunks — `lock` in `superblock`, chunks `super` +
  `block` — was found twice by the literal phase, through the word's entry and
  through its last chunk, with the same bytes; the deduplication was keyed by
  position, so both stayed: the span came back twice and counted twice in the
  term frequency (so in the BM25 score and the order). 542 duplicated spans for
  `lock` and 68 for `init` over 10 000 kernel files; present since the v3
  engine, 4.0.2 included. Found by comparing the default index with the index
  without positions, which verifies on the stored text and never had it. Now
  one entry per occurrence, keyed by its bytes. The ground-truth harness
  compared spans as sets and could not see a duplicate: it counts them as
  extra spans now — the full panel is 10/10 on 10 000 files in the three
  layouts (dictionary, without positions, v3). Test `test_relaxed_duplicate_spans`;
  `de` +4 % (27 ms against 26).
- **`fuzzy_spans_long`**, the bit-parallel last row (Myers) and a windowed
  Jaro-Winkler: the same occurrences as the full matrix, in memory linear in
  the text — a stored value can be megabytes long.
- **CI: one definition of green.** `ci.yml` runs on every push to `main` and to
  a release branch and on every pull request to `main`, and now runs the whole
  `lucivy-core` suite, `lucivy-cpp`, the Python test suite and every Node test
  file (before: smoke scripts, and the core suite only at the tag); `build.yml`
  builds the five platforms and the wasm package on pull requests; `release.yml`
  calls both before publishing instead of carrying its own copy (`checks`).
- The ground-truth harness: `V3_POSITIONS=0`; `V3_DIAG_STORED=1` traces, per
  segment, the candidates and the stored text read.

Lucivy 4.0.2 — 6 September 2026
================================

The 4.0.1 engine plus one fix in the blob store directory, found by the
release workflow's own `checks` job on a README push.

- **Blob store: a store outage no longer leaves a stale lock file.** The
  blob directory wrote every file to its local cache before saving it to
  the store; when the save of `.lucivy-meta.lock` failed (the store down
  during a commit), the cache file stayed behind with no guard to delete
  it, and every later lock acquire waited its 10 s of retries and failed
  with `LockBusy` — the next commit after the outage failed on its `gc`
  node. Seen as a flaky `lucivy-cpp` test (about one run in two, natively
  and in CI). Lock files are process-local and now never go to the store,
  and a regular file whose save failed is removed from the cache too, so
  that it neither reads as existing nor blocks its own name. Test
  `store_outage_leaves_no_lock_file_and_no_half_written_file`.

Lucivy 4.0.1 — 6 September 2026
================================

The 4.0.0 engine, republished honestly. The `v4.0.0` tag was pushed while
the CI of the same commit was red: `clippy -D warnings` (doc comments
missing on the new indexing counters, a needless `mut`, two `let … else`
that `?` writes better, an `IndexSettings` filled after `default()`) and
the lib tests compiled without the default features (a compaction bench
opened a `MmapDirectory` without the `mmap` feature guard). Nothing of that
touched what 4.0.0 does; all of it is fixed here, and `release.yml` now has
a `checks` job — clippy, the lib tests with and without default features,
`lucivy-core`, `lucivy-cpp` — that every publish job depends on: a red CI
no longer publishes.

Lucivy 4.0.0 — 6 September 2026
================================

- **4.0 opens your 3.0.x indexes; 3.0.x does not open 4.0 indexes; the first
  commit in 4.0 converts an index for good.** Every reader still opens the
  3.0.x layouts (postings with byte spans, `PMP3`, containers 3 to 6), and
  a segment written by 3.0.8 answers exactly what 3.0.8 answered: checked
  by `lucivy_core/tests/test_compat_308.rs` on a fixture the published
  3.0.8 wheel built (one shard and two shards, 18 documents, a panel of 14
  query kinds with the wheel's own answers) — same documents and spans,
  then new documents, a commit, a compaction merging the 3.0.8 segments
  into current-layout ones, a reopen: nothing lost, every span in place.
  Checked once more before release with a 10 000-file kernel index built
  by the `main` branch's 3.0.8 code (160 segments, `.bytemap` layout,
  1 133 MB): 4.0.0 reopened it without rebuilding and answered the whole
  ground-truth panel exactly, Jaro-Winkler included (10/10, spans against a
  scan of the files). A 3.0.x binary refuses the new layouts (`SFP5`, `WSP5`, `PMP4`, `.sfx`
  container 8), so an index touched by 4.0 cannot go back.

- **`shared_dictionary: true` at creation** (`sfx_version` 4): each distinct
  token text is stored once per shard instead of once per segment — about
  20 % less disk and RAM (Linux kernel: 30 000 files 1 659 → 1 327 MB,
  93 983 files 7.3 → 5.6 GB), same counts, spans and scores, queries ×0.8 to
  ×1.6 at cold cache. Exposed in every binding: Python
  `Index.create(..., shared_dictionary=True)`, Node
  `Index.create(path, fields, shards, true)` / `BlobIndex` option
  `sharedDictionary`, C++ and browser `"shared_dictionary": true` in the
  schema object. **The default since 4.0.0** — decided on 6 September once
  indexing came down to ×1.5 and the regex on the whole kernel measured
  240 ms: `shared_dictionary: false` (Python `shared_dictionary=False`,
  Node `sharedDictionary: false`) keeps a suffix FST per segment (indexing
  ×1.5 faster, an index 23 % bigger). Fixed at creation; an existing index
  keeps the version its `meta.json` says. A 3.0.x binary does not read a
  dictionary index. One thing the per-segment layout still does better: a
  **lazy blob-store open** stays lazy on every file, whereas a dictionary
  index reads its `dict-*` files (the shard's FST and texts, most of the
  index) whole at open — the segments' postings stay lazy.
- Index format v4 on the branch: `.sfx` container version 8, ordinals on 28
  bits, block-coded offset tables (`SFP4`, `WSP4`, `SIB4`, `.termtexts`
  layout 3), `.gmap` layout 2. Every reader still opens the previous layouts.
- **The postings no longer store byte spans** (`SFP5`, `WSP5`): a chunk
  posting is a position, a word posting its first and last positions (plus,
  for the tail entry of a word over 264 bytes, its offset within its chunk).
  The byte offset of a position derives from the `.posmap`, which now
  carries one byte checkpoint per sixteen positions (`PMP4`), and the
  tokens' lengths (`own_len`, termtexts META); a token's span is its
  content length. Checked entry by entry against the stored spans of the
  whole Linux kernel before the change (167 M chunk and 137 M word postings,
  no disagreement), then by the ground-truth panels (counts and spans
  against a grep of the disk) after. Spans were 37 % of the postings and
  15 % of an index; the checkpoints cost 0.25 B per position. A segment
  written with spans is still read, and its spans still used. Query
  resolution works in positions end to end; the spans of the matches that
  are kept are placed once, from the posmap.
- **`derived_in_ram: true` at creation**: the three derived sidecars of a
  segment (`.posmap`, `.word_pos_map`, `.sibling_v3` — a third of the index
  on disk) are not written; they are rebuilt in RAM, byte for byte, when
  the index is opened or reloaded (segments in parallel, only the new ones
  — never at query time). Same answers. Linux kernel: 4.9 → 3.3 GB on disk
  (3.9× the text); opening pays the rebuild (1.8 s for the 253 segments of the kernel, 43 ms with the files; 286 ms against 21 on 30 000 files), queries run as
  before; the rebuilt structures are resident in RAM where a mapped file
  costs only what a query touches. Off by default. Python `Index.create(..., derived_in_ram=True)`, Node
  `Index.create(path, fields, shards, sharedDictionary, derivedInRam)` /
  `BlobIndexOptions.derivedInRam`, C++ and browser `"derived_in_ram": true`
  in the schema object.
- **Indexing with the shared dictionary costs ×1.5 instead of ×2** (Linux
  kernel 131 → 107 s, v3 56 s; 30 000 files 32 → 23 s). Each segment writes
  the suffix FST of the texts it minted (`.newsfx`) next to their texts; a
  commit names those pairs as pending parts of the dictionary
  (`SfxDictionaryMeta::pending_segments`) and returns; a background task
  merges them into the next generation in streams, compacts, swaps the
  live dictionary and has `meta.json` rewritten; the pairs are deleted once
  no `meta.json` names them. **A search waits for that merge by default**
  (`dictionary_wait`, Python `Index.create(..., dictionary_wait=True)`, Node
  `dictionaryWait`, `"dictionary_wait"` in the C++ and browser schema
  object; `LUCIVY_DICT_WAIT=0` to measure the window: 3 → 20 ms on the
  kernel panel), so that a query's cost never depends on when it runs;
  closing a writer waits for the merge and its `meta.json`. Snapshots and
  deltas carry the pending pairs. Past `LUCIVY_DICT_MAX_PENDING` (16) pairs
  a commit merges synchronously; `LUCIVY_DICT_SYNC_FOLD=1` always does — the
  default in WebAssembly, where the background merge gains no time and the
  per-segment FSTs raised the memory high-water mark (2 023 → 2 279 MB on
  Linux 2.6.0), so the browser keeps the previous commit path. Also: a
  Bloom filter over the collector keys in front of the FST walks (97.5 % of
  the walks for texts never seen skipped; rebuilt from `.termtexts` when a
  writer reopens an index), `.termtexts` readers opened once per field
  instead of once per token, the pending texts in 16 lock stripes, and
  `LUCIVY_VERBOSE` counters for the whole path.
- **Jaro-Winkler reports every occurrence, and is verified.** The
  `fuzzy_metric: "jaro_winkler"` path kept one occurrence per candidate
  window — the best substring (`best_window`) — so two occurrences in one
  window lost one, and what was reported depended on how the index cut its
  windows: the ground-truth panel showed those rows as "not verified". Now
  one definition, shared by the engine and its ground truth
  (`suffix_fst::briques::jaro_winkler::jaro_spans`, as `fuzzy_spans` is for
  Levenshtein): a candidate is a substring within `distance` chars of the
  needle's length, at least `min_similarity` similar, **and within
  `distance` edits** (the recall the candidate generation guarantees);
  overlapping candidates form a group, each group yields its most similar
  substring. The panel's `jw1` row is now compared to a scan of the files
  like the others: 10 000 kernel files, 228 documents, 876 spans, exact; the
  whole kernel (93 983 files), 5 196 documents, 18 824 spans, exact, 73 ms.
- **Playground**: twelve corpora at the prompt (`index mdn|linux|go|godot|
  typescript|postgres|cpython|redis|git|curl|sqlite|nginx`, described in
  `playground/corpora.json`, built by `tools/build_corpus.py` and by the
  Pages workflow); the prompt is `$ lucivy ` with `search`, `index`, `open`,
  `drop`, `list`, `help`; a commit every 8 MB of text (`?commitmb`) as well
  as every 2 000 files, which bounds the memory peak by the segment size
  (Godot 3.3 → 1.8 GB); the tar reader handles long names (ustar prefix,
  GNU `L`, PAX `x` — 9 736 of TypeScript's 39 044 files were silently
  lost); `Lucivy.dropIndex(path)` deletes an index through the worker
  (WASMFS caches what it mounted; a `drop` then `index` of the same corpus
  failed with `I/O error (os error 29)`). `derived_in_ram` in the browser:
  −26 % of OPFS on the kernel but +524 MB at the indexing peak, so `?ram`
  is an option, not the default.
- **`benches/compare_engines.sh`**: one command against Elasticsearch 8.19
  (standard, and trigrams + `wildcard`) and tantivy 0.25 (default, and
  `NgramTokenizer`) — size, indexing, nine queries verified by a scan of
  the files, the questions the others cannot ask, the price of positions;
  report in `docs/compare-engines-2026-09-05.md`.
- **Fixed: the tail entry of a very long word pointed at the wrong
  position.** A word of more than 264 bytes (a line of Chinese, no separator
  inside) gets a second entry for its last bytes; when the word's trailing
  separators spilled into a chunk of their own, that entry's `first_position`
  was the separator-only chunk while its `byte_from` was the chunk before.
  Three occurrences in the 137 million word postings of the Linux kernel
  (its Chinese translations), found by a new consistency check
  (`postings_measure::byte_spans_are_derivable`) — the byte spans, hence the
  highlights, were right; the position, hence `.word_pos_map`, was off by one
  chunk. `preload()` in the browser now reports `merge_wait_ms`, the time
  spent waiting for background merges before reading (70 s after sixteen
  commits of 1 000 kernel files, against 4 s of reading), and the playground
  says so instead of "loading into memory".
- **Fixed: `memory_status()` took a second in the browser.** It re-counted
  the index's bytes by opening every file of every shard on OPFS at each
  call (1 700 files, 0.8 to 1.3 s) instead of using the per-shard count
  `residency()` already memoizes against the segment list. The playground
  calls it after every search to show the truncation flag, and the worker
  serves messages in order, so the next keystroke's search waited behind it:
  the same query showed 60 ms once and 400 ms the next time. Now 6 to 9 ms,
  and the page's time matches the engine's to the millisecond.
- **Browser: two background merges at once for a shared-dictionary index.**
  The browser ran one merge at a time since a v3 merge rebuilds a segment's
  FST in RAM and four at once exhausted the 4 GB address space. A
  dictionary-mode merge rebuilds no FST: measured on 15 440 kernel files in
  4 shards, two or four merges at once left the wasm memory high-water mark
  unchanged (2 539 MB) and cut the wait before the index could be served
  from 74 s to 4 s. `mergeConcurrency` (`--merge-concurrency=N`) forces a
  value for either kind of index; `memoryStatus()` now reports `heap_bytes`,
  the wasm memory high-water mark.
- **Dictionary compaction as a merge of streams.** Past
  `LUCIVY_DICT_MAX_GENERATIONS` (8) live generations, a commit used to read
  every text of the dictionary into RAM and rebuild one FST from all of them
  (Linux kernel, 22.5 million ids: 48 s and 12.8 GB of RAM, at every eighth
  commit). It now merges the smallest generations — enough to halve the
  count — by walking their FSTs together, copying the records of keys held by
  one file byte for byte and merging the others, the output FST streamed to
  disk (`suffix_fst/dictionary_compact.rs`): the same kernel merge takes 19 s
  and 229 MB, and produces byte-identical files. A leftover generation file
  from a crashed commit no longer blocks the next one.

Lucivy 3.0.8
================================

Incremental sync reaches the browser, the path bug that was quietly breaking
snapshot export with it, and the wasm package is finally built by CI. Every
crate and binding ships as **3.0.8**.

- **`lucivy-wasm` is built and published from CI**, on the same tag as
  everything else. It was the one artefact produced on a maintainer's machine
  — not reproducible from a tag, and the only package still needing a one-time
  password. The job pins emsdk 6.0.8, takes a nightly with `rust-src` for
  `-Z build-std`, runs `build.sh` unmodified, and refuses to go on unless the
  output starts with the wasm magic number: a failed link leaves a file that
  exists and weighs something, so checking for a non-empty file proves nothing.

- **A created index kept the wrong path**, and it broke three entry points.
  `lucivy_create` stored the caller's bare path in its context while the index
  was created at `/opfs/lucivy/<path>`; `lucivy_open` stored the prefixed form.
  So every wasm entry point that reaches for files through `ctx.index_path` —
  `lucivy_export_snapshot`, `lucivy_export_sharded_delta`,
  `lucivy_apply_sharded_delta` — looked under `/name` for an index living at
  `/opfs/lucivy/name`. **Snapshot export failed on any index created in the
  session**, reported by the worker as "index may have uncommitted changes",
  which is the message for a null return and not what actually went wrong. An
  index reopened through `lucivy_open` was unaffected, which is why the
  playground never tripped over it.
- **Incremental sync is reachable from the browser.** `shardVersions()`,
  `exportShardedDelta(clientVersions)` and `applyShardedDelta(data)` on
  `LucivyIndex`. The three C entry points had been compiled into the wasm and
  listed in `EXPORTED_FUNCTIONS` from the start, but nothing above them called
  in, so a browser client could only ever take a whole snapshot — which is what
  makes syncing a growing server index to a browser impractical, and the case
  the delta formats exist for. Pinned end to end by
  `playground/test_delta_sync.mjs`: a client bootstraps from a snapshot, the
  server moves ahead, the client asks with its own versions, applies what comes
  back, and then answers the same query with the same hits. An up-to-date
  client gets 209 bytes.
- `build.sh` now copies the JS layer to `playground/js/`, not just the wasm to
  `playground/pkg/`. The two were kept in sync by hand and diverged for an
  afternoon, so the playground exercised an older binding than the one about to
  be published — exactly what the playground is there to catch.
- `.gitignore` had no `node_modules` rule at all, which is how
  `bindings/nodejs/node_modules/@napi-rs/cli` came to be tracked.

Lucivy 3.0.7
================================

**A relaxed fuzzy search was losing documents.** One fix, and the harness that
found it. Every crate and binding ships as **3.0.7**.

- **`auto` could pick a candidate generator that cannot see across token
  boundaries.** Fuzzy candidate generation has two implementations and a cost
  estimate chooses between them. The `pivot` one resolves candidates from
  trigram postings, and those exist only *inside* a token's chunks — so an
  occurrence whose trigrams shared with the query all straddle a separator has
  no posting, is never proposed, and **its document is not returned at all**.
  Not a missing highlight: a missing result, silently. As an index grows the
  estimate tips towards `pivot`, so the loss only appears at scale — measured
  on the Linux kernel, `kvaser_usb_leaf.c` answered exactly on its own and lost
  four of its five occurrences among thirty-one files, and a document whose
  only near-match crosses a boundary came back as zero hits. `auto` now refuses
  `pivot` whenever separators are relaxed, which is a property known before the
  search runs rather than a risk guessed from the data; with strict separators
  the occurrence lies inside a token by definition and the estimate decides as
  before. Present since 23 August (`9866bc1`), shipped in **3.0.2 through
  3.0.6**. It cost nothing to fix: on 93 605 kernel files the correct path was
  already the faster one — `schdule` at distance 1 went 238.1 ms → 223.8, and
  `regsiter` at distance 2 990.0 → 878.9.
  Pinned by `fuzzy_finds_an_occurrence_that_straddles_tokens`, which fails on
  the old path with the count it lost.
- **A demo panel that verifies what it measures**
  (`v3_ground_truth_demo`, ignored). The bug above was invisible to
  `bench_sharding`, whose every row reports "20 hits" because 20 is the result
  cap: it timed an answer nobody had checked. The new panel is the ground-truth
  harness pointed at a whole kernel tree — each row compares the engine's
  documents *and* its byte spans to a naive scan of the files on disk, and
  prints how long that scan took, which is the honest baseline for what the
  index buys. On 93 605 files, idle machine: `mutex_lock` 5 145 documents and
  20 797 spans exact in 137 ms against 8 678 ms of scanning, `sched` as a
  substring 9 327 documents and 53 336 spans in 78 ms, `regsiter` at distance 2
  **267 348 spans exact** in 879 ms, `spin_lock_[a-z]+` 24 368 spans in 180 ms.
  Nine rows verified, zero failures.
- **Jaro-Winkler rows are timed, never verified, and say so.** The panel has no
  reference for that metric: on the Levenshtein path the engine returns every
  span of a candidate window, so a naive scan is comparable span for span; on
  the Jaro-Winkler path it returns the single best substring of each window, so
  what it reports depends on how the index cut the text into windows. A scan
  answering "every substring above the threshold" would disagree by
  construction. Those rows print `n/a` and `NOT VERIFIED`, and count as neither
  pass nor fail.
- Diagnostics: `V3_DIAG_FUZZY_MAX=n` (`0` for all) uncaps the rejected
  candidates `V3_DIAG_FUZZY` prints — five is enough to see the shape, never
  enough to answer "was this occurrence a candidate at all", which is the only
  question worth asking when a span is missing. The summary line also reports
  how many chains fell below the pigeonhole threshold. The ground-truth harness
  now prints the **path** of a missing span, not only its index in the walk:
  the same `doc=N` is a different file from one run to the next.

Lucivy 3.0.6
================================

Two items of the shared-index specification written by the rag3weaver
session (`docs/26-08-2026/…`): the federated mode now takes the same path as
a normal search, and a sparse commit can no longer be cut in half. Then the
sparse index became a list of segments, and its filter nearly free. Every
crate and binding ships as **3.0.6**.

**Compatibility.** `sparse.mmap` moves to format version 3. Versions 1 and 2
still open and are converted by the next commit, so upgrading is transparent
— but the reverse is not: a **3.0.5 binary cannot read an index written by
3.0.6** (`unsupported version: 3`). Nothing else in the release changes a
format; the full-text index, the snapshots and the deltas are untouched.

- **A federated search goes through the search DAG.**
  `search_with_global_stats` — the mode where each node exports its
  statistics, a coordinator merges them, and every node then scores on the
  federation's corpus without anything being copied or mounted — was a
  sequential loop over shards and segments that collected **every** matching
  document into one `Vec` before sorting and truncating: no parallelism, no
  bounded top-k, no `allowed_ids`, no memory batching, and a footprint
  proportional to the number of matches. It now calls the same
  `search_internal` as `search()`: shards in parallel, top-k bounded per
  shard, an index too large for memory streamed shard batch by shard batch,
  and the highlight repair pass. The merged statistics travel to
  `BuildWeightNode` through `DagOpts::global_stats`, where they replace the
  local aggregate and override the document frequencies the local prescan
  counted — the prescan still runs, it is what fills the cache the scorers
  replay.
- **`search_filtered_with_global_stats`** — the pre-filter of
  `search_filtered` under the federation's statistics: the allowed ids decide
  which documents are visited, the statistics how they score. It came for
  free once the mode joined the DAG, and it reaches every binding: Python and
  Node take an `allowed_ids` / `allowedIds` argument on
  `search_with_global_stats`, C++ gains
  `search_filtered_with_global_stats`, and the wasm export takes the id array
  the other filtered search already took.
- Pinned by `test_federated_search.rs`: the union of what two nodes return is
  what one index holding every document returns, **and a document scores the
  same** on its node as in that single index (never asserted before), for
  substring, cross-token, relaxed-separator, fuzzy, regex and boolean
  queries; a filtered federated search is the federated one intersected with
  the allowed ids; the top-k is the k best.
- **A sparse commit is atomic, and its file carries a checksum.**
  `sparse.mmap`, `vectors.bin` and `dims.bin` were written straight onto
  their destination (`File::create`, `fs::write`): an interrupted commit — a
  crash, a full disk — left a truncated index that opened without
  complaining and answered from what was left. They are now written to a
  temporary, flushed, synced and renamed over the destination, with the
  directory synced too. `sparse.mmap` gains a **CRC-32 footer** (format
  version 2; version 1 still opens), `open` checks the length its own
  headers describe, and `MmapPostingData::verify_checksum` (or
  `LUCIVY_SPARSE_VERIFY_CRC=1` at every open) recomputes the checksum.
  Pinned by `test_mmap_durability.rs`.
- `_sparse_config.json` carries a `version` and no longer refuses unknown
  fields: it had `deny_unknown_fields` and no version, so the day a field was
  added the previous release could no longer read the file. A newer version
  is now refused with a sentence that says so.
- **A sparse index is a list of segments.** `sparse.mmap` was rewritten
  whole at every commit, so inserting one vector cost what inserting the
  whole index cost — 320 ms at 200 000 vectors, and growing. A commit now
  writes **one segment holding the delta** and names it in `meta.json`:
  28-33 ms whatever the index holds, flat where it was linear
  (`bench_commit_cost.rs`). A deletion is a tombstone in the segments that
  hold the id, which `seg_<id>.ids` answers by binary search — eight bytes a
  document, read only when something is deleted or updated, and it replaces
  the far larger `sparse_vectors.bin`. A search walks every segment and what
  is still in RAM; past eight segments a commit merges them
  (`LUCIVY_SPARSE_MAX_SEGMENTS`, `0` never) — not for search speed, which
  three runs on an idle machine show unchanged from one segment to a
  hundred, but for the file count (two files and one mapping per segment,
  per shard), the write path and the deleted bytes only a merge reclaims.
- **A dimension is its global token id** (`sparse.mmap` format version 3).
  The dimension header's padding word became the token id and the table is
  sorted by it — same sixteen bytes — so a dimension is looked up by binary
  search instead of through `sparse_dims.bin`, which a version 3 file no
  longer needs at all. What it buys: **merging two segments is a walk over
  two sorted tables**, with nothing remapped and no dictionary rebuilt — and
  since a sparse score is a pure dot product, comparable across corpora,
  merging two *indexes* is the same call. `segments::merge_segments` takes
  `&[&Segment]` from anywhere.
  Versions 1 and 2 still open, and the next commit converts them.
  Pinned by `test_global_dims.rs` and `test_segments.rs` — including the
  trap this surfaced: RAM postings were reloaded by position, which under a
  sorted table hands every dimension someone else's list.
- **A filtered sparse search costs almost nothing, at any size** — when the
  allowed ids are sorted and unique. The set used to be copied, sorted and
  deduplicated at every query, and the large-set path rebuilt a hash set of
  it every time too; a sorted set is now read where it is, and membership is
  a binary search rather than a table that has to be built first. Measured
  on real BGE-M3 vectors, 40 000 documents
  (`tests/bench_filter_selectivity.rs`): a domain of 540 000 ids went from
  6.0 ms a query to **0.22 ms**, and the whole curve flattened — ×0.15 of an
  unfiltered search on 0.1 % of the corpus (the filter *wins*), ×1.3 at
  worst from 1 % to 100 %, where it used to reach ×7.7. An unsorted set
  still pays the copy and the sort, every query.
- `sparse` search over segments passes the allowed ids **down to each
  segment** instead of testing a predicate: the choice between a binary
  search per lane and a walk with a membership test is made per segment
  again, as it was before segmentation. Found by a question from the
  rag3weaver session, not by a test.
- A filtered sparse search is pinned as *the unfiltered one intersected with
  the set* — same documents, same order, same scores to a few units in the
  last place, over both code paths and whatever the ids look like (unsorted,
  duplicated, unknown to the index): `tests/test_filter_truth.rs`. And it is
  unchanged by segmentation or by a merge (`test_segments.rs`).
- **The sparse benches run on real BGE-M3 vectors** — 2 924 documents and
  200 queries produced by the rag3weaver session on burn/Vulkan, read from
  `~/lucivy_bench/sparse/` (or `$LUCIVY_SPARSE_DUMP`), with a 500-document
  extract committed under `sparse_vector/tests/fixtures/` so CI has real
  ones too. Getting one number out of them took three tries, and the first
  two were artefacts that looked solid: ×5.3 on twenty segments, measured on
  dimensions spread uniformly with every weight at 1.0 — a corpus where WAND
  cannot prune at all — and ×7.8 on a hundred, measured on the real vectors
  while the same machine was running the model that produced them. On an
  idle machine, three runs, both corpora: the segment count does not change
  search time. **A benchmark on synthetic data measures the generator, and a
  benchmark on a busy machine measures the load.**
- The default `balance_weight` of an index is 0.2, not the router's 1.0 —
  the two comments diverged and `CLAUDE.md` repeated the wrong one.

Lucivy 3.0.5
================================

Prebuilt for five platforms, a presentation page whose terminal indexes and
searches lucivy's source live, and a search that says when it was
truncated. Every crate and binding ships as **3.0.5**.

- **Prebuilt binaries for Linux x86_64 and aarch64 (glibc ≥ 2.28), macOS
  x86_64 and arm64, Windows x86_64.** A release workflow
  (`.github/workflows/release.yml`) builds the Python `abi3` wheel with
  maturin and the Node.js addon with cargo on each platform (Linux inside
  the manylinux_2_28 image, Intel macOS cross-compiled from the arm64
  runner), runs a create/add/search smoke test where it built, attaches
  everything to the GitHub release, and publishes to PyPI (trusted
  publishing) and npm only after the maintainer approves the `release`
  environment. The npm package `lucivy` no longer carries a binary: it
  depends optionally on `lucivy-linux-x64-gnu`, `lucivy-linux-arm64-gnu`,
  `lucivy-darwin-x64`, `lucivy-darwin-arm64`, `lucivy-windows-x64`, npm
  installs the one for the machine, and `index.js` loads it — or a local
  `npm run build`. Elsewhere `require('lucivy')` says which platforms are
  prebuilt and how to build.
- **The playground opens on a presentation page.** A pitch, two buttons,
  and a terminal that starts by itself: it clones lucivy's source from
  GitHub, indexes it with its real progress, then runs eight searches with
  their measured times and the best span highlighted in the real text — a
  substring starting inside a token and running across five, relaxed
  separators, two typos in a nine-word phrase, an emoji, a regex, boolean
  syntax, the short one, a pre-filter. Then the terminal takes your own
  `lucivy search` (`--fuzzy N`, `--jw`, `--regex`, `--phrase`, `--prefix`,
  `--exact`, `--strict`, `--allowed N`, `--limit N`, `--help`). The old
  playground is a second view of the same page (`#playground`), same
  worker, same index. Below: what you just saw, the numbers, install, how
  it works, honest limits.
- **Truncation is reported.** When a segment's resolution hits
  `LUCIVY_MAX_MATCHES_PER_SEGMENT`, the search now says so instead of
  answering as if complete: `ShardedHandle::last_search_truncated()`, Python
  `index.last_search_truncated`, Node `lastSearchTruncated()`, the wasm
  `memory_status` field `last_search_truncated`, and the playground appends
  "truncated: too many matches…" to the result header. The flag travels from
  the resolver (thread-local, one segment per thread) to the query
  (`Query::prescan_truncated`, `BooleanQuery` propagates) to the search DAG
  (`build_weight` metric) to the handle. Test: `test_truncation_flag.rs`.
- `LUCIVY_MAX_MATCHES_PER_SEGMENT=0` and `LUCIVY_HIGHLIGHT_SPAN_CAP=0` (or
  `unlimited`) disable the caps; the wasm build takes
  `--max-matches-per-segment=N`, the playground `?maxmatches=N`.
- CI: a `ground-truth` job compares counts and spans of a strict / relaxed /
  fuzzy / regex panel with a byte-level grep, on the repository's own source
  — answers only, no timing on shared runners.

Lucivy 3.0.4
================================

A filtered search (`allowed_ids`) is a real pre-filter now — the allowed set
reaches the v3 resolvers, and a regex over ten allowed documents answers in
4 ms instead of 126 — and a stack overflow in the falling walk's look-ahead
that had been aborting a ground-truth suite unnoticed is gone. Every crate
and binding ships as **3.0.4**.

- **A filtered search is a pre-filter now.** `allowed_ids` used to reach only
  the collector: the v3 prescan walked the FST, resolved the postings,
  rebuilt the text, verified and recorded spans for every matching document
  of every segment, and the collector dropped the rest — one hit out of ten
  allowed ids cost exactly the unfiltered query. The allowed set now travels
  to the prescan as a document filter on the segment reader (`doc_filter`,
  a channel separate from the alive bitset) and down to the resolvers
  (`DocFilter`, implemented by `HashSet<u32>` and `AliveBitSet`), which
  never decode the postings of a document outside it; the fuzzy pivot
  generator and the batched search take it too, and only the shards that
  hold an allowed id are prescanned. On the 10 000-file kernel index, 10
  allowed ids: `regex spin_lock_[a-z]+` 126 → 4 ms, `contains_split` 92 → 46,
  `fuzzy d1` 44 → 27, `phrase` 6 → 3; the highlight repair pass of an
  overflowed sink shrinks the same way. Answers and spans are unchanged
  (`test_filtered_search_truth`: filtered = unfiltered ∩ allowed on eleven
  query types, before and after deletions). One documented change: a
  *filtered* search now scores as if the index were the allowed subset —
  its prescan only sees that subset, so `doc_freq` is counted there and N is
  the subset's size (the token count scaled with it, so the average field
  length stays the corpus's). The order of a single-term query is unchanged;
  scores match the unfiltered ones only when every id is allowed. Unfiltered
  searches, with or without deletions, keep their scores. The batched
  (streaming) search keeps the corpus statistics for its filtered pass.
- `bench_filtered_search_cost` (ignored) measures it against
  `/tmp/lucivy_parity_native`.
- **Stack overflow in the falling walk's look-ahead.** `overlap_lookahead`
  (24 August) recursed once per byte of the keys that continue past the
  query; a 3 400-byte separator-free "word" in a corpus (a blob, a minified
  line) overflowed a 2 MB thread stack — `baseline_fuzzy_regex` had been
  aborting with `fatal runtime error: stack overflow` unnoticed, a line no
  `FAILED` grep catches. The walk uses an explicit stack now, same visiting
  order.

Lucivy 3.0.3
================================

Found the same night 3.0.2 went out, on a phone and on a four-token fuzzy
query: the fuzzy tier is now the verified edit distance, the browser build
copes with small devices and with an index left half-written, and a losing
OPFS mount no longer lies. Everything below shipped as **3.0.3** on every
registry.

- Playground on a phone: the 1 100-file demo died at commit, and an index
  opened right after a reload was declared "streamed from storage" at 271 MB
  with advice to index fewer files — the storage was still mounting and the
  byte count was a floor. Small devices (`deviceMemory` ≤ 4 or a mobile UA,
  `?desktop` to override) now run 2 scheduler threads, 1 writer thread, 1
  build, merges of 400 and hold at most 1 GB in memory; the page retries the
  count a few times before showing anything; `memory_warnings` says "N files
  could not be opened yet" instead of the size advice when that is the cause;
  a collapsible **Logs** panel shows the engine's log ring and the console
  where there is no devtools, with a Copy button.
- **Fuzzy tier = verified edit distance.** The Levenshtein tier was the
  trigram miss count of the candidate chain, a leftover of the pigeonhole-only
  pipeline: under `pieces` mode the chain holds the resolved pieces, not the
  n-grams, and `test for barious alter` (one substitution, four tokens) scored
  `-15991` — "16 misses". The tier is now the edit distance the verification
  measured (0 exact, -1 one edit, …), independent of how many token
  boundaries the query crosses; Jaro-Winkler already used its verified
  similarity. Test: `lucivy_core/tests/test_fuzzy_tiers.rs`.
- Playground: a stored demo index whose earlier indexing was interrupted
  (its meta names files that were never written — 24 of 124 on a phone) is
  detected at open and rebuilt instead of served with holes.
- Emscripten: two concurrent OPFS mount attempts (startup and the first
  open) had the loser retry four times and warn "mount failed, in-memory
  FS" over a mounted filesystem; it now sees the winner's flag and stops.

Lucivy 3.0.2
================================

The CI is green again on current stable, the workspace really builds on its
declared MSRV, and one real fix: a one-letter query could take the browser
build down.

- **Highlight sink bounded.** Scorers record the spans of every document they
  verify, not only of the top-k returned, and each span cost a `String` plus
  an allocation; typing `t` over 10 000 kernel files produced tens of
  millions of them and killed the 4 GB WebAssembly heap (`memory allocation
  of 25165824 bytes failed`). Spans are now 12 bytes (interned field, `u32`
  offsets — the postings already carry them as `u32`), and the sink stops at
  `LUCIVY_HIGHLIGHT_SPAN_CAP` (4 M native, 1 M wasm). When it overflows,
  `ShardedHandle` repeats the search restricted to the ids it just returned
  — scores and order come from the first pass, the second only fills the
  top-k's highlights. The v3 weight also stopped handing the sink the spans
  of documents the reader's alive bitset excludes, which is what makes a
  filtered search (and that repair pass) record only what it returns.
  `HighlightSink::{with_cap, overflowed, span_count, clear}` and
  `query::highlight_span_cap()` are public. Test:
  `lucivy_core/tests/test_highlight_cap.rs`.
- **Matches bounded per segment.** The sink was only the first structure to
  give: the v3 resolvers build a 40-byte `MatchV3` per occurrence, and the
  browser index of that corpus has 48 segments. `LUCIVY_MAX_MATCHES_PER_SEGMENT`
  (4 M native, 20 k wasm) stops a segment's resolution there; the query is
  then truncated on that segment — counted by `briques::resolve::truncations()`,
  traced under `LUCIVY_VERBOSE` — instead of the process dying. The 21-query
  parity panel never reaches it (counts identical to native, 114 ms/query);
  typing `t`, `te`, `tes`, `test` in the playground now answers in ~200,
  130, 46, 30 ms — after the full panel, on a 2.9 GB index resident in a
  4 GB heap — where 3.0.1 killed the worker. Surfacing the truncation in the
  search reply is a follow-up (the reply is a bare array). Native and browser
  fuzzy scores can differ in the 4th decimal: `tier * 1000 + bm25` in `f32`
  leaves three digits to BM25 at a tier of -7000; same documents, same order.

- `cargo clippy --lib -- -D warnings` passes on Rust 1.98: 164 public items of
  the v3 engine (`suffix_fst::briques`, `collector_v3`, `builder_v3`, the v3
  query types) now carry doc comments; dead code left by the v3 migration is
  removed (`TokenCaptureV3`, the write-only `doc_values`, unused SFP3
  accessors); a few sites use the cheaper form the lint asked for (one hash
  lookup instead of two in the FST walk memo, `strip_prefix`, `to_vec`).
- `clippy.toml` pins `msrv = "1.85"` so style lints cannot push the code onto
  newer std APIs — which caught `is_multiple_of` (Rust 1.87) in `lucivy-fst`.
- The `zstd-compression` feature's test set compiles again (`IndexSettings`
  gained `sfx_version` in 3.0.0).
- CI: the C++ compile test includes `bindings/cpp/include` (the generated
  header now pulls `lucivy/blob_backend.h`).
- luciole: two tests asserted on the global wait-graph *count* and flaked
  under the parallel test runner; they now check their own edge
  (`wait_graph::contains(id)`, new).
- **Fuzzy score tiers reach the v3 scorer.** `fuzzy_v3` computed them —
  `-(miss count)` under Levenshtein, `-(1 - similarity) * 10` under
  Jaro-Winkler — and `FuzzyQueryV3` dropped them on the floor: the cached
  prescan had no field for them and `SfxWeight` never called
  `with_coverage`, so v3 fuzzy hits were ordered by BM25 alone and the
  Jaro-Winkler test passed only when the physical order happened to agree
  (one run in three did not). `CachedPrescan` carries `coverage`, the scorer
  applies it as `tier * 1000 + bm25` as documented. Counts are unchanged;
  fuzzy ordering now puts the closer match first.
- `export_snapshot` right after `add` could succeed instead of refusing: the
  "uncommitted" flag was set by the shard actor when it wrote the document,
  not when the API accepted it. `ShardedHandle` now marks every shard on
  `add_document` / `delete_by_node_id`; `commit` clears them (the Python
  test `test_export_uncommitted_raises` flaked one run in three).
- Playground: dropped files and `?corpus=` had their own indexing loop and
  skipped the "reload to serve" step above 2 GB that the git clone path had;
  a 10 000-file archive was then served from the page that indexed it, and a
  query typed during a benchmark could take the worker down. Both paths now
  share `indexFiles`.

Lucivy 3.0.1
================================

The 3.0.0 crates went to crates.io a few hours before two engine fixes
landed, and with their 2.x READMEs; the wheels and npm packages of 3.0.0
already carried the fixes. 3.0.1 aligns everything again.

- `BlobDirectory::get_file_handle` self-deadlocked in lazy mode when the store
  could not answer `blob_len` (a `MutexGuard` temporary lived through an
  `if let` body that locked the same mutex); pinned by a core test with a
  store that has no `blob_len`.
- The message of a segment-write failure in a background finalize was
  reduced to "background finalize failed"; the first error now reaches the
  commit's reply — a store that refuses a `save` says why.
- READMEs of `ld-lucivy` and `lucivy-core` rewritten for 3.x (the sharded
  handle, queries, snapshots served in place, bring-your-own storage).

Lucivy 3.0.0
================================

SFX v3 by default, exact spans on every query mode, ACID blob storage with
lazy loading, routed filtered search, a new friend crate `sparse-vector`, and
a browser build that indexes 10 000 kernel files in under a minute and answers
in ~1.5x the native time. Every crate of the workspace ships as **3.0.0**:
`ld-lucivy`, `lucivy-core`, `luciole`, `lucistore`, `sparse-vector`, and the
Python / Node.js / C++ / emscripten bindings.

Previous release: 2.0.x (`ld-lucivy` / `lucivy-core` 2.0.0, `luciole` /
`lucistore` 0.1.0, PyPI 2.0.1, npm 2.0.2).

### SFX v3 (new index format, default)

- **`sfx_version = 3` by default.** A `meta.json` without the field is a v2
  index and keeps working; v2 test harnesses use `Index::create_in_ram_sfx2`.
- 8 sidecars per field (`.sfx`, `.sfxpost`, `.termtexts`, `.posmap`, `.bytemap`,
  `.word_sfxpost`, `.word_pos_map`, `.sibling_v3`); dead artefacts removed.
- **Exact highlights**: contains (strict and relaxed), fuzzy and regex return
  byte spans verified one by one against a grep of the source files (rag3db
  4,600 files, Linux kernel 50,000 files), on the fresh index and on the merged
  one. Reference numbers (kernel 50k, 24 cores): floor 25-27 ms, `include`
  (36,824 docs, 214,692 spans) 46 ms, fuzzy d=1 56-110 ms, d=2 171 ms,
  regex ~190 ms.
- **Fuzzy v3**: real spans, parallel prescan, one FST walk per n-gram,
  candidate generators `ngram` / `pivot` / `pieces` / `auto`.
- **Jaro-Winkler as an optional fuzzy metric**: `fuzzy_metric: "jaro_winkler"`
  with `min_similarity` (default 0.9) validates the pigeonhole's candidates by
  Jaro-Winkler instead of Levenshtein; `distance` then only sizes the
  candidate set (default 2). Hits are tiered by similarity, so a typo at the
  end of a word ranks above one at its start.
- **Regex v3 by verification**: required literals (`regex-syntax`) resolved by
  the contains engine, proven windows, `regex::Regex` decides. Character
  classes and literal-free patterns fall back to a full scan.
- **Merge = fresh**: ordinals interned per (text, form), empty chunks on
  multibyte text fixed, encoding cliffs guarded (u32 parent counters).
- Merge policy consulted at commit, output cap, GC no longer deletes `.sfx`
  files of segments being written.
- Words without a trailing separator (last word of a value) are indexed in
  the word partition; `.termtexts` STATS section is versioned.
- Sticky document dispatch (64 docs per indexer): small commits yield one
  segment per shard instead of one per worker.
- **Denser sidecars, same readers**: `.word_sfxpost` (WSP3), `.sibling_v3`
  (SIB2) and `.sfxpost` (SFP3) are delta + varint encoded with checkpoints
  where random access needs them — 4 339 → 3 392 MB on 15 440 kernel files
  (−22 %, 220 KB per document). Readers accept the previous layouts; nothing
  to migrate. `SegmentMeta::list_files_for(version)` names only the files a
  pipeline version writes.
- **Bounded segments**: the SFX collectors carry a memory estimate and the
  indexer cuts a segment on `LUCIVY_SFX_HEAP` (1 GB native, 128 MB wasm) as
  well as on the postings heap — nothing bounded a v3 segment before. Segment
  builds take a permit (`LUCIVY_MAX_PENDING_FINALIZE`), the API queues at
  most `LUCIVY_MAX_INFLIGHT_DOCS` documents, and the finalize queue no longer
  drops receivers (a commit could publish 1 551 of 2 000 documents).
- Merges capped per target (`LUCIVY_MAX_MERGED_DOCS`: 10 000 native, 800
  wasm); `ShardedHandle::wait_merges_quiet()`; `Residency` (`InMemory` /
  `Streaming`, `LUCIVY_RAM_INDEX_MAX`), `preload()`, `memory_warnings()`;
  a LUCE snapshot can be **served without extraction**
  (`ShardedHandle::open_snapshot`, `SnapshotDirectory`, `read_manifest`);
  snapshot export packs live segments only (28 % dead weight before) from
  one read of `meta.json`.

### Queries

- **`parse`** works again (it was unreachable): a plain value is an OR of
  substring `contains` per word × field; boolean syntax (`AND`/`OR`/`NOT`,
  `+`/`-`, quotes, parentheses) is lowered to `boolean` over `contains`
  (NOT > AND > OR, side-by-side words are OR). Highlights on both shapes.
  The old `QueryParser` path is gone.
- **`query_warnings`**: every query answers with honest warnings (which
  semantics was chosen, what was ignored) — in core and in the 5 bindings.
- `startsWith` / `term` fixed on v3; `LucivyHandle::search` works on v3.
- Fuzzy/regex through `ShardedHandle` prescan all shards with a global doc
  count (same scores as single-shard).

### Sharding, persistence, lifecycle

- **Routed filtered search**: with `allowed_ids`, only the shards holding
  those ids work, each on its own share; ties are deterministic
  (score desc, then shard/segment/doc). `node_ids_of(&results)` and
  `shard_for_node_id(id)` avoid reloading documents.
- **`BlobDirectory` / `BlobShardStorage`**: blobs are the source of truth,
  the mmap cache is disposable. Optional **lazy loading** (`BlobLoadMode::Lazy`,
  ranged remote reads through `BlobStore::load_range` / `blob_len`): open
  reads 3.6 KB instead of 104 KB.
- Commit floor: no fsync of the disposable cache, `.managed.json` written at
  the commit point only — 9 docs / 2 shards: 733 ms → 5.6 ms; reopen after
  commit no longer stalls.
- `_node_id` stamped by `add_document`; `add_document_json` (named fields);
  strict `ShardedConfig` (unknown keys are errors) with tolerant reopen of
  stored configs; `drop_index()`; `close()` stops every actor and the handle
  refuses further calls (`handle is closed`).
- Sharded deltas ship `.del` files and only the changed shards (they were
  full re-sends); writer recreated on apply.
- `impl BlobStore for Arc<T>` (so `Arc<dyn BlobStore>` works everywhere).
- `ShardRouter` moved to `lucistore` (re-exported by `lucivy-core`).

### luciole 3.0.0 (was 0.1.0)

- DAG nodes are taken/put back through a sentinel (no more `ptr::read`), a
  panicking node is a failed node, not a double free.
- `Reply` dropped without an answer warns (`LUCIOLE_REPLY_TRACE=1` for a
  backtrace); `ActorRef::request` returns `Err` instead of hanging;
  `Scheduler::try_wait`, `wait_*_result` variants.
- `Pool::scatter_to(targets, …)` and pools tolerant to workers that left.

### lucistore 3.0.0 (was 0.1.0)

- `ShardRouter` (node-id map, `resync`), `BlobStore::load_range` / `blob_len`,
  `ShardStorage` trait with `FsShardStorage` and `BlobShardStorage`.

### sparse-vector 3.0.0 (new crate)

Inverted index for sparse vectors with WAND pruning, mmap or RAM, filtered
search, `ShardedSparseHandle` on the same router / actor pool / storages as
the full-text index. Original code (MIT), design inspired by Qdrant's sparse
index — see its `NOTICE`.

### Bindings

Native bindings (Python, Node.js, C++) expose what the core gained:
`query_warnings`, `compact(max_docs)`, `wait_merges_quiet()`, `index_bytes()`,
`drop_index()`, and `open_snapshot(bytes)` / `open_snapshot_from(path)` — a
LUCE served in place, read-only, without extraction (the core refuses writes
on it up front, and `close()` no longer tries to commit into it). Filtered
search (`allowed_ids`) was already in all three. The Python wheel is `abi3`
(one wheel for every CPython ≥ 3.9, `manylinux_2_28`). PyPI and npm ship
3.0.0 with this release.

**Bring your own storage (ACID)** in all three: the `BlobStore` contract
(`load`, `save`, `delete`, `exists`, `list`, optional `blob_len` and
`load_range` for lazy loading) is implemented by the user's own object and
lucivy runs on it, blobs being the truth and the mmap cache disposable.
Python: a duck-typed object, `Index.create_with_blob_store` /
`open_with_blob_store`, every binding call now releases the GIL (none did —
a store written in Python would have deadlocked at the first commit); tests
with a dict store and a `sqlite3` store reopened from a second connection.
Node.js: a plain object of callbacks, sync or returning Promises, behind a
new **async** `BlobIndex` class whose core calls run off the JS thread; a
JSON-file store read back by a second `node` process. C++: an abstract
`lucivy::BlobBackend` class in `include/lucivy/blob_backend.h`, a mutex-guarded
in-memory backend as the example, a Postgres sketch in the README. In every
binding: a store that throws makes `commit()` fail with the store's message;
`drop_index` empties the store's namespaces; `lazy` opens pull a fraction of
the bytes and never `load` a large file whole.

Two core defects surfaced by this: a self-deadlock in `BlobDirectory::
get_file_handle` in lazy mode when a store cannot answer `blob_len` (a
`MutexGuard` temporary lived through the `if let` body), and the message of
a segment-write failure lost behind "background finalize failed". Both
fixed, the first pinned by a core test with a store that has no `blob_len`.

### WebAssembly (emscripten) and the playground

Measured on 10 000 Linux kernel files, 8 threads, same page:

- **Indexing in 55 s** (was ~25 min), **124-133 ms per query** (median
  69-92 ms; native 79 / 49), counts identical to native on the 21-query
  panel. The engine now runs on **mimalloc** (`-sMALLOC=mimalloc`): dlmalloc
  serialised every thread on one lock, which was the whole gap — the same
  page went from 551 to 188 ms per query with that single flag.
- Scheduler threads `min(cores, 8)`, pthread pool sized at startup; index
  held in memory up to 3 GB (`LUCIVY_RAM_INDEX_MAX`), preloaded once quiet;
  background merges capped at 800 documents (48 small segments fill eight
  threads where 19 large ones fed one); two segment builds at a time.
- Runtime kept alive after `main`; OPFS mount retried from every entry point
  and given up after two failed rounds; `lucivy_memory_status`,
  `lucivy_preload`; flags `--scheduler-threads`, `--writer-threads`,
  `--max-merged-docs`, `--max-builds`, `--ram-index-max-mb`,
  `--file-cache-mb`, `--verbose`, `--no-opfs`.
- Playground: clones lucivy's own source from GitHub and indexes it in the
  page (983 files, 3 s), `postgres/postgres` as the example repository
  (4 373 files, 13 s); every query mode exposed, Jaro-Winkler included,
  relaxed / strict separators as a selector; no bundled dataset any more.

### Fixed

- Double free under luciole when a scatter task failed (latent since the
  parallel merge), and the panic behind it: fuzzy/regex prescans handed the
  scorer an unsorted doc list.
- `close()` under in-flight merges; `LucivyDeltaExporter` race.
- `StdFsDirectory::atomic_write` truncated before writing (empty `meta.json`
  on reload).
- Lucistore compiles under `-D warnings`.

Lucivy 2.0.0
================================

Major release: SFX engine, cross-token search, sharding, distributed search, delta sync.

### SFX Engine (Suffix FST)

The search engine has been rewritten around the SFX engine. Every suffix of every
indexed token is stored in a partitioned FST, enabling substring matching without
full-index scans. This replaces the previous trigram-based NgramContainsQuery.

- **Suffix FST** (.sfx) — all suffixes partitioned by SI (SI=0 = token start, SI>0 = substring)
- **Cross-token matching** — `falling_walk` + `sibling_table` reconstruct matches across token boundaries
- **Fuzzy** — trigram pigeonhole via RegexContinuationQuery (no full scan)
- **Regex** — literal extraction + SFX lookup + DFA validation (no full scan)
- **Regex character classes** — `[a-z]+`, `\w+`, `[0-9]+` now work correctly

### Query System

- **`contains`** is the primary query type — handles substring, fuzzy, regex, phrase, and prefix
- **`anchor_start`** parameter — constrain to SI=0 (token start only)
- **`exact_match`** parameter — match must cover entire token(s)
- **Compat layer** — legacy query types (`term`, `fuzzy`, `regex`, `phrase`, `startsWith`, `parse`, `phrase_prefix`) automatically route through the SFX engine
- **`contains_split`** — split on whitespace, each word becomes a `contains`, OR'd together

### Sharding

- **ShardedHandle** — N shards with configurable routing
- **`balance_weight`** — 1.0 (round-robin, default) to 0.0 (pure token-aware co-location)
- **BM25 cross-shard** — `ExportableStats` for correct IDF across shards (diff=0.0000 single vs 4-shard)

### Sync & Distribution

- **LUCE** — full snapshot export/import (all shards in one blob)
- **LUCID** — incremental delta sync for a single shard (only changed segments)
- **LUCIDS** — incremental delta sync across multiple shards (only modified shards)
- **Distributed search** — `export_stats` / `merge` / `search_with_global_stats` pipeline for multi-machine BM25

### luciole — Actor Runtime (new crate)

Extracted the actor/scheduler system into a standalone crate `luciole`:

- Actor trait with priority scheduling, GenericActor with dynamic handlers
- DAG execution engine (topological, parallel fan-out, checkpoint/restore, undo)
- StreamDag for streaming pipelines
- Non-blocking request-reply: `pipe_to`, `collect_replies_to`, `task_pipe_to`
- WaitGraph for deadlock diagnostics
- WASM-safe (same code runs native and emscripten)

### Bindings

All 4 bindings now at full feature parity:

- **Python** (PyO3) — `pip install lucivy`
- **Node.js** (NAPI) — `npm install lucivy`
- **C++** (cxx bridge)
- **Emscripten** (WASM) — SharedArrayBuffer + pthreads

Each binding supports: search, highlights, fields, snapshots (export+import),
delta sync (export+apply, sharded), distributed search (export_stats + search_with_global_stats), close.

The wasm-bindgen (single-threaded) binding has been removed — emscripten is the only WASM target.

### WASM

- **Deferred I/O** — FsWriter buffers all writes in RAM, flushes to OPFS at `terminate()` only
- **No `thread::spawn`** in actor handlers — docstore compression, watch callbacks, GC all fixed
- **`WRITER_HEAP_SIZE`** — 15MB (vs 50MB native)

### Scoring

- **Fuzzy scoring tiers** — `miss_penalty * 1000 + bm25_score`. Negative scores are intentional (exact > 1-edit > 2-edit).
- **BM25 cross-shard** — identical results single-shard vs N-shard

### Breaking Changes

- Default `balance_weight` changed from 0.2 to 1.0 (round-robin)
- `startsWith` query type removed — use `contains` with `anchor_start: true`
- wasm-bindgen binding removed — use emscripten
- Fuzzy scores can be negative (by design)

---

Tantivy — the history of the engine lucivy forked
================================

Everything below is the changelog of [tantivy](https://github.com/quickwit-oss/tantivy)
as vendored when lucivy forked it (0.25 and before). The fork's rename had
replaced the name in this text too, links included; it is restored here.

Tantivy 0.25
================================

## Bugfixes
- fix union performance regression in tantivy 0.24 [#2663](https://github.com/quickwit-oss/tantivy/pull/2663)(@PSeitz)
- make zstd optional in sstable [#2633](https://github.com/quickwit-oss/tantivy/pull/2633)(@Parth)
- Fix TopDocs::order_by_string_fast_field for asc order [#2672](https://github.com/quickwit-oss/tantivy/pull/2672)(@stuhood @PSeitz)

## Features/Improvements
- add docs/example and Vec<u32> values to sstable [#2660](https://github.com/quickwit-oss/tantivy/pull/2660)(@PSeitz)
- Add string fast field support to `TopDocs`. [#2642](https://github.com/quickwit-oss/tantivy/pull/2642)(@stuhood)
- update edition to 2024 [#2620](https://github.com/quickwit-oss/tantivy/pull/2620)(@PSeitz)
- Allow optional spaces between the field name and the value in the query parser [#2678](https://github.com/quickwit-oss/tantivy/pull/2678)(@Darkheir)
- Support mixed field types in query parser [#2676](https://github.com/quickwit-oss/tantivy/pull/2676)(@trinity-1686a)
- Add per-field size details [#2679](https://github.com/quickwit-oss/tantivy/pull/2679)(@fulmicoton)

Tantivy 0.24.2
================================
- Fix TopNComputer for reverse order. [#2672](https://github.com/quickwit-oss/tantivy/pull/2672)(@stuhood @PSeitz) 

Affected queries are [order_by_fast_field](https://docs.rs/tantivy/latest/tantivy/collector/struct.TopDocs.html#method.order_by_fast_field) and
[order_by_u64_field](https://docs.rs/tantivy/latest/tantivy/collector/struct.TopDocs.html#method.order_by_u64_field)
for `Order::Asc`

Tantivy 0.24.1
================================
- Fix: bump required rust version to 1.81
  
Tantivy 0.24
================================
Tantivy 0.24 will be backwards compatible with indices created with v0.22 and v0.21. The new minimum rust version will be 1.75. Tantivy 0.23 will be skipped.

#### Bugfixes
- fix potential endless loop in merge [#2457](https://github.com/quickwit-oss/tantivy/pull/2457)(@PSeitz)
- fix bug that causes out-of-order sstable key. [#2445](https://github.com/quickwit-oss/tantivy/pull/2445)(@fulmicoton)
- fix ReferenceValue API flaw [#2372](https://github.com/quickwit-oss/tantivy/pull/2372)(@PSeitz)
- fix `OwnedBytes` debug panic [#2512](https://github.com/quickwit-oss/tantivy/pull/2512)(@b41sh)
- catch panics during merges [#2582](https://github.com/quickwit-oss/tantivy/pull/2582)(@rdettai)
- switch from u32 to usize in bitpacker. This enables multivalued columns larger than 4GB, which crashed during merge before. [#2581](https://github.com/quickwit-oss/tantivy/pull/2581) [#2586](https://github.com/quickwit-oss/tantivy/pull/2586)(@fulmicoton-dd @PSeitz)

#### Breaking API Changes
- remove index sorting [#2434](https://github.com/quickwit-oss/tantivy/pull/2434)(@PSeitz)

#### Features/Improvements
- **Aggregation**
    - Support for cardinality aggregation [#2337](https://github.com/quickwit-oss/tantivy/pull/2337) [#2446](https://github.com/quickwit-oss/tantivy/pull/2446) (@raphaelcoeffic @PSeitz)
    - Support for extended stats aggregation [#2247](https://github.com/quickwit-oss/tantivy/pull/2247)(@giovannicuccu)
    - Add Key::I64 and Key::U64 variants in aggregation to avoid f64 precision issues [#2468](https://github.com/quickwit-oss/tantivy/pull/2468)(@PSeitz)
    - Faster term aggregation fetch terms [#2447](https://github.com/quickwit-oss/tantivy/pull/2447)(@PSeitz)
    - Improve custom order deserialization [#2451](https://github.com/quickwit-oss/tantivy/pull/2451)(@PSeitz)
    - Change AggregationLimits behavior [#2495](https://github.com/quickwit-oss/tantivy/pull/2495)(@PSeitz)
    - lower contention on AggregationLimits [#2394](https://github.com/quickwit-oss/tantivy/pull/2394)(@PSeitz)
    - fix postcard compatibility for top_hits, add postcard test [#2346](https://github.com/quickwit-oss/tantivy/pull/2346)(@PSeitz)
    - reduce top hits memory consumption [#2426](https://github.com/quickwit-oss/tantivy/pull/2426)(@PSeitz)
    - check unsupported parameters top_hits [#2351](https://github.com/quickwit-oss/tantivy/pull/2351)(@PSeitz)
    - Change AggregationLimits to AggregationLimitsGuard [#2495](https://github.com/quickwit-oss/tantivy/pull/2495)(@PSeitz)
    - add support for counting non integer in aggregation [#2547](https://github.com/quickwit-oss/tantivy/pull/2547)(@trinity-1686a)
- **Range Queries**
    - Support fast field range queries on json fields [#2456](https://github.com/quickwit-oss/tantivy/pull/2456)(@PSeitz)
    - Add support for str fast field range query [#2460](https://github.com/quickwit-oss/tantivy/pull/2460) [#2452](https://github.com/quickwit-oss/tantivy/pull/2452) [#2453](https://github.com/quickwit-oss/tantivy/pull/2453)(@PSeitz)
    - modify fastfield range query heuristic [#2375](https://github.com/quickwit-oss/tantivy/pull/2375)(@trinity-1686a)
    - add FastFieldRangeQuery for explicit range queries on fast field (for `RangeQuery` it is autodetected) [#2477](https://github.com/quickwit-oss/tantivy/pull/2477)(@PSeitz)

- add format backwards-compatibility tests [#2485](https://github.com/quickwit-oss/tantivy/pull/2485)(@PSeitz)
- add columnar format compatibility tests [#2433](https://github.com/quickwit-oss/tantivy/pull/2433)(@PSeitz)
- Improved snippet ranges algorithm [#2474](https://github.com/quickwit-oss/tantivy/pull/2474)(@gezihuzi)
- make find_field_with_default return json fields without path [#2476](https://github.com/quickwit-oss/tantivy/pull/2476)(@trinity-1686a)
- Make `BooleanQuery` support `minimum_number_should_match` [#2405](https://github.com/quickwit-oss/tantivy/pull/2405)(@LebranceBW)
- Make `NUM_MERGE_THREADS` configurable [#2535](https://github.com/quickwit-oss/tantivy/pull/2535)(@Barre)

- **RegexPhraseQuery** 
`RegexPhraseQuery` supports phrase queries with regex. E.g. query "b.* b.* wolf" matches "big bad wolf". Slop is supported as well: "b.* wolf"~2 matches "big bad wolf" [#2516](https://github.com/quickwit-oss/tantivy/pull/2516)(@PSeitz)

- **Optional Index in Multivalue Columnar Index** 
For mostly empty multivalued indices there was a large overhead during creation when iterating all docids (merge case). 
This is alleviated by placing an optional index in the multivalued index to mark documents that have values. 
This will slightly increase space and access time. [#2439](https://github.com/quickwit-oss/tantivy/pull/2439)(@PSeitz)

- **Store DateTime as nanoseconds in doc store** DateTime in the doc store was truncated to microseconds previously. This removes this truncation, while still keeping backwards compatibility. [#2486](https://github.com/quickwit-oss/tantivy/pull/2486)(@PSeitz)

- **Performance/Memory**
    - lift clauses in LogicalAst for optimized ast during execution [#2449](https://github.com/quickwit-oss/tantivy/pull/2449)(@PSeitz)
    - Use Vec instead of BTreeMap to back OwnedValue object [#2364](https://github.com/quickwit-oss/tantivy/pull/2364)(@fulmicoton)
    - Replace TantivyDocument with CompactDoc. CompactDoc is much smaller and provides similar performance. [#2402](https://github.com/quickwit-oss/tantivy/pull/2402)(@PSeitz)
    - Recycling buffer in PrefixPhraseScorer [#2443](https://github.com/quickwit-oss/tantivy/pull/2443)(@fulmicoton)

- **Json Type**
    - JSON supports now all values on the root level. Previously an object was required. This enables support for flat mixed types. allow more JSON values, fix i64 special case [#2383](https://github.com/quickwit-oss/tantivy/pull/2383)(@PSeitz)
    - add json path constructor to term [#2367](https://github.com/quickwit-oss/tantivy/pull/2367)(@PSeitz)

- **QueryParser**
    - fix de-escaping too much in query parser [#2427](https://github.com/quickwit-oss/tantivy/pull/2427)(@trinity-1686a)
    - improve query parser [#2416](https://github.com/quickwit-oss/tantivy/pull/2416)(@trinity-1686a)
    - Support field grouping `title:(return AND "pink panther")` [#2333](https://github.com/quickwit-oss/tantivy/pull/2333)(@trinity-1686a)
    - allow term starting with wildcard [#2568](https://github.com/quickwit-oss/tantivy/pull/2568)(@trinity-1686a)

- Exist queries match subpath fields [#2558](https://github.com/quickwit-oss/tantivy/pull/2558)(@rdettai)
- add access benchmark for columnar [#2432](https://github.com/quickwit-oss/tantivy/pull/2432)(@PSeitz)
- extend indexwriter proptests [#2342](https://github.com/quickwit-oss/tantivy/pull/2342)(@PSeitz)
- add bench & test for columnar merging [#2428](https://github.com/quickwit-oss/tantivy/pull/2428)(@PSeitz)
- Change in Executor API [#2391](https://github.com/quickwit-oss/tantivy/pull/2391)(@fulmicoton)
- Removed usage of num_cpus [#2387](https://github.com/quickwit-oss/tantivy/pull/2387)(@fulmicoton)
- use bingang for agg and stacker benchmark [#2378](https://github.com/quickwit-oss/tantivy/pull/2378)[#2492](https://github.com/quickwit-oss/tantivy/pull/2492)(@PSeitz) 
- cleanup top level exports [#2382](https://github.com/quickwit-oss/tantivy/pull/2382)(@PSeitz)
- make convert_to_fast_value_and_append_to_json_term pub [#2370](https://github.com/quickwit-oss/tantivy/pull/2370)(@PSeitz)
- remove JsonTermWriter [#2238](https://github.com/quickwit-oss/tantivy/pull/2238)(@PSeitz)
- validate sort by field type [#2336](https://github.com/quickwit-oss/tantivy/pull/2336)(@PSeitz)
- Fix trait bound of StoreReader::iter [#2360](https://github.com/quickwit-oss/tantivy/pull/2360)(@adamreichold)
- remove read_postings_no_deletes [#2526](https://github.com/quickwit-oss/tantivy/pull/2526)(@PSeitz)

Tantivy 0.22.1
================================
- Fix TopNComputer for reverse order. [#2672](https://github.com/quickwit-oss/tantivy/pull/2672)(@stuhood @PSeitz) 

Affected queries are [order_by_fast_field](https://docs.rs/tantivy/latest/tantivy/collector/struct.TopDocs.html#method.order_by_fast_field) and
[order_by_u64_field](https://docs.rs/tantivy/latest/tantivy/collector/struct.TopDocs.html#method.order_by_u64_field)
for `Order::Asc`

Tantivy 0.22
================================

Tantivy 0.22 will be able to read indices created with Tantivy 0.21.

#### Bugfixes
- Fix null byte handling in JSON paths (null bytes in json keys caused panic during indexing) [#2345](https://github.com/quickwit-oss/tantivy/pull/2345)(@PSeitz)
- Fix bug that can cause `get_docids_for_value_range` to panic. [#2295](https://github.com/quickwit-oss/tantivy/pull/2295)(@fulmicoton)
- Avoid 1 document indices by increase min memory to 15MB for indexing [#2176](https://github.com/quickwit-oss/tantivy/pull/2176)(@PSeitz)
- Fix merge panic for JSON fields [#2284](https://github.com/quickwit-oss/tantivy/pull/2284)(@PSeitz)
- Fix bug occurring when merging JSON object indexed with positions. [#2253](https://github.com/quickwit-oss/tantivy/pull/2253)(@fulmicoton)
- Fix empty DateHistogram gap bug [#2183](https://github.com/quickwit-oss/tantivy/pull/2183)(@PSeitz)
- Fix range query end check (fields with less than 1 value per doc are affected) [#2226](https://github.com/quickwit-oss/tantivy/pull/2226)(@PSeitz)
- Handle exclusive out of bounds ranges on fastfield range queries [#2174](https://github.com/quickwit-oss/tantivy/pull/2174)(@PSeitz)

#### Breaking API Changes
- rename ReloadPolicy onCommit to onCommitWithDelay [#2235](https://github.com/quickwit-oss/tantivy/pull/2235)(@giovannicuccu)
- Move exports from the root into modules [#2220](https://github.com/quickwit-oss/tantivy/pull/2220)(@PSeitz)
- Accept field name instead of `Field` in FilterCollector [#2196](https://github.com/quickwit-oss/tantivy/pull/2196)(@PSeitz)
- remove deprecated IntOptions and DateTime [#2353](https://github.com/quickwit-oss/tantivy/pull/2353)(@PSeitz)

#### Features/Improvements
- Tantivy documents as a trait: Index data directly without converting to tantivy types first [#2071](https://github.com/quickwit-oss/tantivy/pull/2071)(@ChillFish8)
- encode some part of posting list as -1 instead of direct values (smaller inverted indices) [#2185](https://github.com/quickwit-oss/tantivy/pull/2185)(@trinity-1686a)
- **Aggregation**
  - Support to deserialize f64 from string [#2311](https://github.com/quickwit-oss/tantivy/pull/2311)(@PSeitz)
  - Add a top_hits aggregator [#2198](https://github.com/quickwit-oss/tantivy/pull/2198)(@ditsuke)
  - Support bool type in term aggregation [#2318](https://github.com/quickwit-oss/tantivy/pull/2318)(@PSeitz)
  - Support ip addresses in term aggregation [#2319](https://github.com/quickwit-oss/tantivy/pull/2319)(@PSeitz)
  - Support date type in term aggregation [#2172](https://github.com/quickwit-oss/tantivy/pull/2172)(@PSeitz)
  - Support escaped dot when addressing field [#2250](https://github.com/quickwit-oss/tantivy/pull/2250)(@PSeitz)

- Add ExistsQuery to check documents that have a value [#2160](https://github.com/quickwit-oss/tantivy/pull/2160)(@imotov)
- Expose TopDocs::order_by_u64_field again [#2282](https://github.com/quickwit-oss/tantivy/pull/2282)(@ditsuke)

- **Memory/Performance**
  - Faster TopN: replace BinaryHeap with TopNComputer [#2186](https://github.com/quickwit-oss/tantivy/pull/2186)(@PSeitz)
  - reduce number of allocations during indexing [#2257](https://github.com/quickwit-oss/tantivy/pull/2257)(@PSeitz)
  - Less Memory while indexing: docid deltas while indexing [#2249](https://github.com/quickwit-oss/tantivy/pull/2249)(@PSeitz)
  - Faster indexing: use term hashmap in fastfield [#2243](https://github.com/quickwit-oss/tantivy/pull/2243)(@PSeitz)
  - term hashmap remove copy in is_empty, unused unordered_id [#2229](https://github.com/quickwit-oss/tantivy/pull/2229)(@PSeitz)
  - add method to fetch block of first values in columnar [#2330](https://github.com/quickwit-oss/tantivy/pull/2330)(@PSeitz)
  - Faster aggregations: add fast path for full columns in fetch_block [#2328](https://github.com/quickwit-oss/tantivy/pull/2328)(@PSeitz)
  - Faster sstable loading: use fst for sstable index [#2268](https://github.com/quickwit-oss/tantivy/pull/2268)(@trinity-1686a)

- **QueryParser**
  - allow newline where we allow space in query parser [#2302](https://github.com/quickwit-oss/tantivy/pull/2302)(@trinity-1686a)
  - allow some mixing of occur and bool in strict query parser [#2323](https://github.com/quickwit-oss/tantivy/pull/2323)(@trinity-1686a)
  - handle * inside term in lenient query parser [#2228](https://github.com/quickwit-oss/tantivy/pull/2228)(@trinity-1686a)
  - add support for exists query syntax in query parser [#2170](https://github.com/quickwit-oss/tantivy/pull/2170)(@trinity-1686a)
- Add shared search executor [#2312](https://github.com/quickwit-oss/tantivy/pull/2312)(@MochiXu)
- Truncate keys to u16::MAX in term hashmap [#2299](https://github.com/quickwit-oss/tantivy/pull/2299)(@PSeitz)
- report if a term matched when warming up posting list [#2309](https://github.com/quickwit-oss/tantivy/pull/2309)(@trinity-1686a)
- Support json fields in FuzzyTermQuery [#2173](https://github.com/quickwit-oss/tantivy/pull/2173)(@PingXia-at)
- Read list of fields encoded in term dictionary for JSON fields [#2184](https://github.com/quickwit-oss/tantivy/pull/2184)(@PSeitz)
- add collect_block to BoxableSegmentCollector [#2331](https://github.com/quickwit-oss/tantivy/pull/2331)(@PSeitz)
- expose collect_block buffer size [#2326](https://github.com/quickwit-oss/tantivy/pull/2326)(@PSeitz)
- Forward regex parser errors [#2288](https://github.com/quickwit-oss/tantivy/pull/2288)(@adamreichold)
- Make FacetCounts defaultable and cloneable. [#2322](https://github.com/quickwit-oss/tantivy/pull/2322)(@adamreichold)
- Derive Debug for SchemaBuilder [#2254](https://github.com/quickwit-oss/tantivy/pull/2254)(@GodTamIt)
- add missing inlines to tantivy options [#2245](https://github.com/quickwit-oss/tantivy/pull/2245)(@PSeitz)

Tantivy 0.21.1
================================
#### Bugfixes
- Range queries on fast fields with less values on that field than documents had an invalid end condition, leading to missing results. [#2226](https://github.com/quickwit-oss/tantivy/issues/2226)(@appaquet @PSeitz)
- Increase the minimum memory budget from 3MB to 15MB to avoid single doc segments (API fix). [#2176](https://github.com/quickwit-oss/tantivy/issues/2176)(@PSeitz)

Tantivy 0.21
================================
#### Bugfixes
- Fix track fast field memory consumption, which led to higher memory consumption than the budget allowed during indexing [#2148](https://github.com/quickwit-oss/tantivy/issues/2148)[#2147](https://github.com/quickwit-oss/tantivy/issues/2147)(@PSeitz)
- Fix a regression from 0.20 where sort index by date wasn't working anymore [#2124](https://github.com/quickwit-oss/tantivy/issues/2124)(@PSeitz)
- Fix getting the root facet on the `FacetCollector`. [#2086](https://github.com/quickwit-oss/tantivy/issues/2086)(@adamreichold)
- Align numerical type priority order of columnar and query. [#2088](https://github.com/quickwit-oss/tantivy/issues/2088)(@fmassot)
#### Breaking Changes
- Remove support for Brotli and Snappy compression [#2123](https://github.com/quickwit-oss/tantivy/issues/2123)(@adamreichold)
#### Features/Improvements
- Implement lenient query parser [#2129](https://github.com/quickwit-oss/tantivy/pull/2129)(@trinity-1686a)
- order_by_u64_field and order_by_fast_field allow sorting in ascending and descending order [#2111](https://github.com/quickwit-oss/tantivy/issues/2111)(@naveenann)
- Allow dynamic filters in text analyzer builder [#2110](https://github.com/quickwit-oss/tantivy/issues/2110)(@fulmicoton @fmassot)
- **Aggregation**
  - Add missing parameter for term aggregation [#2149](https://github.com/quickwit-oss/tantivy/issues/2149)[#2103](https://github.com/quickwit-oss/tantivy/issues/2103)(@PSeitz)
  - Add missing parameter for percentiles [#2157](https://github.com/quickwit-oss/tantivy/issues/2157)(@PSeitz)
  - Add missing parameter for stats,min,max,count,sum,avg [#2151](https://github.com/quickwit-oss/tantivy/issues/2151)(@PSeitz)
  - Improve aggregation deserialization error message [#2150](https://github.com/quickwit-oss/tantivy/issues/2150)(@PSeitz)
  - Add validation for type Bytes to term_agg [#2077](https://github.com/quickwit-oss/tantivy/issues/2077)(@PSeitz)
  - Alternative mixed field collection [#2135](https://github.com/quickwit-oss/tantivy/issues/2135)(@PSeitz)
- Add missing query_terms impl for TermSetQuery. [#2120](https://github.com/quickwit-oss/tantivy/issues/2120)(@adamreichold)
- Minor improvements to OwnedBytes [#2134](https://github.com/quickwit-oss/tantivy/issues/2134)(@adamreichold)
- Remove allocations in split compound words [#2080](https://github.com/quickwit-oss/tantivy/issues/2080)(@PSeitz)
- Ngram tokenizer now returns an error with invalid arguments [#2102](https://github.com/quickwit-oss/tantivy/issues/2102)(@fmassot)
- Make TextAnalyzerBuilder public [#2097](https://github.com/quickwit-oss/tantivy/issues/2097)(@adamreichold)
- Return an error when tokenizer is not found while indexing [#2093](https://github.com/quickwit-oss/tantivy/issues/2093)(@naveenann)
- Delayed column opening during merge [#2132](https://github.com/quickwit-oss/tantivy/issues/2132)(@PSeitz)

Tantivy 0.20.2
================================
- Align numerical type priority order on the search side.  [#2088](https://github.com/quickwit-oss/tantivy/issues/2088) (@fmassot)
- Fix is_child_of function not considering the root facet. [#2086](https://github.com/quickwit-oss/tantivy/issues/2086) (@adamreichhold)

Tantivy 0.20.1
================================
- Fix building on windows with mmap [#2070](https://github.com/quickwit-oss/tantivy/issues/2070) (@ChillFish8)

Tantivy 0.20
================================
#### Bugfixes
- Fix phrase queries with slop (slop supports now transpositions, algorithm that carries slop so far for num terms > 2) [#2031](https://github.com/quickwit-oss/tantivy/issues/2031)[#2020](https://github.com/quickwit-oss/tantivy/issues/2020)(@PSeitz)
- Handle error for exists on MMapDirectory [#1988](https://github.com/quickwit-oss/tantivy/issues/1988) (@PSeitz)
- Aggregation
  - Fix min doc_count empty merge bug [#2057](https://github.com/quickwit-oss/tantivy/issues/2057) (@PSeitz)
  - Fix: Sort order for term aggregations (sort order on key was inverted) [#1858](https://github.com/quickwit-oss/tantivy/issues/1858) (@PSeitz)

#### Features/Improvements
- Add PhrasePrefixQuery [#1842](https://github.com/quickwit-oss/tantivy/issues/1842) (@trinity-1686a)
- Add `coerce` option for text and numbers types (convert the value instead of returning an error during indexing) [#1904](https://github.com/quickwit-oss/tantivy/issues/1904) (@PSeitz)
- Add regex tokenizer [#1759](https://github.com/quickwit-oss/tantivy/issues/1759)(@mkleen)
- Move tokenizer API to separate crate. Having a separate crate with a stable API will allow us to use tokenizers with different tantivy versions. [#1767](https://github.com/quickwit-oss/tantivy/issues/1767) (@PSeitz)
- **Columnar crate**: New fast field handling (@fulmicoton @PSeitz) [#1806](https://github.com/quickwit-oss/tantivy/issues/1806)[#1809](https://github.com/quickwit-oss/tantivy/issues/1809)
  - Support for fast fields with optional values. Previously tantivy supported only single-valued and multi-value fast fields. The encoding of optional fast fields is now very compact.
  - Fast field Support for JSON (schemaless fast fields). Support multiple types on the same column. [#1876](https://github.com/quickwit-oss/tantivy/issues/1876) (@fulmicoton)
  - Unified access for fast fields over different cardinalities.
  - Unified storage for typed and untyped fields.
  - Move fastfield codecs into columnar. [#1782](https://github.com/quickwit-oss/tantivy/issues/1782) (@fulmicoton)
  - Sparse dense index for optional values [#1716](https://github.com/quickwit-oss/tantivy/issues/1716) (@PSeitz)
  - Switch to nanosecond precision in DateTime fastfield [#2016](https://github.com/quickwit-oss/tantivy/issues/2016) (@PSeitz)
- **Aggregation**
  - Add `date_histogram` aggregation (only `fixed_interval` for now) [#1900](https://github.com/quickwit-oss/tantivy/issues/1900) (@PSeitz)
  - Add `percentiles` aggregations [#1984](https://github.com/quickwit-oss/tantivy/issues/1984) (@PSeitz)
  - [**breaking**] Drop JSON support on intermediate agg result (we use postcard as format in `quickwit` to send intermediate results) [#1992](https://github.com/quickwit-oss/tantivy/issues/1992) (@PSeitz)
  - Set memory limit in bytes for aggregations after which they abort (Previously there was only the bucket limit) [#1942](https://github.com/quickwit-oss/tantivy/issues/1942)[#1957](https://github.com/quickwit-oss/tantivy/issues/1957)(@PSeitz)
  - Add support for u64,i64,f64 fields in term aggregation [#1883](https://github.com/quickwit-oss/tantivy/issues/1883) (@PSeitz)
  - Allow histogram bounds to be passed as Rfc3339 [#2076](https://github.com/quickwit-oss/tantivy/issues/2076) (@PSeitz)
  - Add count, min, max, and sum aggregations [#1794](https://github.com/quickwit-oss/tantivy/issues/1794) (@guilload)
  - Switch to Aggregation without serde_untagged => better deserialization errors. [#2003](https://github.com/quickwit-oss/tantivy/issues/2003) (@PSeitz)
  - Switch to ms in histogram for date type (ES compatibility) [#2045](https://github.com/quickwit-oss/tantivy/issues/2045) (@PSeitz)
  - Reduce term aggregation memory consumption [#2013](https://github.com/quickwit-oss/tantivy/issues/2013) (@PSeitz)
  - Reduce agg memory consumption: Replace generic aggregation collector (which has a high memory requirement per instance) in aggregation tree with optimized versions behind a trait.
  - Split term collection count and sub_agg (Faster term agg with less memory consumption for cases without sub-aggs) [#1921](https://github.com/quickwit-oss/tantivy/issues/1921) (@PSeitz)
  - Schemaless aggregations: In combination with stacker tantivy supports now schemaless aggregations via the JSON type.
    - Add aggregation support for JSON type [#1888](https://github.com/quickwit-oss/tantivy/issues/1888) (@PSeitz)
    - Mixed types support on JSON fields in aggs [#1971](https://github.com/quickwit-oss/tantivy/issues/1971) (@PSeitz)
  - Perf: Fetch blocks of vals in aggregation for all cardinality [#1950](https://github.com/quickwit-oss/tantivy/issues/1950) (@PSeitz)
  - Allow histogram bounds to be passed as Rfc3339 [#2076](https://github.com/quickwit-oss/tantivy/issues/2076) (@PSeitz)
- `Searcher` with disabled scoring via `EnableScoring::Disabled` [#1780](https://github.com/quickwit-oss/tantivy/issues/1780) (@shikhar)
- Enable tokenizer on json fields [#2053](https://github.com/quickwit-oss/tantivy/issues/2053) (@PSeitz)
- Enforcing "NOT" and "-" queries consistency in UserInputAst [#1609](https://github.com/quickwit-oss/tantivy/issues/1609) (@bazhenov)
- Faster indexing
  - Refactor tokenization pipeline to use GATs [#1924](https://github.com/quickwit-oss/tantivy/issues/1924) (@trinity-1686a)
  - Faster term hash map [#2058](https://github.com/quickwit-oss/tantivy/issues/2058)[#1940](https://github.com/quickwit-oss/tantivy/issues/1940) (@PSeitz)
  - tokenizer-api: reduce Tokenizer allocation overhead [#2062](https://github.com/quickwit-oss/tantivy/issues/2062) (@PSeitz)
  - Refactor vint [#2010](https://github.com/quickwit-oss/tantivy/issues/2010) (@PSeitz)
- Faster search
  - Work in batches of docs on the SegmentCollector (Only for cases without score for now) [#1937](https://github.com/quickwit-oss/tantivy/issues/1937) (@PSeitz)
  - Faster fast field range queries using SIMD [#1954](https://github.com/quickwit-oss/tantivy/issues/1954) (@fulmicoton)
  - Improve fast field range query performance [#1864](https://github.com/quickwit-oss/tantivy/issues/1864) (@PSeitz)
- Make BM25 scoring more flexible [#1855](https://github.com/quickwit-oss/tantivy/issues/1855) (@alexcole)
- Switch fs2 to fs4 as it is now unmaintained and does not support illumos [#1944](https://github.com/quickwit-oss/tantivy/issues/1944) (@Toasterson)
- Made BooleanWeight and BoostWeight public [#1991](https://github.com/quickwit-oss/tantivy/issues/1991) (@fulmicoton)
- Make index compatible with virtual drives on Windows [#1843](https://github.com/quickwit-oss/tantivy/issues/1843) (@gyk)
- Add stop words for Hungarian language [#2069](https://github.com/quickwit-oss/tantivy/issues/2069) (@tnxbutno)
- Auto downgrade index record option, instead of vint error [#1857](https://github.com/quickwit-oss/tantivy/issues/1857) (@PSeitz)
- Enable range query on fast field for u64 compatible types [#1762](https://github.com/quickwit-oss/tantivy/issues/1762) (@PSeitz) [#1876]
- sstable
  - Isolating sstable and stacker in independent crates. [#1718](https://github.com/quickwit-oss/tantivy/issues/1718) (@fulmicoton)
  - New sstable format [#1943](https://github.com/quickwit-oss/tantivy/issues/1943)[#1953](https://github.com/quickwit-oss/tantivy/issues/1953) (@trinity-1686a)
  - Use DeltaReader directly to implement Dictionary::ord_to_term [#1928](https://github.com/quickwit-oss/tantivy/issues/1928) (@trinity-1686a)
  - Use DeltaReader directly to implement Dictionary::term_ord [#1925](https://github.com/quickwit-oss/tantivy/issues/1925) (@trinity-1686a)
- Add separate tokenizer manager for fast fields [#2019](https://github.com/quickwit-oss/tantivy/issues/2019) (@PSeitz)
- Make construction of LevenshteinAutomatonBuilder for FuzzyTermQuery instances lazy. [#1756](https://github.com/quickwit-oss/tantivy/issues/1756) (@adamreichold)
- Added support for madvise when opening an mmapped Index [#2036](https://github.com/quickwit-oss/tantivy/issues/2036) (@fulmicoton)
- Rename `DatePrecision` to `DateTimePrecision` [#2051](https://github.com/quickwit-oss/tantivy/issues/2051) (@guilload)
- Query Parser
  - Quotation mark can now be used for phrase queries. [#2050](https://github.com/quickwit-oss/tantivy/issues/2050) (@fulmicoton)
  - PhrasePrefixQuery is supported in the query parser via: `field:"phrase ter"*` [#2044](https://github.com/quickwit-oss/tantivy/issues/2044) (@adamreichold)
- Docs
  - Update examples for literate docs [#1880](https://github.com/quickwit-oss/tantivy/issues/1880) (@PSeitz)
  - Add ip field example [#1775](https://github.com/quickwit-oss/tantivy/issues/1775) (@PSeitz)
  - Fix doc store cache documentation [#1821](https://github.com/quickwit-oss/tantivy/issues/1821) (@PSeitz)
  - Fix BooleanQuery document [#1999](https://github.com/quickwit-oss/tantivy/issues/1999) (@RT_Enzyme)
  - Update comments in the faceted search example [#1737](https://github.com/quickwit-oss/tantivy/issues/1737) (@DawChihLiou)


Tantivy 0.19
================================
#### Bugfixes
- Fix missing fieldnorms for u64, i64, f64, bool, bytes and date [#1620](https://github.com/quickwit-oss/tantivy/pull/1620) (@PSeitz)
- Fix interpolation overflow in linear interpolation fastfield codec [#1480](https://github.com/quickwit-oss/tantivy/pull/1480) (@PSeitz @fulmicoton)

#### Features/Improvements
- Add support for `IN` in queryparser , e.g. `field: IN [val1 val2 val3]` [#1683](https://github.com/quickwit-oss/tantivy/pull/1683) (@trinity-1686a)
- Skip score calculation, when no scoring is required [#1646](https://github.com/quickwit-oss/tantivy/pull/1646) (@PSeitz)
- Limit fast fields to u32 (`get_val(u32)`) [#1644](https://github.com/quickwit-oss/tantivy/pull/1644) (@PSeitz)
- The `DateTime` type has been updated to hold timestamps with microseconds precision.
  `DateOptions` and `DatePrecision` have been added to configure Date fields. The precision is used to hint on fast values compression. Otherwise, seconds precision is used everywhere else (i.e terms, indexing) [#1396](https://github.com/quickwit-oss/tantivy/pull/1396) (@evanxg852000)
- Add IP address field type [#1553](https://github.com/quickwit-oss/tantivy/pull/1553) (@PSeitz)
- Add boolean field type [#1382](https://github.com/quickwit-oss/tantivy/pull/1382) (@boraarslan)
- Remove Searcher pool and make `Searcher` cloneable. (@PSeitz)
- Validate settings on create [#1570](https://github.com/quickwit-oss/tantivy/pull/1570) (@PSeitz)
- Detect and apply gcd on fastfield codecs [#1418](https://github.com/quickwit-oss/tantivy/pull/1418) (@PSeitz)
- Doc store
  - use separate thread to compress block store [#1389](https://github.com/quickwit-oss/tantivy/pull/1389) [#1510](https://github.com/quickwit-oss/tantivy/pull/1510) (@PSeitz @fulmicoton)
  - Expose doc store cache size [#1403](https://github.com/quickwit-oss/tantivy/pull/1403) (@PSeitz)
  - Enable compression levels for doc store [#1378](https://github.com/quickwit-oss/tantivy/pull/1378) (@PSeitz)
  - Make block size configurable [#1374](https://github.com/quickwit-oss/tantivy/pull/1374) (@kryesh)
- Make `tantivy::TantivyError` cloneable [#1402](https://github.com/quickwit-oss/tantivy/pull/1402) (@PSeitz)
- Add support for phrase slop in query language [#1393](https://github.com/quickwit-oss/tantivy/pull/1393) (@saroh)
- Aggregation
  - Add aggregation support for date type [#1693](https://github.com/quickwit-oss/tantivy/pull/1693)(@PSeitz)
  - Add support for keyed parameter in range and histogram aggregations [#1424](https://github.com/quickwit-oss/tantivy/pull/1424) (@k-yomo)
  - Add aggregation bucket limit [#1363](https://github.com/quickwit-oss/tantivy/pull/1363) (@PSeitz)
- Faster indexing
  - [#1610](https://github.com/quickwit-oss/tantivy/pull/1610) (@PSeitz)
  - [#1594](https://github.com/quickwit-oss/tantivy/pull/1594) (@PSeitz)
  - [#1582](https://github.com/quickwit-oss/tantivy/pull/1582) (@PSeitz)
  - [#1611](https://github.com/quickwit-oss/tantivy/pull/1611) (@PSeitz)
  - Added a pre-configured stop word filter for various language [#1666](https://github.com/quickwit-oss/tantivy/pull/1666) (@adamreichold)

Tantivy 0.18
================================

- For date values `chrono` has been replaced with `time` (@uklotzde) #1304 :
  - The `time` crate is re-exported as `tantivy::time` instead of `tantivy::chrono`.
  - The type alias `tantivy::DateTime` has been removed.
  - `Value::Date` wraps `time::PrimitiveDateTime` without time zone information.
  - Internally date/time values are stored as seconds since UNIX epoch in UTC.
  - Converting a `time::OffsetDateTime` to `Value::Date` implicitly converts the value into UTC.
    If this is not desired do the time zone conversion yourself and use `time::PrimitiveDateTime`
    directly instead.
- Add [histogram](https://github.com/quickwit-oss/tantivy/pull/1306) aggregation (@PSeitz)
- Add support for fastfield on text fields (@PSeitz)
- Add terms aggregation (@PSeitz)
- Add support for zstd compression (@kryesh)

Tantivy 0.18.1
================================
- Hotfix: positions computation.  #1629 (@fmassot, @fulmicoton, @PSeitz)

Tantivy 0.17
================================

- LogMergePolicy now triggers merges if the ratio of deleted documents reaches a threshold (@shikhar @fulmicoton) [#115](https://github.com/quickwit-oss/tantivy/issues/115)
- Adds a searcher Warmer API (@shikhar @fulmicoton)
- Change to non-strict schema. Ignore fields in data which are not defined in schema. Previously this returned an error. #1211
- Facets are necessarily indexed. Existing index with indexed facets should work out of the box. Index without facets that are marked with index: false should be broken (but they were already broken in a sense). (@fulmicoton) #1195 .
- Bugfix that could in theory impact durability in theory on some filesystems [#1224](https://github.com/quickwit-oss/tantivy/issues/1224)
- Schema now offers not indexing fieldnorms (@lpouget) [#922](https://github.com/quickwit-oss/tantivy/issues/922)
- Reduce the number of fsync calls [#1225](https://github.com/quickwit-oss/tantivy/issues/1225)
- Fix opening bytes index with dynamic codec (@PSeitz) [#1278](https://github.com/quickwit-oss/tantivy/issues/1278)
- Added an aggregation collector for range, average and stats compatible with Elasticsearch. (@PSeitz)
- Added a JSON schema type @fulmicoton [#1251](https://github.com/quickwit-oss/tantivy/issues/1251)
- Added support for slop in phrase queries @halvorboe [#1068](https://github.com/quickwit-oss/tantivy/issues/1068)

Tantivy 0.16.2
================================

- Bugfix in FuzzyTermQuery. (transposition_cost_one was not doing anything)

Tantivy 0.16.1
========================

- Major Bugfix on multivalued fastfield.  #1151
- Demux operation (@PSeitz)

Tantivy 0.16.0
=========================

- Bugfix in the filesum check. (@evanxg852000) #1127
- Bugfix in positions when the index is sorted by a field. (@appaquet) #1125

Tantivy 0.15.3
=========================

- Major bugfix. Deleting documents was broken when the index was sorted by a field. (@appaquet, @fulmicoton) #1101

Tantivy 0.15.2
========================

- Major bugfix. DocStore still panics when a deleted doc is at the beginning of a block. (@appaquet) #1088

Tantivy 0.15.1
=========================

- Major bugfix. DocStore panics when first block is deleted. (@appaquet) #1077

Tantivy 0.15.0
=========================

- API Changes. Using Range instead of (start, end) in the API and internals (`FileSlice`, `OwnedBytes`, `Snippets`, ...)
  This change is breaking but migration is trivial.
- Added an Histogram collector. (@fulmicoton) #994
- Added support for Option<TCollector>.  (@fulmicoton)
- DocAddress is now a struct (@scampi) #987
- Bugfix consistent tie break handling in facet's topk (@hardikpnsp) #357
- Date field support for range queries (@rihardsk) #516
- Added lz4-flex as the default compression scheme in tantivy (@PSeitz) #1009
- Renamed a lot of symbols to avoid all uppercasing on acronyms, as per new clippy recommendation. For instance, RAMDirectory -> RamDirectory. (@fulmicoton)
- Simplified positions index format (@fulmicoton) #1022
- Moved bitpacking to bitpacker subcrate and add BlockedBitpacker, which bitpacks blocks of 128 elements (@PSeitz) #1030
- Added support for more-like-this query in tantivy (@evanxg852000) #1011
- Added support for sorting an index, e.g presorting documents in an index by a timestamp field. This can heavily improve performance for certain scenarios, by utilizing the sorted data (Top-n optimizations)(@PSeitz). #1026
- Add iterator over documents in doc store (@PSeitz). #1044
- Fix log merge policy (@PSeitz). #1043
- Add detection to avoid small doc store blocks on merge (@PSeitz). #1054
- Make doc store compression dynamic (@PSeitz). #1060
- Switch to json for footer version handling (@PSeitz). #1060
- Updated TermMerger implementation to rely on the union feature of the FST (@scampi) #469
- Add boolean marking whether position is required in the query_terms API call (@fulmicoton). #1070

Tantivy 0.14.0
=========================

- Remove dependency to atomicwrites #833 .Implemented by @fulmicoton upon suggestion and research from @asafigan).
- Migrated tantivy error from the now deprecated `failure` crate to `thiserror` #760. (@hirevo)
- API Change. Accessing the typed value off a `Schema::Value` now returns an Option instead of panicking if the type does not match.
- Large API Change in the Directory API. Tantivy used to assume that all files could be somehow memory mapped. After this change, Directory return a `FileSlice` that can be reduced and eventually read into an `OwnedBytes` object. Long and blocking io operation are still required by they do not span over the entire file.
- Added support for Brotli compression in the DocStore. (@ppodolsky)
- Added helper for building intersections and unions in BooleanQuery (@guilload)
- Bugfix in `Query::explain`
- Removed dependency on `notify` #924. Replaced with `FileWatcher` struct that polls meta file every 500ms in background thread. (@halvorboe @guilload)
- Added `FilterCollector`, which wraps another collector and filters docs using a predicate over a fast field (@barrotsteindev)
- Simplified the encoding of the skip reader struct. BlockWAND max tf is now encoded over a single byte. (@fulmicoton)
- `FilterCollector` now supports all Fast Field value types (@barrotsteindev)
- FastField are not all loaded when opening the segment reader. (@fulmicoton)
- Added an API to merge segments, see `tantivy::merge_segments` #1005. (@evanxg852000)

This version breaks compatibility and requires users to reindex everything.

Tantivy 0.13.2
===================

Bugfix. Acquiring a facet reader on a segment that does not contain any
doc with this facet returns `None`. (#896)

Tantivy 0.13.1
===================

Made `Query` and `Collector` `Send + Sync`.
Updated misc dependency versions.

Tantivy 0.13.0
======================

Tantivy 0.13 introduce a change in the index format that will require
you to reindex your index (BlockWAND information are added in the skiplist).
The index size increase is minor as this information is only added for
full blocks.
If you have a massive index for which reindexing is not an option, please contact me
so that we can discuss possible solutions.

- Bugfix in `FuzzyTermQuery` not matching terms by prefix when it should (@Peachball)
- Relaxed constraints on the custom/tweak score functions. At the segment level, they can be mut, and they are not required to be Sync + Send.
- `MMapDirectory::open` does not return a `Result` anymore.
- Change in the DocSet and Scorer API. (@fulmicoton).
A freshly created DocSet point directly to their first doc. A sentinel value called TERMINATED marks the end of a DocSet.
`.advance()` returns the new DocId. `Scorer::skip(target)` has been replaced by `Scorer::seek(target)` and returns the resulting DocId.
As a result, iterating through DocSet now looks as follows

```rust
let mut doc = docset.doc();
while doc != TERMINATED {
   // ...
   doc = docset.advance();
}
```

The change made it possible to greatly simplify a lot of the docset's code.

- Misc internal optimization and introduction of the `Scorer::for_each_pruning` function. (@fulmicoton)
- Added an offset option to the Top(.*)Collectors. (@robyoung)
- Added Block WAND. Performance on TOP-K on term-unions should be greatly increased. (@fulmicoton, and special thanks
to the PISA team for answering all my questions!)

Tantivy 0.12.0
======================

- Removing static dispatch in tokenizers for simplicity. (#762)
- Added backward iteration for `TermDictionary` stream. (@halvorboe)
- Fixed a performance issue when searching for the posting lists of a missing term (@audunhalland)
- Added a configurable maximum number of docs (10M by default) for a segment to be considered for merge (@hntd187, landed by @halvorboe #713)
- Important Bugfix #777, causing tantivy to retain memory mapping. (diagnosed by @poljar)
- Added support for field boosting. (#547, @fulmicoton)

## How to update?

Crates relying on custom tokenizer, or registering tokenizer in the manager will require some
minor changes. Check <https://github.com/quickwit-oss/tantivy/blob/main/examples/custom_tokenizer.rs>
to check for some code sample.

Tantivy 0.11.3
=======================

- Fixed DateTime as a fast field (#735)

Tantivy 0.11.2
=======================

- The future returned by `IndexWriter::merge` does not borrow `self` mutably anymore (#732)
- Exposing a constructor for `WatchHandle` (#731)

Tantivy 0.11.1
=====================

- Bug fix #729

Tantivy 0.11.0
=====================

- Added f64 field. Internally reuse u64 code the same way i64 does (@fdb-hiroshima)
- Various bugfixes in the query parser.
  - Better handling of hyphens in query parser. (#609)
  - Better handling of whitespaces.
- Closes #498 - add support for Elastic-style unbounded range queries for alphanumeric types eg. "title:>hello", "weight:>=70.5", "height:<200" (@petr-tik)
- API change around `Box<BoxableTokenizer>`. See detail in #629
- Avoid rebuilding Regex automaton whenever a regex query is reused. #639 (@brainlock)
- Add footer with some metadata to index files. #605 (@fdb-hiroshima)
- Add a method to check the compatibility of the footer in the index with the running version of tantivy (@petr-tik)
- TopDocs collector: ensure stable sorting on equal score. #671 (@brainlock)
- Added handling of pre-tokenized text fields (#642), which will enable users to
  load tokens created outside tantivy. See usage in examples/pre_tokenized_text. (@kkoziara)
- Fix crash when committing multiple times with deleted documents. #681 (@brainlock)

## How to update?

- The index format is changed. You are required to reindex your data to use tantivy 0.11.
- `Box<dyn BoxableTokenizer>` has been replaced by a `BoxedTokenizer` struct.
- Regex are now compiled when the `RegexQuery` instance is built. As a result, it can now return
an error and handling the `Result` is required.
- `tantivy::version()` now returns a `Version` object. This object implements `ToString()`

Tantivy 0.10.2
=====================

- Closes #656. Solving memory leak.

Tantivy 0.10.1
=====================

- Closes #544.  A few users experienced problems with the directory watching system.
Avoid watching the mmap directory until someone effectively creates a reader that uses
this functionality.

Tantivy 0.10.0
=====================

*Tantivy 0.10.0 index format is compatible with the index format in 0.9.0.*

- Added an API to easily tweak or entirely replace the
 default score. See `TopDocs::tweak_score`and `TopScore::custom_score` (@fulmicoton)
- Added an ASCII folding filter (@drusellers)
- Bugfix in `query.count` in presence of deletes (@fulmicoton)
- Added `.explain(...)` in `Query` and `Weight` to (@fulmicoton)
- Added an efficient way to `delete_all_documents` in `IndexWriter` (@petr-tik).
  All segments are simply removed.

Minor
---------

- Switched to Rust 2018 (@uvd)
- Small simplification of the code.
Calling .freq() or .doc() when .advance() has never been called
on segment postings should panic from now on.
- Tokens exceeding `u16::max_value() - 4` chars are discarded silently instead of panicking.
- Fast fields are now preloaded when the `SegmentReader` is created.
- `IndexMeta` is now public.  (@hntd187)
- `IndexWriter` `add_document`, `delete_term`. `IndexWriter` is `Sync`, making it possible to use it with a `Arc<RwLock<IndexWriter>>`. `add_document` and `delete_term` can
only require a read lock. (@fulmicoton)
- Introducing `Opstamp` as an expressive type alias for `u64`. (@petr-tik)
- Stamper now relies on `AtomicU64` on all platforms (@petr-tik)
- Bugfix - Files get deleted slightly earlier
- Compilation resources improved (@fdb-hiroshima)

## How to update?

Your program should be usable as is.

### Fast fields

Fast fields used to be accessed directly from the `SegmentReader`.
The API changed, you are now required to acquire your fast field reader via the
`segment_reader.fast_fields()`, and use one of the typed method:

- `.u64()`, `.i64()` if your field is single-valued ;
- `.u64s()`, `.i64s()` if your field is multi-valued ;
- `.bytes()` if your field is bytes fast field.

Tantivy 0.9.0
=====================

*0.9.0 index format is not compatible with the
previous index format.*

- MAJOR BUGFIX :
  Some `Mmap` objects were being leaked, and would never get released. (@fulmicoton)
- Removed most unsafe (@fulmicoton)
- Indexer memory footprint improved. (VInt comp, inlining the first block. (@fulmicoton)
- Stemming in other language possible (@pentlander)
- Segments with no docs are deleted earlier (@barrotsteindev)
- Added grouped add and delete operations.
  They are guaranteed to happen together (i.e. they cannot be split by a commit).
  In addition, adds are guaranteed to happen on the same segment. (@elbow-jason)
- Removed `INT_STORED` and `INT_INDEXED`. It is now possible to use `STORED` and `INDEXED`
  for int fields. (@fulmicoton)
- Added DateTime field (@barrotsteindev)
- Added IndexReader. By default, index is reloaded automatically upon new commits (@fulmicoton)
- SIMD linear search within blocks (@fulmicoton)

## How to update ?

tantivy 0.9 brought some API breaking change.
To update from tantivy 0.8, you will need to go through the following steps.

- `schema::INT_INDEXED` and `schema::INT_STORED`  should be replaced by `schema::INDEXED` and `schema::INT_STORED`.
- The index now does not hold the pool of searcher anymore. You are required to create an intermediary object called
`IndexReader` for this.

    ```rust
    // create the reader. You typically need to create 1 reader for the entire
    // lifetime of you program.
    let reader = index.reader()?;

    // Acquire a searcher (previously `index.searcher()`) is now written:
    let searcher = reader.searcher();

    // With the default setting of the reader, you are not required to
    // call `index.load_searchers()` anymore.
    //
    // The IndexReader will pick up that change automatically, regardless
    // of whether the update was done in a different process or not.
    // If this behavior is not wanted, you can create your reader with
    // the `ReloadPolicy::Manual`, and manually decide when to reload the index
    // by calling `reader.reload()?`.

    ```

Tantivy 0.8.2
=====================

Fixing build for x86_64 platforms. (#496)
No need to update from 0.8.1 if tantivy
is building on your platform.

Tantivy 0.8.1
=====================

Hotfix of #476.

Merge was reflecting deletes before commit was passed.
Thanks @barrotsteindev  for reporting the bug.

Tantivy 0.8.0
=====================

*No change in the index format*

- API Breaking change in the collector API. (@jwolfe, @fulmicoton)
- Multithreaded search (@jwolfe, @fulmicoton)

Tantivy 0.7.1
=====================

*No change in the index format*

- Bugfix: NGramTokenizer panics on non ascii chars
- Added a space usage API

Tantivy 0.7
=====================

- Skip data for doc ids and positions (@fulmicoton),
  greatly improving performance
- Tantivy error now rely on the failure crate (@drusellers)
- Added support for `AND`, `OR`, `NOT` syntax in addition to the `+`,`-` syntax
- Added a snippet generator with highlight (@vigneshsarma, @fulmicoton)
- Added a `TopFieldCollector` (@pentlander)

Tantivy 0.6.1
=========================

- Bugfix #324. GC removing was removing file that were still in useful
- Added support for parsing AllQuery and RangeQuery via QueryParser
  - AllQuery: `*`
  - RangeQuery:
    - Inclusive `field:[startIncl to endIncl]`
    - Exclusive `field:{startExcl to endExcl}`
    - Mixed `field:[startIncl to endExcl}` and vice versa
    - Unbounded `field:[start to *]`, `field:[* to end]`

Tantivy 0.6
==========================

Special thanks to @drusellers and @jason-wolfe for their contributions
to this release!

- Removed C code. Tantivy is now pure Rust. (@fulmicoton)
- BM25 (@fulmicoton)
- Approximate field norms encoded over 1 byte. (@fulmicoton)
- Compiles on stable rust (@fulmicoton)
- Add &[u8] fastfield for associating arbitrary bytes to each document (@jason-wolfe) (#270)
  - Completely uncompressed
  - Internally: One u64 fast field for indexes, one fast field for the bytes themselves.
- Add NGram token support (@drusellers)
- Add Stopword Filter support (@drusellers)
- Add a FuzzyTermQuery (@drusellers)
- Add a RegexQuery (@drusellers)
- Various performance improvements (@fulmicoton)_

Tantivy 0.5.2
===========================

- bugfix #274
- bugfix #280
- bugfix #289

Tantivy 0.5.1
==========================

- bugfix #254 : tantivy failed if no documents in a segment contained a specific field.

Tantivy 0.5
==========================

- Faceting
- RangeQuery
- Configurable tokenization pipeline
- Bugfix in PhraseQuery
- Various query optimisation
- Allowing very large indexes
  - 64 bits file address
  - Smarter encoding of the `TermInfo` objects

Tantivy 0.4.3
==========================

- Bugfix race condition when deleting files. (#198)

Tantivy 0.4.2
==========================

- Prevent usage of AVX2 instructions (#201)

Tantivy 0.4.1
==========================

- Bugfix for non-indexed fields. (#199)

Tantivy 0.4.0
==========================

- Raise the limit of number of fields (previously 256 fields) (@fulmicoton)
- Removed u32 fields. They are replaced by u64 and i64 fields (#65) (@fulmicoton)
- Optimized skip in SegmentPostings (#130) (@lnicola)
- Replacing rustc_serialize by serde. Kudos to  benchmark@KodrAus and @lnicola
- Using error-chain (@KodrAus)
- QueryParser: (@fulmicoton)
  - Explicit error returned when searched for a term that is not indexed
  - Searching for a int term via the query parser was broken `(age:1)`
  - Searching for a non-indexed field returns an explicit Error
  - Phrase query for non-tokenized field are not tokenized by the query parser.
- Faster/Better indexing (@fulmicoton)
  - using murmurhash2
  - faster merging
  - more memory efficient fast field writer (@lnicola )
  - better handling of collisions
  - lesser memory usage
- Added API, most notably to iterate over ranges of terms (@fulmicoton)
- Bugfix that was preventing to unmap segment files, on index drop (@fulmicoton)
- Made the doc! macro public (@fulmicoton)
- Added an alternative implementation of the streaming dictionary (@fulmicoton)

Tantivy 0.3.1
==========================

- Expose a method to trigger files garbage collection

Tantivy 0.3
==========================

Special thanks to @Kodraus @lnicola @Ameobea @manuel-woelker @celaus
for their contribution to this release.

Thanks also to everyone in tantivy gitter chat
for their advise and company :)

<https://gitter.im/tantivy-search/tantivy>

Warning:

Tantivy 0.3 is NOT backward compatible with tantivy 0.2
code and index format.
You should not expect backward compatibility before
tantivy 1.0.

New Features
------------

- Delete. You can now delete documents from an index.
- Support for windows (Thanks to @lnicola)

Various Bugfixes & small improvements
----------------------------------------

- Added CI for Windows (<https://ci.appveyor.com/project/fulmicoton/tantivy>)
Thanks to @KodrAus ! (#108)
- Various dependy version update (Thanks to @Ameobea) #76
- Fixed several race conditions in `Index.wait_merge_threads`
- Fixed #72. Mmap were never released.
- Fixed #80. Fast field used to take an amplitude of 32 bits after a merge. (Ouch!)
- Fixed #92. u32 are now encoded using big endian in the fst
  in order to make there enumeration consistent with
  the natural ordering.
- Building binary targets for tantivy-cli (Thanks to @KodrAus)
- Misc invisible bug fixes, and code cleanup.
- Use
