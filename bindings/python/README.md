# lucivy 4.6.3

**One index answers every question, and every answer is checked.** The default index answers exact substrings, matches across separators, typos across token boundaries, regular expressions and two-character needles — with BM25 and the exact bytes of every match — and nothing to configure per question; the ground-truth harness compares every answer to a scan of the files. From Python. Runs in your process, in your transaction (bring your own storage), and the same engine runs in the browser. Powered by Rust, MIT.

[**Try the live playground**](https://l-defraiteur.github.io/lucivy/) — runs entirely in your browser via WASM.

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
  unfindable. `check_dictionary()` (Rust `ShardedHandle`, Python) or `checkDictionary()` (Node.js) counts them,
  read only; if it finds any, rebuild the index from its documents.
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
- **`search(..., fields=False)` no longer reads any document**: the id comes from the fast field; with `fields=True` the documents are read in parallel past 64 hits (5 202 documents in 15 ms instead of 114, a top-200 in 0.6 ms).
- **Spans only when `highlights=True`** — they were built for every search; `de` on the kernel 574 → 442 ms, 337 → 190 ms without positions.
- **Compatibility**: nothing changes on disk; 4.1 opens a 4.2 index.

### What's new in 4.1

- **`Index.create(..., positions=False)` — an index half the size.** The postings keep each token's documents and frequencies instead of its positions, and no position sidecar is written: the whole Linux kernel (101 141 files, 941 MB of text) 5 289 → 2 598 MB, ×2.8 its text instead of ×5.6; 10 000 files −37 %. Nothing is rebuilt when the index opens, and indexing is a little faster (109 → 101 s). Every match is found as candidate documents and verified on the stored text with the ground truth's own definitions: same documents, same spans, same scores, the ground-truth panel 10/10. Some queries pay for it (whole kernel, file cache warm): literal substrings 11-19 → 27-56 ms (the documents found are re-read), a one-edit fuzzy 50 → 200 ms; others get faster — a regex 237 → 22 ms, a two-character needle 630-700 → 330 ms. Every text field must be stored (the default); excludes `derived_in_ram`; fixed at creation, also on `create_with_blob_store`. An index created this way cannot be searched by 4.0.x (it opens, and every search fails: `sfxpost: invalid V2 format`)
- **Fix: one occurrence, one span.** In relaxed mode a needle that ends a word cut into chunks — `lock` in `superblock` — came back twice, and counted twice in the score (542 duplicated spans for `lock` over 10 000 kernel files, since the v3 engine, 4.0.2 included); the ground-truth harness now counts duplicates too

### What's new in 4.0.0

- **The index is 3.7× smaller** — the whole Linux kernel: 18 057 MB in 3.0.8, 4 938 MB in 4.0, 3 344 MB with `derived_in_ram=True`; same answers, same spans, checked against the files ([the comparison with Elasticsearch and tantivy](https://github.com/L-Defraiteur/lucivy/blob/main/docs/compare-engines-2026-09-05.md))
- **The shared dictionary is the default** (`shared_dictionary=False` keeps a suffix FST per segment: indexing ×1.5 faster, an index 23 % bigger) — one dictionary of token texts per shard instead of one per segment: 23 % smaller on the kernel, cold queries ×0.8-1.6, same answers; off by default, fixed at creation (also on `create_with_blob_store`)
- **`Index.create(..., dictionary_wait=False)`** — shared dictionary only: a commit returns before the shard's new texts are merged into the dictionary (a background task does it) and, by default, a search waits for that merge so that its cost never depends on when it runs; `False` searches at once over the not-yet-merged parts. Indexing with the dictionary costs ×1.5 (the kernel: 107 s against 56)
- **`Index.create(..., derived_in_ram=True)`** — the three derived sidecars of each segment rebuilt byte for byte when the index opens instead of written: about a third less on disk, the open pays (the kernel: 2 s), never a query; off by default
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

### What 3.0.x brought

- **SFX v3 engine** — per-field suffix FST, the default for every new index; v2 indexes still open
- **Snapshots served from memory** — `Index.open_snapshot(blob)` searches a LUCE snapshot without extracting it
- **Index maintenance** — `compact`, `wait_merges_quiet`, `index_bytes`, `drop_index`
- **Honest queries** — `query_warnings` says what the engine will really search before it runs
- **`parse` query type** — boolean syntax (AND / OR / NOT, quotes, `+`/`-`, parentheses) over substring matching
- **Bring your own storage** — `Index.create_with_blob_store(store, ...)`: index files in any Python object with `load` / `save` / `delete` / `exists` / `list` (a SQLite table, a Postgres `bytea` column, S3...), with lazy loading

### Still there from v2

- **SFX-only engine** — all queries route through the Suffix FST, no legacy code paths
- **Distributed search** — `export_stats` / `merge_stats` / `search_with_global_stats`
- **Incremental sync** — LUCIDS sharded delta export/apply
- **Correct BM25 cross-shard** — identical scores whether 1 shard or 4
- **5 bindings** — Python, Node.js, C++, WASM, Rust

## Install

```bash
pip install lucivy  # 4.6.3
```

## Quick start

```python
import lucivy

index = lucivy.Index.create("/tmp/my_index", fields=[
    {"name": "title", "type": "text", "stored": True},
    {"name": "body", "type": "text", "stored": True},
])

index.add(1, title="Rust Programming", body="Systems programming with memory safety")
index.add(2, title="Python Guide", body="Data science and web development")
index.commit()

results = index.search("programming", highlights=True)
for r in results:
    print(r.doc_id, r.score, r.highlights)
```

## API

### Create / open

```python
# Create a new index
index = lucivy.Index.create("/tmp/my_index", fields=[
    {"name": "title", "type": "text", "stored": True},
    {"name": "body",  "type": "text", "stored": True},
    {"name": "score", "type": "f64", "fast": True},
])

# Create a sharded index (4 shards)
index = lucivy.Index.create("/tmp/my_index", fields=[...], shards=4)

# Smaller index: one dictionary per shard instead of one per segment.
# About 20 % less disk and RAM; queries slightly slower at cold cache
# (roughly x1.2 to x1.6 on exact queries, fuzzy ones faster); same answers.
# Fixed at creation.
index = lucivy.Index.create("/tmp/compact", fields=[...], shared_dictionary=True)

# Smaller still on disk: the three derived sidecars of each segment (about
# a third of the index) are rebuilt in RAM, byte for byte, when the index
# is opened, instead of being written. Same answers; opening pays the
# rebuild (never a query), the rebuilt structures stay resident.
index = lucivy.Index.create("/tmp/compact", fields=[...], shared_dictionary=True, derived_in_ram=True)

# Half the size (4.1): the postings keep documents and frequencies, not
# positions, and no position sidecar is written. Every match is verified on
# the stored text: same documents, spans and scores; literal queries pay a
# re-read of the documents found (tens of milliseconds on the whole
# kernel), regexes get faster. Text fields must be stored (the default);
# excludes derived_in_ram. Fixed at creation.
index = lucivy.Index.create("/tmp/half", fields=[...], positions=False)

# Open an existing index
index = lucivy.Index.open("/tmp/my_index")
```

Field types: `"text"` (full-text, tokenized), `"u64"`, `"i64"`, `"f64"`, `"bool"`, `"date"`.

### Add / update / delete

```python
# Fields are passed as keyword arguments
index.add(1, title="Hello", body="World", score=3.14)

index.add_many([
    {"doc_id": 1, "title": "Hello", "body": "World"},
    {"doc_id": 2, "title": "Foo", "body": "Bar"},
])

index.update(1, title="Updated title", body="Updated body")
index.delete(2)
index.commit()
```

### Search

```python
# String query — each word is searched across all text fields (contains_split)
results = index.search("rust async programming")

# Options
results = index.search("rust", limit=20, highlights=True, allowed_ids=[1, 3, 5])

# Retrieve stored field values with results
results = index.search("rust", fields=True)
for r in results:
    print(r.doc_id, r.fields['title'], r.fields['body'])
```

#### contains — substring, fuzzy, regex (cross-token)

All substring queries are cross-token: they match across token boundaries.

```python
# Substring — matches "programming", "programmer", "getProgramHandle", etc.
index.search({"type": "contains", "field": "body", "value": "program"})

# Fuzzy substring (Levenshtein distance)
index.search({"type": "contains", "field": "body", "value": "mutx", "distance": 1})

# Fuzzy with Jaro-Winkler instead of Levenshtein: candidates come from the
# trigram pigeonhole at "distance" (default 2), Jaro-Winkler decides, and
# hits are tiered by similarity (a typo at the end ranks above one at the start)
index.search({"type": "fuzzy", "field": "body", "value": "kmalloc", "fuzzy_metric": "jaro_winkler", "min_similarity": 0.9})

# Regex substring — cross-token regex matching
index.search({"type": "contains", "field": "body", "value": "lock.*mutex", "regex": True})

# Prefix / startsWith — match must start at token boundary (SI=0)
index.search({"type": "startsWith", "field": "body", "value": "prog"})

# Exact whole-token match
index.search({"type": "term", "field": "body", "value": "lock"})

# Phrase — adjacent tokens in order
index.search({"type": "phrase", "field": "body", "value": "mutex lock"})
```

#### contains_split — multi-word search

Split on whitespace, each word becomes a `contains` query, combined with boolean OR.

```python
index.search({"type": "contains_split", "field": "body", "value": "rust safety"})

# With fuzzy distance — each word gets fuzzy tolerance
index.search({"type": "contains_split", "field": "body", "value": "memry safty", "distance": 1})
```

#### parse — search-box syntax

One query type for whatever a user types. A plain value runs as an OR of
substring `contains`, one per word and per field. Boolean syntax — `AND`,
`OR`, `NOT`, `+word`, `-word`, `"quoted phrases"`, parentheses — is lowered
to a `boolean` query of substring `contains` (precedence NOT > AND > OR;
words side by side are OR). Highlights work in both cases.

```python
# Plain words: OR of substring contains, per word × field
index.search({"type": "parse", "value": "web development", "fields": ["title", "body"]})

# Boolean syntax
index.search({"type": "parse", "value": "web AND development", "fields": ["title", "body"]})
index.search({"type": "parse", "value": "rust -deprecated", "fields": ["title", "body"]})
index.search({"type": "parse", "value": '"memory safety" OR (lock AND NOT mutex)', "fields": ["body"]})

# Single field
index.search({"type": "parse", "value": "web", "field": "body"})
```

`query_warnings` tells you which of the two paths a value took.

#### boolean — combine queries with must / should / must_not

```python
index.search({
    "type": "boolean",
    "must": [
        {"type": "contains", "field": "body", "value": "rust"},
    ],
    "should": [
        {"type": "contains", "field": "title", "value": "guide"},
    ],
    "must_not": [
        {"type": "contains", "field": "body", "value": "deprecated"},
    ],
})
```

#### Filtering

Filter on non-text fields (combined with AND):

```python
index.search({
    "type": "contains", "field": "body", "value": "lock",
    "filters": [
        {"field": "category", "op": "eq", "value": "kernel"},
        {"field": "score", "op": "gte", "value": 0.5},
        {"field": "status", "op": "in", "value": ["active", "review"]},
    ]
})
```

Filter ops: `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in`, `not_in`, `between`, `starts_with`, `contains`.

Pre-filter by document ID (fast, bitmap-based):

```python
index.search({"type": "contains", "field": "body", "value": "lock"}, allowed_ids=[1, 2, 3])
```

### Query warnings

`query_warnings(query)` returns plain-text warnings about what the engine
will actually search, without running the query: separators ignored in
relaxed mode, a fuzzy distance too loose for the query length, a regex with
no literal to look up (full scan), segments written by the legacy indexer,
which path a `parse` value took. An empty list means nothing applies.

```python
for w in index.query_warnings({"type": "contains", "field": "body", "value": "[0-9]{8}", "regex": True}):
    print("warning:", w)
# warning: "[0-9]{8}" requires no literal the index can look up: every document is scanned whole ...
```

### Snapshots (export / import)

```python
# Export index to a .luce file
index.export_snapshot_to("./backup.luce")

# Export as bytes
blob = index.export_snapshot()

# Import from .luce file
restored = lucivy.Index.import_snapshot_from("./backup.luce", dest_path="./restored_index")

# Import from bytes
with open("./backup.luce", "rb") as f:
    restored = lucivy.Index.import_snapshot(f.read(), dest_path="./restored_index")
```

#### Serve a snapshot without extracting it

`open_snapshot` searches a LUCE snapshot straight from memory: the blob *is*
the index, readers get slices of it, nothing is written to disk. The memory
cost is the blob's own length — `import_snapshot` would hold the blob and the
extracted files at once.

```python
# From bytes
served = lucivy.Index.open_snapshot(blob)

# From a .luce file
served = lucivy.Index.open_snapshot_from("./backup.luce")

served.search("programming")   # same answers as the index it came from
served.index_bytes()           # the live slices of the blob
```

A served snapshot is read-only by construction: `add`, `delete`, `update`,
`commit`, `compact` and the export / delta methods raise `ValueError`, and
`path` is `None`. To edit it, `import_snapshot` it instead.

### Index maintenance

```python
# Merge every shard's segments into segments of at most max_docs documents,
# then commit. Returns the number of merges. Call once after a bulk load;
# not for the browser build.
merges = index.compact(max_docs=10000)

# Block until no background merge is running or about to start — a commit
# returning never meant nothing was merging. Returns the rounds that still
# saw activity. Call before anything that claims a lot of memory (a big
# export_snapshot, a full preload).
index.wait_merges_quiet()

# On-disk bytes of every searchable segment, across all shards
size = index.index_bytes()

# Delete the whole index: commit, release, remove the directory.
# The instance is consumed: every further call raises ValueError.
index.drop_index()
```

### Delta sync (incremental)

Sync only the segments that changed since the client's last version.

```python
# Get current shard versions (property)
versions = index.shard_versions

# Export delta (only changed segments)
delta = index.export_sharded_delta(client_versions)

# Apply delta on the client side
client_index.apply_sharded_delta(delta)
```

### Distributed search

Run BM25 search across multiple machines with correct IDF.

```python
import lucivy

query = {"type": "contains", "field": "body", "value": "mutex"}

# 1. Each node exports its local BM25 stats
stats_a = node_a.export_stats(query)  # JSON string
stats_b = node_b.export_stats(query)  # JSON string

# 2. Coordinator merges stats from all nodes
merged = lucivy.merge_stats([stats_a, stats_b])

# 3. Each node searches with global stats (correct IDF across all nodes)
results_a = node_a.search_with_global_stats(query, merged, limit=10)
results_b = node_b.search_with_global_stats(query, merged, limit=10)

# Restricted to a set of _node_id values, under the same statistics:
# the ids decide which documents are visited, the statistics how they score.
results_a = node_a.search_with_global_stats(query, merged, allowed_ids=[3, 7, 11])

# 4. Coordinator merges top-K results by score
all_results = sorted(results_a + results_b, key=lambda r: r.score, reverse=True)[:10]
```

### Properties

```python
index.num_docs         # number of documents (property, no parentheses)
index.num_shards       # number of shards (property)
index.path             # index directory path (property; None for a served snapshot or a blob store)
index.blob_index_name  # name inside the blob store (property; None otherwise)
index.schema           # list of {"name": "...", "type": "..."} dicts (property)
index.close()          # flush + release writer lock
```

### Bring your own storage (ACID)

An index does not have to live in a directory. Hand it a *blob store* — any
Python object with five methods — and every file the engine writes goes
through it: a SQLite table, a Postgres `bytea` column, S3, anything. The
store is the truth; a local mmap cache is rebuilt from it on every open, so
one database holds the index and any process with a connection can open it.

#### The protocol

```python
class MyBlobStore:
    def load(self, index_name: str, file_name: str) -> bytes: ...
        # Raise FileNotFoundError (or KeyError) when the blob does not exist.
    def save(self, index_name: str, file_name: str, data: bytes) -> None: ...
        # Create or overwrite.
    def delete(self, index_name: str, file_name: str) -> None: ...
        # No error when the blob does not exist.
    def exists(self, index_name: str, file_name: str) -> bool: ...
    def list(self, index_name: str) -> list[str]: ...
        # Every file_name saved under index_name.

    # Optional pair, only for lazy=True (blob_len is required by it):
    def blob_len(self, index_name: str, file_name: str) -> int | None: ...
        # Size in bytes without loading (LENGTH(data) in SQL, HEAD on S3).
    def load_range(self, index_name: str, file_name: str, offset: int, length: int) -> bytes | None: ...
        # A byte range without loading the whole blob (SUBSTR in SQL, a ranged GET).
        # Return None if the backend cannot: the whole blob is loaded instead.
```

`load` and `load_range` may return `bytes`, `bytearray` or a `memoryview`.
`index_name` is a namespace, not the name you passed: shard files are saved
under `"Lucivy_<name>/shard_<i>"`, the root files (`_shard_config.json`,
`_shard_stats.bin`) under `"<name>"` itself. Any other exception raised by
a method is reported by the binding call that needed it (`commit()`,
`search()`, the constructors...) as a `ValueError` carrying its text.

#### Example: SQLite

`save` and `delete` run inside a transaction; a commit that fails halfway
leaves the previous, consistent set of blobs in the table.

```python
import sqlite3, threading

class SqliteBlobStore:
    def __init__(self, path):
        self.lock = threading.Lock()
        # Called from lucivy's threads, hence check_same_thread=False + the lock.
        self.conn = sqlite3.connect(path, check_same_thread=False)
        with self.conn:
            self.conn.execute(
                "CREATE TABLE IF NOT EXISTS blobs ("
                " index_name TEXT NOT NULL, file_name TEXT NOT NULL, data BLOB NOT NULL,"
                " PRIMARY KEY (index_name, file_name))")

    def load(self, index_name, file_name):
        with self.lock:
            row = self.conn.execute(
                "SELECT data FROM blobs WHERE index_name = ? AND file_name = ?",
                (index_name, file_name)).fetchone()
        if row is None:
            raise FileNotFoundError(f"{index_name}/{file_name}")
        return row[0]

    def save(self, index_name, file_name, data):
        with self.lock, self.conn:   # a transaction
            self.conn.execute(
                "INSERT OR REPLACE INTO blobs (index_name, file_name, data) VALUES (?, ?, ?)",
                (index_name, file_name, sqlite3.Binary(data)))

    def delete(self, index_name, file_name):
        with self.lock, self.conn:
            self.conn.execute(
                "DELETE FROM blobs WHERE index_name = ? AND file_name = ?",
                (index_name, file_name))

    def exists(self, index_name, file_name):
        with self.lock:
            return self.conn.execute(
                "SELECT 1 FROM blobs WHERE index_name = ? AND file_name = ?",
                (index_name, file_name)).fetchone() is not None

    def list(self, index_name):
        with self.lock:
            rows = self.conn.execute(
                "SELECT file_name FROM blobs WHERE index_name = ?", (index_name,)).fetchall()
        return [r[0] for r in rows]

    # Optional: lets lazy=True size and probe files without downloading them.
    def blob_len(self, index_name, file_name):
        with self.lock:
            row = self.conn.execute(
                "SELECT length(data) FROM blobs WHERE index_name = ? AND file_name = ?",
                (index_name, file_name)).fetchone()
        return None if row is None else row[0]

    def load_range(self, index_name, file_name, offset, length):
        with self.lock:
            row = self.conn.execute(
                "SELECT substr(data, ?, ?) FROM blobs WHERE index_name = ? AND file_name = ?",
                (offset + 1, length, index_name, file_name)).fetchone()
        return None if row is None else row[0]
```

#### The two constructors

```python
store = SqliteBlobStore("/data/blobs.sqlite")

# Create: same fields / shards as Index.create, plus a name inside the store
index = lucivy.Index.create_with_blob_store(store, "products", fields=[
    {"name": "title", "type": "text", "stored": True},
    {"name": "body",  "type": "text", "stored": True},
], shards=2)
index.add(1, title="Hello", body="World")
index.commit()          # the blobs are in the table now
index.close()

# Open, from any process with the same database — nothing on disk needed
index = lucivy.Index.open_with_blob_store(store, "products")

# Lazy: pull files on first read instead of all at open. Requires blob_len
# on the store (ValueError otherwise); with load_range as well, the small
# probes made while opening a segment do not download anything, and a query
# only pulls what it touches — the suffix FSTs are never downloaded whole.
index = lucivy.Index.open_with_blob_store(store, "products", lazy=True)

# Delete everything through the store (list + delete on every namespace)
index.drop_index()
```

`index.path` is `None` on such an index (`index.blob_index_name` is the
name). Snapshot and delta export read from a directory and raise
`ValueError` here; `close()`, `compact()`, `wait_merges_quiet()`,
`drop_index()` and everything else work as usual.

#### The cache directory

Reads are served from mmap files, so the engine keeps a local copy of what it
uses under `cache_dir` (default: `lucivy-blob-cache` under the system temp
dir). Each open gets a fresh subdirectory, removed when the index is
released. It is disposable: delete it at any time between two opens, the
blobs are the truth.

#### The store runs on lucivy's threads

The store's methods are **not** called from your thread. Commits, merges and
searches run on the engine's own threads, and those threads call the store —
taking the GIL for each call, released again when the call returns. That has
three consequences:

- the store must be **thread-safe**: a lock around a shared connection, or
  one connection per thread (`threading.local()`);
- SQLite specifically needs `check_same_thread=False`;
- a store method must **never call back into the index** (no `search()`,
  no `commit()` from inside `save()`): the index is waiting on that very
  call.

Call `close()` (or `drop_index()`) before the interpreter exits: releasing
an index commits and closes it, which goes through the store one last time.

## License

MIT
