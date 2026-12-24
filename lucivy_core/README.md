# lucivy-core

The Rust API of [lucivy](https://github.com/L-Defraiteur/lucivy) — **one
index that answers every question, every answer checked**: BM25 full-text
search with substring matching across token boundaries, fuzzy search
(Levenshtein or Jaro-Winkler) across those boundaries, regex, two-character
needles, boolean query syntax and exact byte-offset highlights, from one
default index with nothing to configure per question, and a ground-truth
harness that compares every answer to a scan of the files. This crate is the recommended entry point: it wraps the
[`ld-lucivy`](https://crates.io/crates/ld-lucivy) engine with a sharded handle,
a JSON query builder, snapshots and deltas, and pluggable storage.

Also available as [Python](https://pypi.org/project/lucivy/),
[Node.js](https://www.npmjs.com/package/lucivy),
[browser (WASM)](https://www.npmjs.com/package/lucivy-wasm) and C++ packages,
all on this crate. Apache 2.0 (see License). Every answer is checked against the
files by the ground-truth harness (93 983 kernel files, ten query modes, zero
mismatches), and the index lives where you put it: a directory, a blob store
inside your transaction, a snapshot served in place, the browser's OPFS. 4.0:
the index is 3.7× smaller than 3.0.8 (the kernel: 18 057 → 4 938 MB, 3 344 with
`derived_in_ram`), `shared_dictionary` and `derived_in_ram` are options of the
schema, and 4.0 opens 3.0.x indexes (the first commit converts them for good).

```toml
[dependencies]
lucivy-core = "4.1"
```

## Quick start

```rust
use lucivy_core::sharded_handle::ShardedHandle;
use lucivy_core::query::{QueryConfig, SchemaConfig};

// A schema is JSON — the same shape every binding takes.
let config: SchemaConfig = serde_json::from_value(serde_json::json!({
    "fields": [
        { "name": "path",    "type": "text" },
        { "name": "content", "type": "text" },
        { "name": "stars",   "type": "u64", "fast": true }
    ],
    "shards": 4,
    // One dictionary per shard instead of one per segment: about 20 % less
    // disk and RAM, queries slightly slower at cold cache (roughly x1.2 to
    // x1.6 on exact queries, fuzzy ones faster), same answers. Off by
    // default; fixed at creation.
    "shared_dictionary": false,
    // The three derived sidecars of each segment rebuilt in RAM when the
    // index opens instead of written: about a third less on disk, opening
    // pays the rebuild (never a query). Off by default; fixed at creation.
    "derived_in_ram": false,
    // false (4.1): documents and frequencies instead of positions, about
    // half the index; every match verified on the stored text, same
    // answers. On by default; fixed at creation.
    "positions": true
}))?;

let index = ShardedHandle::create("/tmp/my_index", &config)?;
index.add_document_json(1, &serde_json::json!({
    "path": "src/lock.c",
    "content": "void *buf = kmalloc(size, GFP_KERNEL); spin_lock_init(&lock);",
    "stars": 3
}))?;
index.commit()?;

// Substring, across token boundaries, with byte spans per field.
let query = QueryConfig {
    query_type: "contains".into(),
    field: Some("content".into()),
    value: Some("lock_init".into()),
    ..Default::default()
};
for hit in index.search_with_docs(&query, 10)? {
    println!("{:.3} shard {} spans {:?}", hit.score, hit.shard_id, hit.highlights);
    // hit.doc is the stored document (ld_lucivy::LucivyDocument)
}
index.close()?;
# Ok::<(), String>(())
```

## Field indexing options

`indexed` controls indexing for numeric fields (`u64`, `i64`, `f64`), where it
is false by default. Fields of type `text` or `string` are always indexed:
`indexed: false` is ignored for these types. `stored` is a separate option.

Schema construction prints one warning per affected field on stderr, in field
order. A sharded index constructs several schemas, so the warning may repeat
for each shard. Applications can inspect the same warnings without creating
an index or producing output through
`lucivy_core::handle::schema_warnings(&config) -> Vec<String>`.
This function reports ignored options; it does not validate or change the schema.

## Queries

One `QueryConfig` (also deserialised from JSON) covers every query type:

| `query_type` | what runs |
|---|---|
| `contains` | substring across tokens — `distance` makes it fuzzy, `regex: true` a regex, `anchor_start` / `exact_match` bound it to words |
| `contains_split` | each whitespace-separated word is a `contains`, OR'd |
| `startsWith`, `term`, `phrase` | at a word start · covering whole words · adjacent words in order |
| `fuzzy`, `regex` | aliases of `contains` + `distance` / `+ regex` |
| `parse` | plain value: OR of `contains` per word × field; boolean syntax `AND` / `OR` / `NOT`, quotes, `+` / `-`, parentheses |
| `boolean`, `disjunction_max` | composition (`must` / `should` / `must_not`) |
| `more_like_this` | TF-IDF similarity |

```rust
# use lucivy_core::query::QueryConfig;
// Fuzzy by Jaro-Winkler: the trigram pigeonhole at `distance` (default 2)
// generates candidates, the similarity decides and ranks.
let jw = QueryConfig {
    query_type: "fuzzy".into(),
    field: Some("content".into()),
    value: Some("kmaloc".into()),
    fuzzy_metric: Some("jaro_winkler".into()),
    min_similarity: Some(0.9),
    ..Default::default()
};

// Boolean syntax over several fields.
let parsed = QueryConfig {
    query_type: "parse".into(),
    fields: Some(vec!["content".into(), "path".into()]),
    value: Some("kmalloc AND NOT kfree".into()),
    ..Default::default()
};

// Strict separators: `spin_lock` must not match `spin-lock`.
let strict = QueryConfig {
    query_type: "contains".into(),
    field: Some("content".into()),
    value: Some("spin_lock".into()),
    strict_separators: Some(true),
    ..Default::default()
};
```

Separators are *relaxed* by default: `_`, `-`, `.`, `/` and spaces are ignored
on both sides, so `rag3weaver` finds `rag3_weaver`; the highlight covers the
real bytes. Non-text fields are filtered with `filters` (`eq`, `ne`, `lt`,
`lte`, `gt`, `gte`, `in`, `not_in`, `between`, `starts_with`, `contains`).

`index.query_warnings(&query)` returns, without running anything, what the
engine will really do — separators ignored, a distance that rewrites most of a
short query, a regex with no usable literal that has to scan.

`index.search_filtered(&query, limit, None, allowed_ids)` (a `HashSet<u64>`)
pre-filters by document id and only wakes the shards that hold those ids.

## A smaller index: the shared dictionary

`"shared_dictionary": true` at creation (`sfx_version` 4) stores each
distinct token text once per shard instead of once per segment (indexing
costs ×1.5 — the kernel: 107 s against 56 —: a commit names its segments'
new texts, `SfxDictionaryMeta::pending_segments`, and returns; a background
task merges them into the next generation; a search waits for that merge by
default, `"dictionary_wait"`, so that its cost never depends on when it
runs): the suffix
FST, the texts and the sibling table live in per-shard *generations*
(`dict-<g>.*`, one per commit, compacted past `LUCIVY_DICT_MAX_GENERATIONS`
= 8), and a segment keeps only its postings and position maps plus a
`.gmap` naming its ids. Measured on the Linux kernel: −20 % on 30 000 files
(1 659 → 1 327 MB), −23 % on 93 983 (7.3 → 5.6 GB); counts, spans and
scores identical to the default; queries ×0.8 to ×1.6 at cold cache (the
FST phase of a query is planned once per shard, in parallel, before the
segments resolve their postings). A commit also writes the shard's new
texts. **The default since 4.0.0**: `"shared_dictionary": false` keeps a
suffix FST per segment (indexing ×1.5 faster, an index 23 % bigger — and the
layout a lazy blob-store open stays fully lazy on: a dictionary index reads
its `dict-*` files whole at open).

## Half the size: `"positions": false` (4.1)

`"positions": false` at creation keeps each token's documents and term
frequencies instead of its positions (postings `SFP6`, `WSP6`) and writes
neither `.posmap`, `.word_pos_map` nor `.sibling_v3` — nothing positional is
computed at indexing or in merges either. The Linux kernel (Linux 7.2,
101 141 files, 941 MB of text): 5 289 → 2 598 MB, ×5.6 → ×2.8 the text;
10 000 files −37 %, 30 000 −41 %; indexing 109 → 101 s in 4.1, 47 s in 4.2, 35 s in 4.3. A query takes its
candidate documents from the index — the FST phase reads no position — and
verifies each one on the stored text with the ground truth's own
definitions (`suffix_fst::briques::stored`): same documents, same spans,
same scores (`tests/test_positions_off.rs`; the ground-truth panel 10/10 on
10 000 files, 30 000 and the kernel). Some queries pay for the re-read
(whole kernel, file cache warm: literal substrings 11-19 → 27-56 ms, a
one-edit fuzzy 50 → 200 ms), others get faster (a regex 237 → 22 ms, a
two-character needle 630-700 → 330 ms). Every text field must be stored
(the default); refused with `derived_in_ram` and with `sfx_version` 2;
fixed at creation; an index created with it cannot be searched by 4.0.x (it opens, and every search fails: `sfxpost: invalid V2 format`).

## Sharding and distribution

`ShardedHandle` runs N shards in parallel over a shared actor pool
([`luciole`](https://crates.io/crates/luciole)); BM25 statistics are aggregated
over every shard before scoring, so scores are **identical** with 1 or 4 shards.
Routing is `balance_weight = 1.0` (round-robin, fastest indexing) or lower
(token-aware, co-locates similar documents).

For several machines: `export_stats(&query)` on each node,
`ExportableStats::merge(&stats)` on the coordinator,
`search_with_global_stats(&query, &merged, limit)` on each node, then merge the
top-k — every node scores with the global IDF.

## Snapshots and deltas

```rust
# use lucivy_core::sharded_handle::ShardedHandle;
# use lucivy_core::snapshot;
# fn demo(index: &ShardedHandle) -> Result<(), String> {
// LUCE: every shard's live files in one blob.
let blob: Vec<u8> = snapshot::export_to_snapshot(index, std::path::Path::new("/tmp/my_index"))?;

// Extract it into a fresh directory…
let copy = snapshot::import_from_snapshot(&blob, std::path::Path::new("/tmp/copy"))?;

// …or serve it in place, read-only, without extracting: the blob *is* the
// index, its files are slices of it. Memory cost = the blob's length.
let served = ShardedHandle::open_snapshot(ld_lucivy::directory::OwnedBytes::new(blob))?;
assert!(served.is_read_only());
# Ok(()) }
```

Incremental sync: `export_sharded_delta(&client_versions)` on the server ships
only the shards that changed (LUCIDS, with their `.del` files);
`apply_sharded_delta(&delta)` on the client writes the new segments and reloads.

## Bring your own storage (ACID)

An index's files are blobs. Implement `lucistore::BlobStore` — `load`, `save`,
`delete`, `exists`, `list`, plus the optional `blob_len` / `load_range` pair —
and lucivy runs on it: the blobs are the truth, the local mmap cache is
disposable. A transactional database becomes the store; rag3db does this over
Postgres.

```rust
# use std::sync::Arc;
# use lucivy_core::sharded_handle::ShardedHandle;
# use lucivy_core::query::SchemaConfig;
use lucivy_core::blob_directory::{BlobShardStorage, BlobLoadMode};
use lucistore::blob_store::MemBlobStore;   // your own BlobStore in real life

# fn demo(config: &SchemaConfig) -> Result<(), String> {
let store = Arc::new(MemBlobStore::new());
let cache = std::env::temp_dir().join("lucivy-cache");
let storage = BlobShardStorage::new(store.clone(), "my_index", &cache);
let index = ShardedHandle::create_with_storage(Box::new(storage), config)?;
// …
index.close()?;

// Reopen lazily: a file is pulled on its first byte read (blob_len / load_range).
let storage = BlobShardStorage::new(store, "my_index", &cache).with_load_mode(BlobLoadMode::Lazy);
let index = ShardedHandle::open_with_storage(Box::new(storage))?;
# let _ = index; Ok(()) }
```

The store's methods run on lucivy's scheduler threads: they must be thread-safe
and must not call back into the index.

## Maintenance and memory

- `compact(max_docs)` — merge every shard down to segments of at most `max_docs`
  documents, then commit; once after a bulk load.
- `wait_merges_quiet()` — a commit returning never meant "nothing is merging";
  call this before measuring, exporting or preloading.
- `index_bytes()`, `residency()`, `memory_warnings()`, `preload()` — how big
  the index is, whether this build holds it in memory or streams it
  (`LUCIVY_RAM_INDEX_MAX`, 3 GB on wasm32), and loading it once.
- `drop_index()` — close and delete every file, through the store if any.

Indexing threads (4.2): the writer takes `min(cores, 16)` threads natively
(one in the browser), with the postings heap and the suffix collector's budget
expressed per thread (25 MB and 128 MB) so segments keep their size as the
count grows; `LUCIVY_WRITER_THREADS`, `LUCIVY_WRITER_HEAP` and `LUCIVY_SFX_HEAP`
override. The dictionary folds stay in the background up to
`LUCIVY_DICT_MAX_PENDING` (64) pending pairs, and the ids already found are
cached in a lock-free table verified against the stored texts. The whole kernel
on a 24-core machine: 97 → 48 s, the same index.

Environment knobs (`LUCIVY_SFX_HEAP`, `LUCIVY_MAX_PENDING_FINALIZE`,
`LUCIVY_MAX_INFLIGHT_DOCS`, `LUCIVY_MAX_MERGED_DOCS`, `LUCIVY_MERGE_CONCURRENCY`,
`LUCIVY_SCHEDULER_THREADS`, `LUCIVY_VERBOSE`) bound indexing memory and
parallelism; the defaults are the measured ones on native and on wasm32.
`LUCIVY_HIGHLIGHT_SPAN_CAP` (4 M native, 1 M wasm) bounds the spans a search
records before it repeats itself for its top-k only, and
`LUCIVY_MAX_MATCHES_PER_SEGMENT` (4 M native, 20 k wasm) bounds what one
segment resolves for one query — a one-letter query over a large corpus
otherwise produces tens of millions of both; past the cap it is truncated on
that segment rather than killing the process, and `index.last_search_truncated()`
says so. `0` disables either cap.

## How it works

Every suffix of every token goes into a Suffix FST, partitioned by where it
starts (token start, inside a token, whole word); a sibling table records which
token follows which, so a walk can cross token boundaries; every match is then
verified on the source text — Levenshtein or Jaro-Winkler for fuzzy, the regex
itself for regex — which is what makes the spans exact. The design, the segment
files and the measurements are in the repository's
[ARCHITECTURE.md](https://github.com/L-Defraiteur/lucivy/blob/main/ARCHITECTURE.md).

## License

Apache License 2.0 from 4.8.0, see [LICENSE](LICENSE). Versions published before 4.8.0 stay under MIT. It depends on `ld-lucivy`, whose code taken from Tantivy and fst keeps its MIT license: see [NOTICE](NOTICE).
