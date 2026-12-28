<p align="center">
  <img src="assets/logo.png" alt="lucivy" width="160">
</p>

# lucivy 4.6.3

[![PyPI](https://img.shields.io/pypi/v/lucivy?label=PyPI&color=blue)](https://pypi.org/project/lucivy/)
[![npm](https://img.shields.io/npm/v/lucivy?label=npm&color=cb3837)](https://www.npmjs.com/package/lucivy)
[![npm wasm](https://img.shields.io/npm/v/lucivy-wasm?label=npm%20wasm&color=cb3837)](https://www.npmjs.com/package/lucivy-wasm)
[![crates.io](https://img.shields.io/crates/v/lucivy-core?label=crates.io&color=e6522c)](https://crates.io/crates/lucivy-core)
[![CI](https://github.com/L-Defraiteur/lucivy/actions/workflows/ci.yml/badge.svg)](https://github.com/L-Defraiteur/lucivy/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

**One index answers every question, and every answer is checked.** Build the
default index once: it answers exact substrings, matches across separators
(`spin_lock`, `spin lock`, `spinlock`), typos that straddle a token boundary,
regular expressions and two-character needles — with BM25 ranking and the exact
bytes of every match — and nothing to configure per question: **you decide what
to ask when you ask it, not at index time when you picked an analyzer.** The ground-truth
harness compares each answer, documents *and* byte spans, to a byte-by-byte scan
of the files (93 983 Linux kernel files, ten query modes, zero mismatches), and
judges Elasticsearch and tantivy by the same scan. A library: in your process,
in your transaction, in your browser. Rust, Python, Node.js, C++, WASM. MIT.

Built for code search, technical documentation, and as the BM25 side of a vector
database.

[**Try the live playground**](https://l-defraiteur.github.io/lucivy/) — it clones
lucivy's own source from GitHub and indexes it in your browser in a few seconds.

![The presentation page's terminal: it clones lucivy's own source from GitHub and indexes 1 272 files in the browser in 3 s, runs substring, relaxed-separator, fuzzy, emoji, regex, boolean and filtered searches with their measured times and exact highlights, then indexes PostgreSQL's 5 199 files in 14 s and searches them strict, fuzzy and by regex](docs/07-09-2026/images/demo.gif)

*Nothing is pre-recorded in that terminal: it is the page doing the work in a
tab. The second half is typed by hand — `index postgres`, then `--strict
"heap_insert"`, `"CREATE INDEX CONCURRENTLY"` (27 hits, 11 ms), `--fuzzy 1
"vaccum"` (17 ms) and `--regex "ExecInit[A-Z][a-zA-Z]+\("` (20 ms).*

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
- **Visible change for Rust code that builds a `ShardedSearchResult` by hand**: add `view: None`. Results kept for
  a long time keep the files of their view open until they are dropped (see the CHANGELOG).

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
  - `IndexWriterOptions::drop_wait` (builder, default 5 s): when an `IndexWriter` is dropped, how long it waits for
    its workers and its dictionary fold before letting go (it says so in the log past it);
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

A minor release: fuzzy queries over several words or several fields share one error budget per document. Nothing
changes by default.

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

### What's new in 4.4.1

A patch release for the tagged generations of 4.4.0, found while plugging them into rag3weaver. The index format is
unchanged.

- **A background merge no longer erases a tagged generation.** A merge kept the opstamp and payload of the commit
  that started it, and rewrote `meta.json` with them when it finished: a `commit_tagged(g)` that came in between lost
  its generation in that shard. The end of a merge now rewrites the current meta, as the dictionary fold and
  compaction already did.
- **`close` keeps the generation.** On a tagged index it commits under the current generation, as
  `commit_keeping_generation`; it used to write a `meta.json` without one.
- **`commit_fast` and `commit_direct` are refused on a tagged index**: they bypassed the generation.

### What's new in 4.4.0

A minor release: tagged generations, for a caller that keeps several versions of an index. Indexes that are never tagged are unchanged, on disk and in behaviour.

- **Tagged generations** (`lucivy-core`, on `ShardedHandle`), for a caller whose database names a version of the full-text index. `commit_tagged(g)` commits the shards as generation `g`; `release_below(g)` lets the generations below `g` go once the caller validated `g`; `revert_to(g)` brings the four shards back to a kept generation, all or nothing; `tagged_generations()` lists them and names a shard left at another generation; `open_read_only_at(path, g)` reads a kept generation without writing anything. `commit_keeping_generation()` commits a change that is no new version (a rebuild, documents set aside); maintenance and compaction commit that way.
- **On a tagged index, `commit()` is refused**, and `maintain` / `compact` refuse to start while documents are uncommitted. An index never tagged behaves as before.
- **Older versions keep out.** A tagged index carries `min_lucivy`: 4.3.13 refuses to open it and names the version it needs, instead of collecting its kept generations. Versions before 4.3.13 do not know the field: do not open a tagged index with them.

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
- **Maintenance in one call (Rust).** `ShardedHandle::maintain` deletes a list of `_node_id` given by the caller, compacts, and returns the index report before and after; it refuses a purge of more than half the live documents (`max_purge_ratio`), the mark of a failed read of the caller's data. With `compact`, it also rewrites each shard dictionary without the texts no live document holds (513.8 → 400.7 MB on that index). `live_node_ids()` gives the ids to compare with. `index_report()` says what an index is made of: segments, fields, bytes by family.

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

- **Indexing twice as fast, the same index.** The whole kernel (Linux 7.2,
  101 141 files, 941 MB) on a 24-core machine: **97 → 48 s**, same files byte
  for byte, same answers, same query times (measured on both indexes). Four
  pieces: the writer's threads follow the cores up to 16 with unchanged
  per-thread budgets (segments keep their size; 8 cores or fewer see no
  change); a shared, lock-free cache of the dictionary ids already found,
  every hit verified against the stored texts before use; the dictionary folds
  stay in the background (a commit no longer folds on the caller's thread past
  16 pending pairs — 64 now); and the dictionary's compaction is a three-stage
  pipeline without an allocation per key (8.4 → 2.6 s on four kernel
  generations, the same bytes out). Profiled with a gdb-based sampler when
  `perf` is not allowed: `benches/gdb_sample.sh`.
- **Results without a needless read.** Every binding fetched the whole stored
  document of every hit just to read its id, even when you had not asked for
  the fields: on 5 202 hits of `mutex_lock` (147 MB of text) that was 114 ms
  for 1.6 ms of fast field. The id comes from the fast field now, and the
  documents are read only for `fields: true`, in parallel past 64 hits
  (`ShardedHandle::fetch_docs`): 5 202 documents in 15 ms, a top-200 in 0.6 ms.
- **Spans only when asked.** The byte spans of every match were built and
  cached whether or not anyone wanted them; they are built only for a
  highlight sink now (`highlights: false`, every binding's default, asks for
  documents alone): `de` on the kernel 574 → 442 ms, **337 → 190 ms without
  positions**, same counts and scores.
- **Compatibility**: nothing changes on disk; 4.1 opens a 4.2 index and 4.2
  opens 3.0.x, 4.0 and 4.1 indexes as before.

### What's new in 4.1

- **`positions: false` — an index half the size, the same answers.** An option
  of creation: the postings keep each token's documents and frequencies, not its
  positions, and no position sidecar is written; every match is verified on the
  stored text with the ground truth's own definitions. The whole kernel (Linux
  7.2, 101 141 files, 941 MB): **5 289 → 2 598 MB, ×2.8 the text**; literal
  queries pay a re-read of the documents found (27-56 ms), a regex gets faster
  (22 ms). In the browser, 10 000 kernel files take 637 MB of OPFS instead of
  1 051. Python `positions=False`, Node `Index.create(path, fields, { positions:
  false })`, C++ and the browser `"positions": false`.
- **Fix: one occurrence, one span.** In relaxed mode a needle that ends a word
  cut into chunks (`lock` in `superblock`) came back twice and counted twice in
  the score — 542 duplicated spans for `lock` over 10 000 kernel files, 4.0.2
  included. The ground-truth harness compared spans as sets and could not see
  it; it counts duplicates now.

### What's new in 4.0.0

- **The index is 3.7× smaller.** The whole Linux kernel (93 983 files, 857 MB
  of text): 18 057 MB in 3.0.8, **4 938 MB** in 4.0 (×5.8 the text), **3 344 MB**
  with `derived_in_ram` (×3.9) — the Elasticsearch that does the same work
  writes 3 082 MB. Same answers, same spans, checked against the files. How:
  keys cut at token boundaries, a table of parents instead of FST outputs,
  postings without byte spans (a match's bytes are derived from one checkpoint
  per 16 positions), 28-bit ordinals, block offset tables.
- **`shared_dictionary`**: one dictionary of token texts per **shard** instead
  of one per segment, in generations compacted by a streaming merge — 23 %
  smaller on the kernel, cold queries ×0.8-1.6. **The default since 4.0.0**
  (`shared_dictionary: false` keeps a suffix FST per segment: an index 23 %
  bigger, and since 4.2 no faster to build — the kernel: 47 s with the
  dictionary against 51 without, where 4.0 paid ×1.5). Indexing with it: a
  commit names its
  segments' new texts and returns, a background task merges them into the
  dictionary, and a search waits for that merge by default
  (`dictionary_wait`) so that its cost never depends on when it runs.
- **`derived_in_ram`**: the three derived sidecars of a segment are not written
  but rebuilt byte for byte when the index opens (the kernel opens in 2 s
  instead of 43 ms; no query pays). Off by default; not for the browser.
- **One corpus, one truth**: `benches/compare_engines.sh` builds lucivy,
  Elasticsearch and tantivy on the same files and judges every row by the
  same scan — [the report](docs/compare-engines-2026-09-05.md), and the
  section below.
- **The playground indexes whole repositories** at its prompt: `index mdn`,
  `index linux` (the entire 2.6.0 kernel, 14 032 files, 28 s), `index go`,
  `index typescript` (39 044 files, 33 s), PostgreSQL, CPython, Redis, Git…
  kept in the browser, reopened in seconds.
- **Compatibility contract**: 4.0 opens a 3.0.x index and returns what 3.0.x
  returned (`test_compat_308`, a fixture written by the published 3.0.8 wheel);
  3.0.x does not open a 4.0 index; the first commit in 4.0 converts without
  return.
- One version number for the whole workspace: `ld-lucivy`, `lucivy-core`,
  `luciole`, `lucistore`, `sparse-vector` and the four bindings are all 4.6.3.

3.0.x brought SFX v3 (exact byte spans on every query mode), boolean syntax,
Jaro-Winkler, query warnings, bring-your-own-storage in every binding, snapshots
served in place and the browser build on mimalloc: [CHANGELOG.md](CHANGELOG.md).
Design: [ARCHITECTURE.md](ARCHITECTURE.md).

## What makes lucivy different

**Substrings, first.** Most search engines match whole tokens: search for `mutex`
and you find the word `mutex` — not `getMutexHandle`, `pthread_mutex_lock` or
`lockmutex`, because the tokenizer sees those as opaque tokens. lucivy matches
**substrings inside tokens**: `mutex` finds every occurrence, buried in compound
words, camelCase identifiers, paths, URLs or concatenated strings, and highlights
exactly the bytes that matched. That is what searching **code** needs — an
identifier fragment, an error message, a config key — and it is where whole-token
engines return nothing.

It works because lucivy builds a **Suffix FST** at indexing time: every suffix of
every token is indexed, partitioned by where it starts (token start, inside a
token, whole word). Substring search becomes as precise as exact-match search,
with BM25 scoring.

- **Across token boundaries, separators included.** Tokenizers split
  `rag3_weaver` into `rag3` and `weaver`; a **sibling table** records who follows
  whom and with which separator, so `rag3weaver`, `rag3_weaver` and
  `rag3-weaver` are all found — separators **relaxed** by default (`_`, `-`,
  `.`, `/`, spaces ignored on both sides), **strict** on request when
  `spin_lock` must not match `spin-lock`. `Error::LucivyError` is found by
  `ror::lucivyer`.
- **Unicode as content.** Accented letters, CJK, **emoji and ZWJ sequences** are
  searchable text like any other and highlighted at their exact bytes — the span
  ground truth is checked against `grep` on files that contain them.
- **Fuzzy with trigram pigeonhole.** At distance *d*, enough trigrams of the
  query must appear exactly; those come from the FST, then the candidate text is
  validated — by **Levenshtein**, or by **Jaro-Winkler** above a similarity, which
  ranks a typo at the end of a word above one at its start. No full scan.
- **Regex by verification.** The required literals of the pattern drive the
  search, `regex::Regex` decides on the rebuilt windows — `spin_lock_[a-z]+`
  costs the price of `spin_lock_`. Patterns with no usable literal fall back to a
  scan, and `query_warnings` tells you so before you run them.
- **Boolean syntax** for humans: `kmalloc AND NOT kfree`, `"exact phrase"`,
  `+must -mustnot`, parentheses — all lowered to substring queries, with
  highlights.
- **BM25 that is correct across shards** — identical scores with 1 or 4 shards
  (diff = 0.0000) — and across machines, through exportable statistics.

## Install

| Language | Install | Package |
|----------|---------|---------|
| Python ≥ 3.9 | `pip install lucivy` | [PyPI](https://pypi.org/project/lucivy/) — one `abi3` wheel |
| Node.js | `npm install lucivy` | [npm](https://www.npmjs.com/package/lucivy) |
| Browser (WASM) | `npm install lucivy-wasm` | [npm](https://www.npmjs.com/package/lucivy-wasm) |
| Rust | `cargo add lucivy-core` | [crates.io](https://crates.io/crates/lucivy-core) |
| C++ | cxx bridge, build from source — [README](bindings/cpp/README.md) | |

Prebuilt for Linux x86_64 and aarch64 (glibc ≥ 2.28), macOS x86_64 and arm64,
Windows x86_64 — the wheel and the npm package alike; everything builds from
source elsewhere (Rust toolchain needed).

## Quick start

### Python

```python
import lucivy

index = lucivy.Index.create("/tmp/my_index", fields=[
    {"name": "body", "type": "text", "stored": True}
])
index.add(1, body="The pthread_mutex_lock function acquires a mutex")
index.add(2, body="Use std::lock_guard for RAII mutex management")
index.commit()

# Substring — finds "mutex" inside "pthread_mutex_lock", with byte spans
index.search({"type": "contains", "field": "body", "value": "mutex"}, highlights=True)

# Fuzzy — Levenshtein, or Jaro-Winkler above a similarity
index.search({"type": "contains", "field": "body", "value": "mutx", "distance": 1})
index.search({"type": "fuzzy", "field": "body", "value": "mutx",
              "fuzzy_metric": "jaro_winkler", "min_similarity": 0.9})

# Regex — literals drive the search, the regex validates
index.search({"type": "contains", "field": "body", "value": "lock.*mutex", "regex": True})

# Boolean syntax over several fields
index.search({"type": "parse", "fields": ["body"], "value": "mutex AND NOT guard"})

# What will really run
index.query_warnings({"type": "contains", "field": "body", "value": "__init"})
# ['separators are ignored (strict_separators=false): "__init" is searched as "init"']
```

### Node.js

```javascript
const { Index } = require('lucivy');

const index = Index.create('/tmp/my_index', [{ name: 'body', type: 'text', stored: true }]);
index.add(1, { body: 'The pthread_mutex_lock function acquires a mutex' });
index.commit();
index.search({ type: 'contains', field: 'body', value: 'mutex' }, { highlights: true });
```

### Browser

```javascript
import { Lucivy } from 'lucivy-wasm';

const lucivy = new Lucivy('./lucivy-worker.js');   // a Web Worker, pthreads, OPFS
await lucivy.ready;
const index = await lucivy.create('/my-index', { fields: [{ name: 'body', type: 'text' }], shards: 4 });
await index.add(1, { body: 'The pthread_mutex_lock function acquires a mutex' });
await index.commit();
await index.preload();                             // hold the index in memory, once
await index.search({ type: 'contains', field: 'body', value: 'mutex' });
```

### Bring your own storage (ACID)

The index's files are blobs; give lucivy an object that stores them and it runs
on it. A transactional database becomes the source of truth.

```python
class SqliteStore:                      # any object with these five methods
    def load(self, index_name, file_name) -> bytes: ...     # FileNotFoundError when absent
    def save(self, index_name, file_name, data: bytes): ...
    def delete(self, index_name, file_name): ...
    def exists(self, index_name, file_name) -> bool: ...
    def list(self, index_name) -> list[str]: ...
    # optional, for lazy loading: blob_len(...), load_range(..., offset, length)

index = lucivy.Index.create_with_blob_store(SqliteStore("blobs.db"), "acid",
                                            fields=[{"name": "body", "type": "text"}])
```

Same contract in Node.js (`BlobIndex`, asynchronous) and C++ (`lucivy::BlobBackend`).
The store's methods run on lucivy's own threads: thread-safe, and never calling
back into the index.

### Smaller on disk: the shared dictionary

```python
# One dictionary per shard instead of one per segment: about 20 % less disk
# and RAM, queries slightly slower at cold cache (x1.2 to x1.6 on exact
# queries, fuzzy ones faster), same answers. Fixed at creation; the default
# since 4.0.0 — shared_dictionary=False keeps a suffix FST per segment.
index = lucivy.Index.create("/tmp/compact", fields=[...], shared_dictionary=True)

# Smaller still on disk: the three derived sidecars of each segment (about a
# third of the index) are not written but rebuilt in RAM, byte for byte, when
# the index is opened. Same answers; opening pays the rebuild (never a
# query), the rebuilt structures stay resident. Fixed at creation.
index = lucivy.Index.create("/tmp/compact", fields=[...], shared_dictionary=True, derived_in_ram=True)

# Half the size, with nothing rebuilt at open (4.1): positions=False keeps
# each token's documents and frequencies, not its positions, and writes no
# position sidecar — the whole kernel 5 289 → 2 598 MB. Every match is then
# verified on the stored text: same documents, spans and scores; literal
# queries pay a re-read of the documents found (11-19 → 27-56 ms on the
# kernel), a regex gets faster (237 → 22 ms). Every text field must be
# stored (the default); excludes derived_in_ram. Fixed at creation.
index = lucivy.Index.create("/tmp/half", fields=[...], positions=False)
```

Node: `Index.create(path, fields, shards, true, true)` for `derived_in_ram`,
`Index.create(path, fields, { positions: false })` for
`positions: false`; browser and C++: `shared_dictionary`, `derived_in_ram`,
`positions` in the config object.

### Sharded, distributed, synchronised

```python
index = lucivy.Index.create("/tmp/sharded", fields=[...], shards=4)   # parallel search

# Distributed: correct IDF across machines, nothing copied or mounted
merged = lucivy.merge_stats([node_a.export_stats(q), node_b.export_stats(q)])
hits = node_a.search_with_global_stats(q, merged, limit=10)
hits = node_a.search_with_global_stats(q, merged, allowed_ids=[3, 7, 11])  # + pre-filter

# Snapshots and deltas
blob = index.export_snapshot()                    # LUCE: every shard in one blob
served = lucivy.Index.open_snapshot(blob)         # read-only, nothing extracted
delta = server.export_sharded_delta(client.shard_versions)   # LUCIDS: changed shards only
client.apply_sharded_delta(delta)
```

## Query reference

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `type` | string | required | `contains`, `contains_split`, `startsWith`, `term`, `phrase`, `fuzzy`, `regex`, `parse`, `boolean`, `disjunction_max`, `more_like_this` |
| `field` / `fields` | string / list | required | Field(s) to search |
| `value` | string | required | Text, pattern, or query syntax |
| `distance` | int | 0 | Edit distance for fuzzy (0 = exact); sizes the candidate set for Jaro-Winkler (default 2) |
| `fuzzy_metric` | string | `levenshtein` | `levenshtein` or `jaro_winkler` |
| `min_similarity` | float | 0.9 | Jaro-Winkler acceptance threshold |
| `strict_separators` | bool | false | Relaxed: `_`, `-`, `.`, spaces ignored on both sides; strict: they must match |
| `anchor_start` | bool | false | Match must start a word |
| `exact_match` | bool | false | Match must cover whole words |
| `regex` | bool | false | Treat `value` as a regular expression |
| `filters` | array | none | Non-text filters: `eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `in`, `not_in`, `between`, `starts_with`, `contains` |

| Type | Meaning |
|------|---------|
| `contains` | Substring, fuzzy or regex, across token boundaries — the primary query |
| `contains_split` | Every whitespace-separated word is a `contains`, OR'd |
| `startsWith` / `term` | Substring at the start of a word / covering whole words |
| `phrase` | Adjacent words in order |
| `fuzzy` / `regex` | Aliases for `contains` + `distance` / `+ regex` |
| `parse` | Plain value: OR of `contains` per word × field. Boolean syntax: `AND` / `OR` / `NOT`, quotes, `+` / `-`, parentheses (`NOT` > `AND` > `OR`) |
| `boolean` / `disjunction_max` | Compose sub-queries |
| `more_like_this` | TF-IDF similarity from a reference text |

Every hit carries byte-offset highlights per field. `query_warnings(query)` returns,
without running the search, the honest caveats: separators ignored, a distance
that rewrites most of a short query, a regex that has to scan.

## Performance

### 93 983 kernel files, and every answer checked

Each row below was compared, document by document **and byte span by byte
span**, to a naive scan of the same files on disk — the "scan" column is how
long that reference took. Nine rows verified, zero mismatches. The queries are
substring, cross-token, fuzzy and regex: a whole-token engine returns nothing
for most of them, so there is no faster answer to compare against, only a
correct one.

| query | mode | documents | spans | lucivy | naive scan |
|---|---|---|---|---|---|
| `mutex_lock` | substring | 5 145 | 20 797 | **18 ms** | 3 597 ms |
| `mutex_lock` | separators relaxed | 5 825 | 22 817 | 11 ms | 3 829 ms |
| `spin_lock` | substring | 6 569 | 34 667 | 11 ms | 3 796 ms |
| `sched` | whole word | 5 284 | 27 881 | 20 ms | 4 413 ms |
| `sched` | substring | **9 289** | 53 211 | 11 ms | 3 766 ms |
| `printk` | start of token | 4 460 | 24 719 | 13 ms | 4 062 ms |
| `schdule` | fuzzy, 1 edit | 5 196 | 18 825 | 44 ms | 11 777 ms |
| `regsiter` | fuzzy, 2 edits | 34 451 | **265 797** | 778 ms | 12 933 ms |
| `spin_lock_[a-z]+` | regex | 5 510 | 24 368 | 233 ms | 435 ms |

Index: **93 983 documents, 4 938 MB** with the shared dictionary — 5.8× the
857 MB of text; 3.0.8 wrote 18 057 MB for the same files.

The two `sched` rows are the point: **5 284** documents contain it as a word,
**9 289** contain it at all — the difference is `sched_clock`, `schedule`,
`sched_domain`. Both counts are exact.

Reproduce it — the harness builds the index, runs the panel and the reference
scan, and fails if any count or span disagrees:

```bash
git clone --depth=1 --branch v7.2 https://github.com/torvalds/linux /tmp/linux-bench
V3_CORPUS=/tmp/linux-bench V3_SFX_VERSION=4 cargo test --release -p lucivy-core \
    --test test_sfx_v3_ground_truth v3_ground_truth_demo -- --ignored --nocapture
```

The numbers above come from a tree at **Linux 7.2** (`Makefile`: 7.2.0,
"Baby Opossum Posse"; copied on 28 August 2026, so at the release tag or a few
commits after it): 93 983 text files after the harness's filter. Another tree
gives other counts; what does not move is the claim itself — the harness fails
on any disagreement between its counts and spans and the scan of *your* files.

5 September 2026 (4.0.0, branch `v4`), four shards, shared dictionary, idle
machine: Intel Core Ultra 7 270K Plus (24 cores), 93 GB RAM, NVMe, Linux 7.2.
Timings are the search itself; recovering each hit's file for the comparison
is the harness's own work and is reported separately. A Jaro-Winkler row runs
in the same panel but is **timed, not verified** — see
[CHANGELOG.md](CHANGELOG.md) for why it has no reference.

### Against Elasticsearch and tantivy — one corpus, one truth, one command

Same 101 373 kernel files, 899 MB of text (Linux v7.2 at commit `8d3ae59288f1`,
pinned by the bench so a number always names the bytes it was measured on). Each engine is configured at its
best for substring search, not at its default: Elasticsearch 8.19 with a
trigram analyzer plus a `wildcard` field for regexes, tantivy 0.25 (upstream,
not the fork) with its `NgramTokenizer`. The truth of every row is the same
byte-by-byte scan of the files; a lucivy count is `OK` only when its documents
**and** its byte spans match it. Full report, generated: [docs/compare-engines-2026-09-14.md](docs/compare-engines-2026-09-14.md).

| engine | how it answers a substring | index | × text | indexing |
|---|---|---|---|---|
| Elasticsearch, standard analyzer | it does not (whole words) | 722 MB | ×0.8 | 28 s |
| Elasticsearch, trigrams + `wildcard` | trigram phrases, regex on the wildcard field | 3 050 MB | ×3.4 | 118 s |
| tantivy, default tokenizer | it does not (whole words) | 657 MB | ×0.7 | 1 s |
| tantivy, `NgramTokenizer` | trigram AND, then the stored text re-read to verify (its n-gram positions are all 0) | 735 MB | ×0.8 | 5 s |
| **lucivy 4.3, shared dictionary + `positions: false`** | suffix FST, exact spans, every match verified on the stored text | **2 517 MB** | **×2.8** | 29 s |
| **lucivy 4.3, shared dictionary + `derived_in_ram`** | suffix FST, exact spans | **3 434 MB** | **×3.8** | 35 s |
| **lucivy 4.3, shared dictionary** | suffix FST, exact spans | **5 090 MB** | **×5.7** | 35 s |

Read the first lucivy row against the second Elasticsearch one: **the index that
answers every question exactly is smaller than the one that answers some of them
silently wrong** — 2 517 MB against 3 050, and 29 s to build against 118 (the
lucivy rows are 4.3's indexing, a quarter faster than 4.2's on the same machine
and the same index; the Elasticsearch indexes were built once and reused, their
times are the first run's).

On the substring itself all three agree to the document (`mutex_lock` 5 202,
`spin_lock` 6 527, `sched` 9 214 — bold in the report). Where they part:

| asked | truth | lucivy | Elasticsearch | tantivy |
|---|---|---|---|---|
| `spin_lock`, separators strict | 6 527 | **6 527**, 12 ms, 34 436 spans | **6 527** · 0 ms, then 81 ms more to mark the top 200 | 6 563 · 118 ms |
| `spin_lock`, separators relaxed (also `spin lock`, `spin-lock`, `spinlock`) | 9 545 | **9 545**, 41 ms, 54 680 spans | 6 524 · 0 ms (+54 ms on the top 200) — not with this analyzer: its trigrams carry the underscore | 6 608 — relaxed is the only mode it has: the separator never enters its index |
| `spinlokc`, two edits, across the token boundary | 10 117 | **10 117**, 171 ms, 56 836 spans | 3 534 · 0 ms (+187 ms on the top 200) — fuzziness compares whole terms | 6 585 — same |
| `spin_lock_[a-z]+`, a regex, case folded | 5 471 | **5 471**, 237 ms (22 ms without positions), 24 156 spans | **5 471** on the wildcard field, 1 ms warm — as `[a-zA-Z]+`: Lucene's `case_insensitive` folds a pattern's literals, not its character classes — then **673 ms** more to mark the top 200 | 0 — terms are already cut |
| `de`, two characters | 100 166 | **100 166**, 7.9 M spans, 587 ms (190 ms for the documents alone) | 0, silently | 0, silently |
| `ude`, three characters | 74 500 | **74 500**, 106 ms, 478 423 spans | 68 561 · 0 ms (+28 ms on the top 200) | **74 679** · 0 ms |
| `retur -ENOMEM`, a fuzzy phrase | 14 377 | **14 377**, 40 ms, 31 937 spans | 14 374 (`span_near`), 0 ms — it does this well, then 118 ms more to mark the spans of the top 200 | — |
| **where it matched**: `mutex_lock`, 5 202 documents | 21 070 spans | **all 21 070, 13 ms** | `highlight` on the top 200: 108 ms | verifying 5 229 stored texts: 96 ms |
| your index **in your transaction** | — | **yes**: pluggable store, one commit for your rows and the index, rollback included | no: a server next to your database, a synchronisation to write | no: its own directory, its own commit |
| shards and nodes scoring **as one index**, as a library | — | **yes**, asserted by `test_federated_search` | yes, as a cluster | no: one index, one scale of scores |


Elasticsearch's times are its `took` for the documents alone; lucivy's include
every span. That is why each row now also says what `highlight` costs it to mark
the top 200 — the only figure comparable to a span lucivy returns with the answer.

**What this comparison is, and is not.** Each engine runs the configuration
its own documentation gives for substring search — Elasticsearch a trigram
analyzer plus a `wildcard` field, tantivy its `NgramTokenizer` — and every
count is judged by the same byte-by-byte scan of the files;
`benches/compare_engines.sh` replays it and
`docs/compare-engines-2026-09-05.md` is the report. Where a cell says "not
with this analyzer", a purpose-built analyzer or plugin may well get closer,
at the price of designing it, configuring it and reindexing — such a
configuration is welcome in the report. The point of the table is elsewhere:
**every question in it is answered by lucivy's default index, with nothing to
configure** — exact, relaxed across separators, fuzzy across token boundaries,
regex, two characters, the positions of every match — and each answer is
checked against the files.

The last two rows are observed, not measured: the store contract is five
methods (`load` / `save` / `delete` / `exists` / `list`) that rag3db implements
over Postgres, and the federation test asserts that a document scores the same
on its node under merged statistics as in one index holding everything. What
the other two do better: Elasticsearch answers a plain substring in 3-8 ms to
lucivy's 12-15, tantivy indexes the corpus in seconds, and both run a
term-level fuzzy in a fifth of lucivy's time at two edits (34 451 documents to
their 21 321 and 29 291 — a different question, and the report says so on every
such row). Reproduce it, Elasticsearch optional:

```bash
docker run -d --name lucivy-es -p 9200:9200 -e discovery.type=single-node \
  -e xpack.security.enabled=false -e ES_JAVA_OPTS="-Xms8g -Xmx8g" \
  docker.elastic.co/elasticsearch/elasticsearch:8.19.0
benches/compare_engines.sh /tmp/linux-bench /tmp/lucivy-compare     # writes compare_engines.md
```

### Browser against native

Measured on 14 September 2026 (4.3.0), the whole Linux 2.6.0 kernel, 4 shards,
shared dictionary, the same engine and the same queries on both sides. The
native run is the harness, verified against a byte-by-byte scan of the files it
indexed (it skips a few directories, hence 13 806 against 14 032); the browser
column is the tab's own timings (Chrome, 24-core machine, the index held in
memory, indexed by the playground's `index linux`). Same engine, same answers
per file; the two file sets are not identical, so the counts are not compared.

| | native (Rust, mmap) | browser (WASM) |
|---|---|---|
| files | 13 806 (the harness skips a few directories) | 14 032, 126 MB of text |
| index | 903 MB on disk | 1 101 MB, held in memory |
| indexing | 6.7 s (9 s in 4.2, 23 s in 4.0) | 34 s (37 s for 4.2, measured again the same night by the same method — first to last commit; 41 s in 4.0; a commit every 8 MB of text, one thread) |
| `mutex_lock`, separators relaxed | 3 ms | 4-5 ms |
| `spin_lock` / `spin_lock_init`, strict | 4 ms / 3 ms | 7-8 ms / 5 ms |
| `fuzzy schdule` (d = 1) | 11 ms | 21-23 ms |
| `fuzzy regsiter` (d = 2) | 124 ms | 258-261 ms |
| `regex spin_lock_[a-z]+` | 50 ms | 105-108 ms |

10 000 files of a modern kernel, index on disk: 3.0.8 wrote 2 307 MB; 4.0
writes 455 MB per segment, 345 MB with the shared dictionary. The browser pays
two to five times the native engine on the same index; both give the same
counts and the same byte spans, checked against a naive scan of the files.

> These are **substring** queries across token boundaries with BM25 scoring and
> exact spans — most full-text engines return nothing for them. How to run the
> measurements and the span ground truth: [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Architecture in one picture

```
Document ─ tokenizer ─┬─ inverted index (postings, term frequencies)
                      ├─ SFX v3: suffix FST + 7 sidecars per field
                      ├─ fast fields
                      └─ doc store

Query ─ FST walk (substring / trigrams / literals) ─ sibling chains across tokens
      ─ validation on the source text (Levenshtein, Jaro-Winkler, regex)
      ─ BM25 with global statistics ─ byte spans
```

Four crates and four bindings: `ld-lucivy` (engine), `lucivy-core` (`ShardedHandle`,
queries, snapshots, storage), `luciole` (actor runtime and DAGs, WASM-safe),
`lucistore` (blob storage, snapshots, deltas), plus `sparse-vector` (a sparse
vector index with WAND pruning on the same storage and sharding). The whole
design — the SFX engine, sharding, memory, the browser — is in
[ARCHITECTURE.md](ARCHITECTURE.md).

## Building from source

```bash
cargo test --lib                                   # engine, ~1 400 tests
cargo test -p lucivy-core --no-fail-fast           # integration
cd bindings/python && bash build.sh                # maturin develop, then .venv/bin/python -m pytest tests
cd bindings/python && bash build-wheel.sh          # abi3 manylinux_2_28 wheel + sdist (docker)
cd bindings/nodejs && npm run build && node test.mjs
cargo test -p lucivy-cpp
bash bindings/emscripten/build.sh                  # emcc, mimalloc, pthreads; playground/pkg/
cd playground && node serve.mjs                    # http://localhost:9877
```

## Heritage

lucivy started as a fork of [tantivy](https://github.com/quickwit-oss/tantivy)
v0.22. The low-level storage layer (segments, postings, doc store, fast fields,
tokenizers, aggregations) still derives from tantivy's codebase. Everything above
it — the SFX engine, the query system, sharding, distribution, snapshots, the
actor runtime, the blob storage, the bindings and the browser build — was
rewritten or built from scratch. Thank you to the tantivy team for a solid
foundation.

`sparse-vector` is original code, MIT, whose design is inspired by Qdrant's
sparse index — see its [NOTICE](sparse_vector/NOTICE).

## License

MIT. See [LICENSE](LICENSE).
