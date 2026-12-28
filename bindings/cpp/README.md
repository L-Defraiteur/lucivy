# lucivy-cpp

**One index answers every question, and every answer is checked.** The default index answers exact substrings, matches across separators, typos across token boundaries, regular expressions and two-character needles — with BM25 and the exact bytes of every match — and nothing to configure per question; the ground-truth harness compares every answer to a scan of the files. From C++. Runs in your process, in your transaction (`lucivy::BlobBackend`), and the same engine runs in the browser. Powered by Rust via a CXX bridge, MIT.

Version 4.6.3 — the lucivy engine of the same number (SFX v3 suffix index, the shared dictionary by default).

### What's new in 4.6.9

- **Commits of several indexes at once no longer freeze the process.** With as many commits waiting at once as
  scheduler threads, nothing ran any more; the waits now do the work they wait for.
- **A delete file left by a refused commit no longer stops the next commits** of that index, even after a reopen.
- **A search is prepared and run in one view of each shard**: a merge in between no longer drops documents, and
  `disjunction_max` queries find the documents of every shard.
- Nothing to change in an index, and the form does not change.

### What's new in 4.6.8

- **A search's results are read in the view they were found in.** If a commit, a merge or another search reloaded
  the index between a search and the reading of its results, the read could fail, or silently return another
  document. Results now keep their view; nothing to change in an index, and the form does not change.

### What's new in 4.6.7

- **Words of the shared dictionary are no longer lost** when commits, searches, merges or reloads cross on the same
  index (`sfx_version` 4). In some of those orders a commit could leave words without their text: the documents were
  there, but a search no longer found them, and the loss stayed after a reopen. 4.6.7 closes every such window we
  found; a commit that would write such a word now fails instead of writing it.
- **An index already damaged by that loss no longer opens in silence**: opening it fails with an error that names the
  missing dictionary file. Rebuild that index from your documents (or restore a copy taken before the damage); nothing
  else has to change. Indexes that are whole open as they are: the form of the index does not change, and 4.6.6 still
  opens what 4.6.7 writes.
- **An index that opens may still have lost words before this version.** In the main loss, the `meta.json` a commit
  wrote no longer named the texts it lost: no file is missing, the index opens without an error, and those words stay
  unfindable. The check, `check_dictionary`, exists in Rust (`ShardedHandle`), Python and Node.js, not in this
  binding yet: run it from one of those on a copy of the index; if it finds any, rebuild the index from its documents.
- **Two new settings, both with a default that needs no change**:
  - a writer that is dropped waits up to 5 s for its workers and its dictionary fold before letting go
    (`IndexWriterOptions::drop_wait` in the Rust engine), and says so in the log past it;
  - `LUCIVY_DICT_WAIT_MS` (environment variable read by `lucivy-core`, default 30000): how long a search waits for a dictionary fold in
    progress; past it, it answers from the not-yet-folded texts, with the same documents, and says so once in the log.

### What's new in 4.6.6

- **Each published crate takes its siblings at their exact version**: a `lucivy-core` from crates.io no longer
  builds on the newest engine of the 4.x line.

### What's new in 4.6.5

- **A long value no longer explodes the memory of a search**, on an index without positions (48 letters: past 24 GB
  before, 0.01 s now), nor a strict passage through an indentation on an index with positions. Same results.
- **A search ignoring separators no longer misses a document** on an index without positions, when another word of
  the index extended one of its words. No index has to be rebuilt.
- **An older lucivy opens an index a newer one created**, when it reads its form: since 4.6.0 a new tagged index
  was refused by every older version, even one patch back. Indexes already marked stay refused by older versions until
  4.6.5 commits on them once.

### What's new in 4.6.3

- **Fix: `close()` after a tagged commit cut before the root** leaves the shard ahead as it is, as a death would, and
  says so; it used to commit it under the current generation, and the document of the failed commit stayed served.
- **The C++ binding speaks tagged generations** (`commit_tagged`, `revert_to`, `tagged_generations`, …), and its
  `rollback()` now drops what was not committed.

### What's new in 4.6.2

- **Fix: the first write into a small index no longer costs ~24 MiB per shard.** The shard dictionary's lookup cache was
  a fixed 64 MB table; it now starts at 64 KB and grows with the dictionary. `lookup_cache_min_slots` and
  `lookup_cache_max_slots` in the schema config bound it per index, for a host holding many bases.

### What's new in 4.6.1

- **Fix: a rare deadlock between the garbage collection and a reloading reader**, seen on machines with few cores (the
  CI froze six hours): the collection now skips its turn instead of waiting for the reader's lock.
- **A writer born at the first write, and a writer budget per index**: `lazy_writer`, `writer_threads` and
  `writer_heap` in the schema config, stored with the index. Nothing changes without them.
- **Fix:** `dictionary_wait` comes back from the stored config.

### What's new in 4.6.0

- **A tagged commit writes nothing in a shard that took no change.** A one-document `commit_tagged` used to commit
  the four shards and rewrite five files in each; a shard that took no change is now left untouched, and its state at
  a generation is its meta of the floor of that generation. `revert_to`, `open_read_only_at`, `release_below` and
  `tagged_generations` follow the floor.
- **`.managed.json` is made durable once per commit**, not at every new file: about half the `fsync` of a small commit
  under the default directory.
- **One-way:** an index a 4.6 writer committed says `min_lucivy` 4.6.0; an older lucivy refuses to open it (going back
  means reindexing).

### What's new in 4.5.1

- **The budget and multi-field queries see every shard.** In 4.5.0, `contains` over several `fields` and
  `contains_split` under a `budget` only searched the first shard of a sharded index. Fixed.
- **`contains` reads `fields` at any distance**, exact included, and a single field given as `fields`.

### What's new in 4.5.0

The engine gains error budgets for fuzzy queries over several words or fields (`contains_split` with `budget`,
`contains` with `fields`), through the JSON query. Nothing changes by default.

### What's new in 4.4.1

Fixes to the tagged generations of the Rust core (`lucivy-core`), which this binding does not expose yet. Nothing
changes for it.

### What's new in 4.4.0

The engine gains tagged generations, in its Rust core only (`lucivy-core`); this binding does not expose them yet and behaves as in 4.3.13. An index tagged by a 4.4 caller is refused by 4.3.13 and needs 4.4.0.

### What's new in 4.3.13

A patch release with one safeguard, ahead of 4.4. The index format is unchanged.

- **An index that a newer lucivy marked is refused, by name.** The index settings gain `min_lucivy`; an older lucivy refuses to open such an index before any writer or garbage collection, and says which version it needs. lucivy 4.4 will write it on the indexes that keep tagged generations, which an older garbage collector would delete. Indexes written so far do not carry it and open as before.

### What's new in 4.3.12

A patch release with one fix. The index format is unchanged.

- **The dictionary compaction no longer loses words.** A word whose text the compaction had removed could come back in a new document with its old id and no text: that document stopped coming out for the word, exact or fuzzy, silently. The shards' commit now forgets its pending words, and the compaction removes the ids it drops. As a safety net, a dead text is kept one more cycle in a reprieve, still read; `maintain` names any text taken back from it, and `check_dictionary` counts them apart. Words lost before 4.3.12 come back by rebuilding the index.

### What's new in 4.3.11

A patch release with one fix. The index format is unchanged.

- **A long fuzzy query on an index without positions no longer reads every candidate value whole.** Such an index verifies its candidates on the stored text. A fuzzy query is cut into pieces, one of which every occurrence holds intact, and a short piece can be common: every value holding it went whole through the edit distance of a long needle. The distance now runs only around the occurrences of the pieces, with the same occurrences and spans: a 230-byte query at distance 1 went from 6.8 s to 0.19 s on 20 000 source files.

### What's new in 4.3.10

A patch release with one fix and one warning. The index format is unchanged.

- **The same documents get the same scores, to the bit, whatever segments they were written in.** A query that sums several clauses (a `parse` of plain words, a `boolean` of `should` clauses) added their scores in f32 in an order that depended on the segment layout, so two indexes of the same documents could differ by one ulp. The sum is now kept in f64 and rounded once.
- **`indexed: false` on a `text` or `string` field is reported.** Those fields are always indexed; the option was silently ignored. Building the schema now prints a warning per such field, and `lucivy_core::handle::schema_warnings` returns the same warnings without creating an index. Indexing itself is unchanged.

### What's new in 4.3.9

A patch release with one fix. The index format is unchanged.

- **Filtered searches use the average length of the documents they admit.** A search restricted to a set of document ids already counted the number of documents and the word frequencies in that set (4.3.7), but it kept the average field length of the whole index. When the index holds documents the filter hides (older versions of the same content, much longer), every length normalisation moved and ranks changed: on the code index of a repository, 11 of 15 queries ranked differently from an index of the visible documents alone, scores up to 69 % off. The average length is now the admitted documents', and ranks match.

### What's new in 4.3.8

A patch release. The index format is unchanged.

- **Merges forget the words of deleted documents.** A merge kept, in the merged segment, the id of every word whose documents had all been deleted, with empty postings, so the shard dictionary could never drop its text. A merge now keeps only the words that still have a live document. On the index of a 90 000-document code repository, after purging 8 809 stale documents and compacting, the index went from 4.27 GB to 1.30 GB, then to 1.16 GB with the dictionary compaction below.
- **A shard compacted down to one segment drops its deleted documents.** Compaction only merged groups of two segments or more, so the last segment of a shard kept its deletions for ever. It is now rewritten when it holds deleted documents.
- **No cache directory left behind.** The cache directory of an index on a `BlobBackend` is removed when the index is dropped, also when its creation or opening fails.

### What's new in 4.3.7

A patch release with one fix. The index format is unchanged.

- **Filtered searches rank like their subset.** A search restricted to a set of document ids (`allowedIds`) scored with the document count of the whole index but the word frequencies of the subset, which pushed its scores far off (2.26 instead of 0.05 in the test). It now scores as if the index held only the allowed documents.

### What's new in 4.3.6

A patch release with one addition. The index format is unchanged.

- **Check an index for words lost before 4.3.5.** `checkDictionary()` (Node.js), `check_dictionary()` (Python and Rust) counts the words the shard dictionary lost in an index written before 4.3.5, and says in plain words whether the index must be rebuilt. Read-only.

### What's new in 4.3.5

A patch release with one fix. The index format is unchanged, but **an index built while background merges ran between commits may have lost words: rebuild it** (see the changelog).

- **No more documents silently missing from results.** A background merge that started between two commits made the segments written since the last commit look committed, so their new words were never added to the shard dictionary and were then deleted. Documents using those words dropped out of fuzzy searches entirely, and out of exact searches for the words only they contained. New words are now always kept.

### What's new in 4.3.4

A patch release about closing an index. The index format is unchanged.

- **`close()` returns once the index is really released.** It used to return when its actors had acknowledged the shutdown, slightly before they were destroyed: their shards and storage could still be held for a moment after `close()` returned, so reopening the same index right away could find it busy. `close()` now waits for the destruction of every actor, and of the messages still queued to them.
- **Stopping a scheduler no longer hangs, even rarely.** A thread pool being shut down could miss its wake-up and never return.

### What's new in 4.3.3

A patch release with one fix. The index format is unchanged.

- **A failed `close()` still stops the index.** When closing failed (for example because the index directory had been deleted), `close()` returned the error before stopping its thread pools, and their actors kept the shards and their storage until the process ended. `close()` now attempts every write, stops and joins its pools whatever happens, then returns the first error; a handle whose close failed is closed like any other.

### What's new in 4.3.2

A patch release of four search fixes. The index format is unchanged.

- **Long passages are found again.** A `contains` of a sentence copied from a document no longer stops finding it past about 48 bytes.
- **Long fuzzy queries are fast.** A 200-word text searched at distance 1 takes 96 ms instead of 15.8 s on a sharded index.
- **Both apostrophes match.** « Vue d'ensemble » finds « Vue d’ensemble » and the other way round, on existing indexes too.
- **Unknown query keys are reported.** `boost`, `offset`, `slop` or a typo are named by `query_warnings` instead of being ignored silently.

### What's new in 4.3.1

A patch release that fixes concurrency between searches and writes. The index format is unchanged.

- **Searches during commits no longer lose writes.** A BM25 statistic read across two states of the index made a search panic. The panic took down the shard serving it, and documents disappeared behind commits that returned `Ok`, or later commits froze. The statistic is now bounded, and a search that panics answers an error instead of killing the shard.
- **One commit in flight per shard.** Writes, commits and drains that arrive meanwhile wait, and run when it ends, in their order.
- **Closing commits, always.** Dropping an index without `close()` now commits what was still queued. Writes to a shard without a writer are reported by the next commit instead of being dropped silently.
- The browser playground starts its engine only on a cross-origin isolated page. A hard reload no longer leaves it dead.

### What's new in 4.3

- **Indexing 48 → 35 s on the same index.** The whole kernel (Linux 7.2,
  101 141 files, 941 MB) on a 24-core machine, the same 308 segments, the
  same ids minted, the same answers. Four pieces, none of them an option: a
  derived group index next to every dictionary generation (`.pidx`, 2.5 % of
  the `.sfx`, rebuilt in RAM when an older index lacks it) that reaches the
  right parent group by binary search instead of reading every header
  before it; the commit no longer stops the world to forget its pending
  texts (they live by commit epoch and are dropped whole — 6.7 s of serial
  path gone); the suffix collector allocates per token instead of per
  occurrence; and a text minted since the last fold is found in the pending
  table before every FST part is walked (FST walks 68 → 38 s of CPU).
- **Two exactness fixes, present since 4.0.0.** A segment holding few of a
  candidate list's ids kept one item per id and lost the repeated
  occurrences of a needle inside one token (`0xdedede00` for `de`) — whether
  a segment took that path depended on its size, so the same corpus was
  exact at 16 writer threads and lost 3 spans of 7.9 M at 24. And relaxed
  separators could report a match ending inside a multi-byte character
  (`D\n,,“underscan`): a word's content overlap was taken from the word
  after the next when the next one began with a three-byte character, and
  an anchored word candidate was accepted at any suffix. Both fixed on the
  query side (an existing index answers exactly with the new reader), the
  second at indexing too; tests red on the old code.
- **The segment's dictionary pair is named for what it is:**
  `<uuid>.<field>.minted.termtexts` and `.minted.sfx` (the texts a segment
  minted first and the FST over them, folded into the next generation),
  instead of `.newtexts` / `.newsfx`. Every reader still opens the old names.
- **Compatibility**: 4.2 opens a 4.3 index and 4.3 opens 3.0.x to 4.2 indexes
  as before; the only thing 4.2 cannot do is fold the pairs a 4.3 writer left
  pending after a crash (a cleanly closed index has none). Every binding
  already had `update` (delete by `_node_id` and add) — editing one file
  costs that file, not a rebuild.

### What's new in 4.2

- **Indexing twice as fast, the same index** — the whole Linux kernel on a 24-core machine: 97 → 48 s, same files, same answers, same query times. The writer's threads follow the cores up to 16 with unchanged per-thread budgets (8 cores or fewer: no change; `LUCIVY_WRITER_THREADS`, `LUCIVY_WRITER_HEAP`, `LUCIVY_SFX_HEAP` still override), a lock-free cache of the dictionary ids already found (every hit verified on the stored texts), background folds kept in the background, and a three-times-faster dictionary compaction.
- **A search no longer reads any document**: `lucivy_search` and `lucivy_search_with_highlights` take the id from the fast field (5 202 hits: 1.6 ms instead of 114).
- **Spans only when a highlight sink asks** — `de` on the kernel 574 → 442 ms, 337 → 190 ms without positions.
- **Compatibility**: nothing changes on disk; 4.1 opens a 4.2 index.

### What's new in 4.1

- **`"positions": false` in the schema object — an index half the size** (`lucivy_create`, `lucivy_create_with_blob_store`). The postings keep each token's documents and frequencies instead of its positions, and no position sidecar is written: the whole Linux kernel (101 141 files, 941 MB of text) 5 289 → 2 598 MB, ×2.8 its text instead of ×5.6; 10 000 files −37 %. Nothing is rebuilt when the index opens, and indexing is a little faster (109 → 101 s). Every match is found as candidate documents and verified on the stored text with the ground truth's own definitions: same documents, same spans, same scores, the ground-truth panel 10/10. Some queries pay for it (whole kernel, file cache warm): literal substrings 11-19 → 27-56 ms (the documents found are re-read), a one-edit fuzzy 50 → 200 ms; others get faster — a regex 237 → 22 ms, a two-character needle 630-700 → 330 ms. Every text field must be stored (the default); excludes `derived_in_ram`; fixed at creation. An index created this way cannot be searched by 4.0.x (it opens, and every search fails: `sfxpost: invalid V2 format`)
- **Fix: one occurrence, one span.** In relaxed mode a needle that ends a word cut into chunks — `lock` in `superblock` — came back twice, and counted twice in the score (542 duplicated spans for `lock` over 10 000 kernel files, since the v3 engine, 4.0.2 included); the ground-truth harness now counts duplicates too

### What's new in 4.0.0

- **The index is 3.7× smaller** — the whole Linux kernel: 18 057 MB in 3.0.8, 4 938 MB in 4.0, 3 344 MB with `"derived_in_ram": true`; same answers, same spans, checked against the files ([the comparison with Elasticsearch and tantivy](https://github.com/L-Defraiteur/lucivy/blob/main/docs/compare-engines-2026-09-05.md))
- **`lucivy_create` takes a full schema object** — the shared dictionary is the default, `"shared_dictionary": false` keeps a suffix FST per segment (indexing ×1.5 faster, an index 23 % bigger); `"shared_dictionary": true` (one dictionary of token texts per shard instead of one per segment: 23 % smaller on the kernel, cold queries ×0.8-1.6, same answers) and `"derived_in_ram": true` (the three derived sidecars rebuilt byte for byte when the index opens: about a third less on disk, the open pays, never a query); both off by default, fixed at creation, also for `lucivy_create_with_backend`
- **`"dictionary_wait": false` in the schema object** — shared dictionary only: a commit returns before the shard's new texts are merged into the dictionary (a background task does it) and, by default, a search waits for that merge so that its cost never depends on when it runs. Indexing with the dictionary costs ×1.5 (the kernel: 107 s against 56)
- **Compatibility contract** — 4.0 opens a 3.0.x index and returns what 3.0.x returned (checked against a fixture the published 3.0.8 wheel built); 3.0.x does not open a 4.0 index; the first commit converts for good

### Against Elasticsearch and tantivy — one corpus, one truth

Same 93 983 Linux kernel files, 857 MB of text. Each engine is configured at its best for substring search, not at its default: Elasticsearch 8.19 with a trigram analyzer plus a `wildcard` field for regexes, tantivy 0.25 with its `NgramTokenizer`. The truth of every row is the same byte-by-byte scan of the files; a lucivy count is right only when its documents **and** its byte spans match it. On the substring itself all three agree to the document; where they part:

| asked | truth | lucivy | Elasticsearch | tantivy |
|---|---|---|---|---|
| `spin_lock`, separators relaxed (also `spin lock`, `spin-lock`, `spinlock`) | 9 552 | **9 552**, 23 ms | 6 577 — not with this analyzer: its trigrams carry the underscore | 6 601 — relaxed is the only mode it has: the separator never enters its index |
| `spinlokc`, two edits, across the token boundary | 10 034 | **10 034**, 148 ms | 3 549 — fuzziness compares whole terms | 6 557 — same |
| `spin_lock_[a-z]+`, a regex, case folded | 5 510 | **5 510**, 219 ms | 5 510 on the wildcard field, 1 ms warm — as `[a-zA-Z]+`: Lucene's `case_insensitive` folds a pattern's literals, not its character classes | 0 — terms are already cut |
| `de`, two characters | 93 009 | **93 009**, 7.7 M spans, 561 ms | 0, silently | 0, silently |
| `retur -ENOMEM`, a fuzzy phrase | 14 449 | **14 449**, 30 ms | 14 446 (`span_near`), 24 ms — it does this well | — |
| **where it matched**: `mutex_lock`, 5 145 documents | 20 797 spans | **all 20 797, 15 ms** | `highlight` on the top 200: 179 ms | verifying 5 145 stored texts: 96 ms |
| your index **in your transaction** | — | **yes**: pluggable store, one commit for your rows and the index, rollback included | no: a server next to your database, a synchronisation to write | no: its own directory, its own commit |
| shards and nodes scoring **as one index**, as a library | — | **yes**, asserted by `test_federated_search` | yes, as a cluster | no: one index, one scale of scores |

Where a cell says "not with this analyzer", a purpose-built analyzer or plugin may get closer, at the price of designing it, configuring it and reindexing. Every question in the table is answered by lucivy's default index with nothing to configure, and each answer is checked. Sizes, indexing times and the full generated report: [docs/compare-engines-2026-09-05.md](https://github.com/L-Defraiteur/lucivy/blob/main/docs/compare-engines-2026-09-05.md); `benches/compare_engines.sh` replays it.

## Build

```bash
cargo build -p lucivy-cpp --release
```

This produces a static library and CXX-generated headers. Link against `liblucivy_cpp.a` and include the generated `lib.rs.h`; add `-I bindings/cpp/include` for the `lucivy/blob_backend.h` header it depends on. The in-memory reference backend (`mem_blob_backend.cc`) is compiled into the library.

## Quick start

```cpp
#include "lucivy/src/lib.rs.h"

auto index = lucivy::lucivy_create(
    "/tmp/my_index",
    R"([{"name":"body","type":"text","stored":true}])",
    1  // shards
);

index->add(1, R"({"body":"The pthread_mutex_lock function acquires a mutex"})");
index->add(2, R"({"body":"Use std::lock_guard for RAII mutex management"})");
index->commit();

// Substring search — finds "mutex" inside "pthread_mutex_lock"
auto results = index->search(R"({"type":"contains","field":"body","value":"mutex"})", 10);
for (const auto& r : results) {
    std::cout << "doc=" << r.doc_id << " score=" << r.score << std::endl;
}
```

## API

### Lifecycle

```cpp
// Create a new index
// fields_json: JSON array of field definitions
// Supported types: "text", "u64", "i64", "f64", "bool", "date"
auto index = lucivy::lucivy_create(path, fields_json, shards);

// Or a full schema object. "shared_dictionary": one dictionary per shard
// instead of one per segment — about 20 % less disk and RAM, queries
// slightly slower at cold cache (roughly x1.2 to x1.6 on exact queries,
// fuzzy ones faster), same answers. Fixed at creation.
auto compact = lucivy::lucivy_create(path,
    R"({"fields":[{"name":"body","type":"text"}],"shards":2,"shared_dictionary":true})", 1);
// "derived_in_ram": the three derived sidecars of each segment (about a
// third of the index) rebuilt in RAM at open instead of written.
auto lean = lucivy::lucivy_create(path,
    R"({"fields":[{"name":"body","type":"text"}],"shared_dictionary":true,"derived_in_ram":true})", 1);
// "positions": false (4.1): the postings keep documents and frequencies,
// not positions, and no position sidecar is written — about half the
// index. Every match is verified on the stored text: same answers;
// literal queries pay a re-read of the documents found, regexes get
// faster. Text fields must be stored (the default); excludes
// "derived_in_ram". Fixed at creation.
auto half = lucivy::lucivy_create(path,
    R"({"fields":[{"name":"body","type":"text"}],"positions":false})", 1);

// Open an existing index
auto index = lucivy::lucivy_open(path);

// Commit pending changes
index->commit();

// Flush + release writer lock (index data stays on disk)
index->close();

// Delete the whole index: close it, then remove its directory.
// The instance is disarmed afterwards: every call returns an error
// (num_docs() and index_bytes() answer 0, get_schema() is empty).
index->drop_index();
```

`rollback()` drops every change not yet committed (since 4.6.3; before, it always failed and discarded nothing).

**Tagged generations** (since 4.6.3 in this binding): an index that follows its caller's own commits. `commit_tagged(g)` makes generation `g`; the caller notes `g` durably on its side, then `release_below(g)` frees the older ones. After a crash or a failed `commit_tagged`, `revert_to(g)` brings the index back to the generation the caller kept, bit for bit, and `tagged_generations()` (or `lucivy_tagged_generations_at(path)`, without opening the index) says where it stands. On a tagged index `commit()` is refused; `commit_keeping_generation()` commits a maintenance without making a generation.

### Documents

```cpp
// Add a single document (fields as JSON object)
index->add(1, R"({"body":"hello world","score":3.14})");

// Add multiple documents (JSON array, each must have "doc_id")
index->add_many(R"([{"doc_id":2,"body":"foo"},{"doc_id":3,"body":"bar"}])");

// Update (delete + re-add)
index->update(1, R"({"body":"updated content"})");

// Delete
index->remove(1);
index->commit();
```

### Search

All substring queries are cross-token: they match across token boundaries.

```cpp
// Substring
index->search(R"({"type":"contains","field":"body","value":"mutex"})", 10);

// Fuzzy substring (Levenshtein distance)
index->search(R"({"type":"contains","field":"body","value":"mutx","distance":1})", 10);

// Fuzzy substring with Jaro-Winkler similarity instead of an edit distance:
// a candidate matches when its similarity to the value is at least min_similarity
// (0..1); distance then only sizes the candidate window.
index->search(R"({"type":"contains","field":"body","value":"mutx","distance":2,
                 "fuzzy_metric":"jaro_winkler","min_similarity":0.85})", 10);

// Regex substring
index->search(R"({"type":"contains","field":"body","value":"lock.*mutex","regex":true})", 10);

// Prefix / startsWith
index->search(R"({"type":"startsWith","field":"body","value":"pthread"})", 10);

// Phrase — adjacent tokens in order
index->search(R"({"type":"phrase","field":"body","value":"mutex lock"})", 10);

// Multi-word — each word as contains, OR'd together
index->search(R"({"type":"contains_split","field":"body","value":"mutex lock"})", 10);

// Boolean
index->search(R"({"type":"boolean","must":[{"type":"contains","field":"body","value":"lock"}],"must_not":[{"type":"contains","field":"body","value":"clock"}]})", 10);

// With highlights (returns SearchResultWithHighlights with byte offsets)
auto results = index->search_with_highlights(R"({"type":"contains","field":"body","value":"mutex"})", 10);

// Pre-filtered by allowed doc IDs
rust::Vec<uint64_t> ids = {1, 2, 3};
auto results = index->search_filtered(query_json, 10, {ids.data(), ids.size()});
```

A plain JSON string instead of an object (`index->search("\"mutex lock\"", 10)`) runs a `contains_split` over every text field of the schema.

**`parse` — user-typed queries.** Takes a free-form string and one or more fields:

```cpp
// Plain words: OR of substring contains, per word x field
index->search(R"({"type":"parse","fields":["title","body"],"value":"mutex lock"})", 10);

// Boolean syntax: AND / OR / NOT, "quoted phrases", +required / -excluded, parentheses
index->search(R"({"type":"parse","fields":["body"],"value":"mutex AND (lock OR guard) NOT \"spin lock\" -clock"})", 10);
```

A value with none of the operators is an OR of `contains` per word and per field (words side by side are OR'd). A value with boolean syntax becomes a `boolean` query of `contains` clauses, with precedence NOT > AND > OR. Highlights are returned in both cases; `query_warnings()` tells you which path was taken.

**Filtering** on non-text fields:

```cpp
index->search(R"({
    "type":"contains","field":"body","value":"lock",
    "filters":[
        {"field":"category","op":"eq","value":"kernel"},
        {"field":"score","op":"gte","value":0.5}
    ]
})", 10);
```

Filter ops: `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in`, `not_in`, `between`, `starts_with`, `contains`.

### Query warnings

Before running a query, ask the engine what it will actually search and where it falls back to a brute-force scan. Returns an empty vector when nothing applies.

```cpp
auto warnings = index->query_warnings(R"({"type":"contains","field":"body","value":"a","distance":2})");
for (const auto& w : warnings) {
    std::cerr << "warning: " << std::string(w) << std::endl;
}
```

### Info

```cpp
index->num_docs();        // total documents across all shards
index->get_path();        // index directory path (empty for a served snapshot)
index->get_schema();      // vector of {name, type}
index->get_schema_json(); // full schema as JSON string
index->index_bytes();     // on-disk bytes of every searchable segment, all shards
```

### Maintenance

```cpp
// Commit, then merge the committed segments of every shard into groups of at
// most max_docs documents (SIZE_MAX: one segment per shard). Blocks until the
// merges are done; returns how many merge rounds reduced a shard's segment count.
size_t merges = index->compact(SIZE_MAX);

// Wait until no background merge is running on any shard. Do this before
// anything that is about to claim memory (a snapshot export, a preload).
// Returns how many rounds saw merge activity.
size_t active = index->wait_merges_quiet();
```

### Snapshots

```cpp
// Export to bytes
auto blob = index->export_snapshot();

// Export to file
index->export_snapshot_to("/backups/my_index.luce");

// Import from bytes (extracts every file into dest, writable)
auto restored = lucivy::lucivy_import_snapshot({blob.data(), blob.size()}, "/tmp/restored");

// Import from file
auto restored = lucivy::lucivy_import_snapshot_from("/backups/my_index.luce", "/tmp/restored");

// Serve a snapshot in place, without extracting it (read-only)
auto served = lucivy::lucivy_open_snapshot({blob.data(), blob.size()});
auto served = lucivy::lucivy_open_snapshot_from("/backups/my_index.luce");
```

`lucivy_open_snapshot` keeps the blob and serves slices of it: nothing is written to disk and the memory cost is the blob's own length. It answers exactly like the index the snapshot came from (same hits, same scores, same highlights). It is **read-only** by construction: `add`/`update`/`remove` are queued but `commit()` fails (and so does `close()`, which commits); `export_snapshot`, delta sync and `drop_index` are refused with an explicit error; `get_path()` is empty. To get a writable copy, use `lucivy_import_snapshot`.

### Delta sync (incremental)

```cpp
// Get current shard versions
auto versions = index->shard_versions();

// Export delta (only changed segments)
auto delta = index->export_sharded_delta(client_versions_json);

// Apply delta on the client side
index->apply_sharded_delta({delta.data(), delta.size()});
```

### Distributed search

```cpp
auto query_json = R"({"type":"contains","field":"body","value":"mutex"})";

// 1. Each node exports its local BM25 stats
auto stats_a = node_a->export_stats(query_json);  // JSON string
auto stats_b = node_b->export_stats(query_json);  // JSON string

// 2. Coordinator merges stats from all nodes
rust::Vec<rust::String> stats_list = {stats_a, stats_b};
auto merged = lucivy::lucivy_merge_stats({stats_list.data(), stats_list.size()});

// 3. Each node searches with global stats (correct IDF)
auto results_a = node_a->search_with_global_stats(query_json, merged, 10);
auto results_b = node_b->search_with_global_stats(query_json, merged, 10);
```

## Bring your own storage (ACID)

Besides the filesystem (`lucivy_create` / `lucivy_open`) and in-memory snapshots (`lucivy_open_snapshot`), an index can live in **your** storage: a database table, an object store, anything you can address by `(index_name, file_name)`. Subclass `lucivy::BlobBackend` from `include/lucivy/blob_backend.h` and hand it to the index. The backend is the durable truth; a local cache directory only serves reads through mmap and can be thrown away at any time. This is the standalone equivalent of what rag3db does over Postgres through its own bridge.

Add `-I bindings/cpp/include` to your compiler flags (the generated `lib.rs.h` includes `lucivy/blob_backend.h`).

### The abstract class

```cpp
#include "lucivy/blob_backend.h"

namespace lucivy {
class BlobBackend {
public:
  virtual ~BlobBackend() = default;

  // Fill `out` and return true; return false when the blob does not exist.
  virtual bool load(rust::Str index_name, rust::Str file_name,
                    std::vector<uint8_t>& out) const = 0;
  // Create or overwrite.
  virtual void save(rust::Str index_name, rust::Str file_name,
                    rust::Slice<const uint8_t> data) const = 0;
  // Removing a missing blob is not an error.
  virtual void remove(rust::Str index_name, rust::Str file_name) const = 0;
  virtual bool exists(rust::Str index_name, rust::Str file_name) const = 0;
  // Every file_name under index_name (empty for an unknown index).
  virtual rust::Vec<rust::String> list(rust::Str index_name) const = 0;

  // Optional, for lazy loading. Return false when unknown / unsupported.
  virtual bool blob_len(rust::Str index_name, rust::Str file_name,
                        uint64_t& out) const { return false; }
  virtual bool load_range(rust::Str index_name, rust::Str file_name,
                          uint64_t offset, uint64_t len,
                          std::vector<uint8_t>& out) const { return false; }
};
}
```

`rust::Str` converts to `std::string` with `std::string(s)`; `rust::Slice<const uint8_t>` has `data()` and `size()`.

**Errors and "not found".** Throw any `std::exception` for a failure: the message becomes the error string of the lucivy call that triggered the I/O (`commit()`, `search()`, the open itself). Do not throw for a missing blob: `load` returns `false`, and lucivy treats that as *not found*, a normal answer while opening an index. `blob_len` / `load_range` returning `false` mean "I cannot", and lucivy falls back to loading the whole blob.

**Thread safety.** Every method is `const` and is called **concurrently** from lucivy's scheduler threads: one actor per shard commits in parallel, background merges write while you search. Guard your state with a mutex (make it `mutable`), or use a connection pool, one connection per calling thread.

**No re-entrancy.** A backend must not call back into the index it stores: no `search`, `add` or `commit` from inside `save()`. The calling thread may be the one holding the shard's writer lock.

**Namespaces.** An index created under the name `"products"` stores its per-shard files under `"Lucivy_products/shard_0"`, `"Lucivy_products/shard_1"`, ... and its two root files (`_shard_config.json`, `_shard_stats.bin`) under `"products"`. Treat `index_name` and `file_name` as opaque strings and store both; lock files are never sent to the backend.

### Entry points

```cpp
// Create: config_json is either the fields array of lucivy_create(), or a
// full schema object with the shard count and engine options
// ("shared_dictionary": true for the smaller, per-shard dictionary,
// "derived_in_ram": true for the sidecars rebuilt in RAM instead of written,
// "positions": false for the index without positions, about half the size).
auto index = lucivy::lucivy_create_with_blob_store(
    std::make_unique<MyBackend>(connection_string),
    "products",                                           // index_name
    R"({"fields":[{"name":"body","type":"text"}],"shards":2})",
    "",                                                   // cache_dir: "" = temporary
    false);                                               // lazy

// Open what a previous run (or another machine) stored under that name.
auto index = lucivy::lucivy_open_with_blob_store(
    std::make_unique<MyBackend>(connection_string), "products", "/var/cache/lucivy", true);
```

Everything else is the same object: `add`, `commit`, `search`, `compact`, `close`, `drop_index`. What differs:

- **`cache_dir`** holds the mmap cache of the blobs, one subdirectory per shard and per open (`{cache_dir}/{pid}/Lucivy_products/shard_0_{n}/`). It is disposable: the blobs are the truth, a fresh cache is rebuilt from them at the next open. An empty string asks the binding for a temporary directory, removed when the index object is destroyed (call `close()` first, as always). `get_path()` returns the cache directory.
- **`lazy`** — `false`: every blob is loaded at open, predictable latency. `true`: nothing is loaded at open; a file whose size the backend reports (`blob_len`) is pulled on its first *byte read* — the header and footer probes at segment open go through `load_range`, and only the structures a query touches get loaded whole. A backend without `blob_len` / `load_range` still works in lazy mode, it just loads each file when it is first opened.
- **A failed `save()`** makes `commit()` (or `close()`, which commits) return an error and never hangs. The documents of that commit are lost: the segment that could not be persisted is discarded, the committed state is untouched, the index stays usable, and the next `commit()` succeeds with whatever you add afterwards. Re-add what was pending. Segment blobs saved before the failing one may remain in the backend as orphans (never referenced by a `meta.json`). Note that when the failing save is a segment file written by the background finalize, the engine reports a generic `background finalize failed` rather than your exception text; a failing `meta.json` (the commit point) carries it.
- **`drop_index()`** deletes every blob of the index from the backend — the shard namespaces and the root one (`list` + `remove`) — then disarms the instance like a filesystem drop.
- **Not available:** `export_snapshot`, `export_sharded_delta` and `apply_sharded_delta` read shard files from an index directory on disk, which a blob-backed index does not have; they return an explicit error. Your backend already holds the durable copy.

### Reference implementation: in memory

`include/lucivy/mem_blob_backend.h` / `src/mem_blob_backend.cc` is a complete backend over a `std::map` behind a `std::mutex`, shareable between backends through a `std::shared_ptr` (the binding's own tests run on it). Its `load`:

```cpp
bool MemBlobBackend::load(rust::Str index_name, rust::Str file_name,
                          std::vector<uint8_t>& out) const {
  std::lock_guard<std::mutex> lock(map_->mutex);
  auto index = map_->blobs.find(std::string(index_name));
  if (index == map_->blobs.end()) return false;
  auto file = index->second.find(std::string(file_name));
  if (file == index->second.end()) return false;
  out = file->second;
  return true;
}
```

```cpp
#include "lucivy/mem_blob_backend.h"

auto map = lucivy::new_mem_blob_map();
auto index = lucivy::lucivy_create_with_blob_store(
    lucivy::new_mem_blob_backend(map), "demo", fields_json, "", false);
index->add(1, R"({"body":"pthread_mutex_lock"})");
index->close();

// "Another process": a second backend over the same map.
auto again = lucivy::lucivy_open_with_blob_store(
    lucivy::new_mem_blob_backend(map), "demo", "", true);
```

### Postgres sketch

Pseudo-code, not compiled: one table, `SUBSTRING` for ranges.

```sql
CREATE TABLE lucivy_blobs (
  _index TEXT NOT NULL,
  _file  TEXT NOT NULL,
  _data  BYTEA NOT NULL,
  PRIMARY KEY (_index, _file)
);
```

```cpp
class PgBackend : public lucivy::BlobBackend {
  // One connection per calling thread (thread_local, or a pool):
  // lucivy calls these methods concurrently.
  pqxx::connection& conn() const;

public:
  bool load(rust::Str index, rust::Str file, std::vector<uint8_t>& out) const override {
    pqxx::work tx(conn());
    auto rows = tx.exec_params(
        "SELECT _data FROM lucivy_blobs WHERE _index = $1 AND _file = $2",
        std::string(index), std::string(file));
    if (rows.empty()) return false;                  // NotFound, not an error
    auto bytes = rows[0][0].as<pqxx::binarystring>();
    out.assign(bytes.data(), bytes.data() + bytes.size());
    return true;
  }

  void save(rust::Str index, rust::Str file, rust::Slice<const uint8_t> data) const override {
    pqxx::work tx(conn());
    tx.exec_params(
        "INSERT INTO lucivy_blobs (_index, _file, _data) VALUES ($1, $2, $3) "
        "ON CONFLICT (_index, _file) DO UPDATE SET _data = EXCLUDED._data",
        std::string(index), std::string(file),
        pqxx::binarystring(data.data(), data.size()));
    tx.commit();                                     // throws on failure -> commit() error
  }

  void remove(rust::Str index, rust::Str file) const override {
    pqxx::work tx(conn());
    tx.exec_params("DELETE FROM lucivy_blobs WHERE _index = $1 AND _file = $2",
                   std::string(index), std::string(file));
    tx.commit();
  }

  bool exists(rust::Str index, rust::Str file) const override {
    pqxx::work tx(conn());
    return !tx.exec_params("SELECT 1 FROM lucivy_blobs WHERE _index = $1 AND _file = $2",
                           std::string(index), std::string(file)).empty();
  }

  rust::Vec<rust::String> list(rust::Str index) const override {
    pqxx::work tx(conn());
    rust::Vec<rust::String> names;
    for (auto row : tx.exec_params("SELECT _file FROM lucivy_blobs WHERE _index = $1",
                                   std::string(index)))
      names.push_back(row[0].as<std::string>());
    return names;
  }

  // Lazy loading: sizes and ranges without pulling the blob.
  bool blob_len(rust::Str index, rust::Str file, uint64_t& out) const override {
    pqxx::work tx(conn());
    auto rows = tx.exec_params(
        "SELECT LENGTH(_data) FROM lucivy_blobs WHERE _index = $1 AND _file = $2",
        std::string(index), std::string(file));
    if (rows.empty()) return false;
    out = rows[0][0].as<uint64_t>();
    return true;
  }

  bool load_range(rust::Str index, rust::Str file, uint64_t offset, uint64_t len,
                  std::vector<uint8_t>& out) const override {
    pqxx::work tx(conn());
    auto rows = tx.exec_params(                      // SUBSTRING is 1-based
        "SELECT SUBSTRING(_data FROM $3 FOR $4) FROM lucivy_blobs "
        "WHERE _index = $1 AND _file = $2",
        std::string(index), std::string(file), offset + 1, len);
    if (rows.empty()) return false;
    auto bytes = rows[0][0].as<pqxx::binarystring>();
    out.assign(bytes.data(), bytes.data() + bytes.size());
    return true;
  }
};
```

A shard's commit point is its `meta.json`: segment files are saved first, the file registry (`.managed.json`) right before it, then `meta.json` itself. A reader that only trusts files referenced by `meta.json` never sees a half-written commit.

## License

MIT
