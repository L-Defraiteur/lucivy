//! DAG-based search orchestration for sharded indexes.
//!
//! ```text
//! drain ── flush ──┬── prescan_0 ──┐                    ┌── search_0 ──┐
//!                  ├── prescan_1 ──┼── merge_prescan ── build_weight ──┼── search_1 ──┼── merge
//!                  └── prescan_2 ──┘                    └── search_2 ──┘
//! ```
//!
//! Prescan nodes run SFX walks (contains/startsWith) and regex walks in
//! parallel (one per shard) for globally consistent BM25 scoring.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

use luciole::node::{Node, NodeContext, PortDef};
use luciole::port::{PortType, PortValue};
use luciole::Dag;

use ld_lucivy::query::Weight;
use ld_lucivy::schema::Schema;

use crate::bm25_global::{AggregatedBm25StatsOwned, ExportableStats};
use crate::handle::LucivyHandle;
use crate::query::QueryConfig;
use crate::sharded_handle::{ShardMsg, ShardedSearchResult, ScoredEntry};

/// Prescan result from one shard:
/// (sfx_cache, sfx_freqs, regex_cache, regex_freqs).
type PrescanResult = (
    HashMap<(String, ld_lucivy::index::SegmentId), ld_lucivy::query::CachedSfxResult>,
    HashMap<String, u64>,
    HashMap<ld_lucivy::index::SegmentId, ld_lucivy::query::CachedRegexResult>,
    HashMap<String, u64>,
);

// ---------------------------------------------------------------------------
// DrainNode — flush ingestion pipeline
// ---------------------------------------------------------------------------

pub(crate) struct DrainNode {
    pipeline: Arc<luciole::StreamDag>,
}

impl DrainNode {
    pub fn new(pipeline: Arc<luciole::StreamDag>) -> Self {
        Self { pipeline }
    }
}

impl Node for DrainNode {
    fn node_type(&self) -> &'static str { "drain_pipeline" }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::trigger("done")]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        self.pipeline.drain();
        ctx.info("pipeline drained");
        ctx.trigger("done");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// FlushNode — commit uncommitted shards
// ---------------------------------------------------------------------------

pub(crate) struct FlushNode {
    shards: Vec<Arc<LucivyHandle>>,
    shard_pool: luciole::Pool<ShardMsg>,
}

impl FlushNode {
    pub fn new(shards: Vec<Arc<LucivyHandle>>, shard_pool: luciole::Pool<ShardMsg>) -> Self {
        Self { shards, shard_pool }
    }
}

impl Node for FlushNode {
    fn node_type(&self) -> &'static str { "flush_uncommitted" }
    fn inputs(&self) -> Vec<PortDef> {
        vec![PortDef::trigger("trigger")]
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::trigger("done")]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        let mut flushed = 0u32;
        for i in 0..self.shard_pool.len() {
            if self.shards[i].has_uncommitted() {
                // A refused commit is the search's error (28 December 2026), as in `ShardedHandle::search_views`.
                match self.shard_pool.worker(i).request(
                    |r| ShardMsg::Commit { fast: false, reply: r },
                    "flush_shard",
                ) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) | Err(e) => {
                        return Err(format!("shard_{i}: the writes added before the search could not be committed: {e}"))
                    }
                }
                flushed += 1;
            }
        }
        ctx.metric("shards_flushed", flushed as f64);
        ctx.info(&format!("flushed {flushed} shards"));
        ctx.trigger("done");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// PrescanShardNode — SFX walk on ONE segment (one node per shard x segment)
// ---------------------------------------------------------------------------
//
// This used to be one node per shard, each looping over that shard's segments
// sequentially. Because the loop ran inside an actor handler, nothing underneath
// it could fan out again: execute_dag deliberately runs nested DAGs inline to
// avoid pool starvation, so a shard's segments were always walked one by one.
// Flattening the fan-out to (shard, segment) puts every unit of prescan work at
// the same DAG level, so the scheduler parallelises all of it at once and the two
// levers — sharding and per-segment parallelism — finally compose.

pub(crate) struct PrescanShardNode {
    segments: Vec<ld_lucivy::index::SegmentReader>,
    sfx_prescan_params: Vec<ld_lucivy::query::SfxPrescanParam>,
    regex_prescan_params: Vec<ld_lucivy::query::RegexPrescanParam>,
}

impl PrescanShardNode {
    pub fn new(
        segments: Vec<ld_lucivy::index::SegmentReader>,
        sfx_prescan_params: Vec<ld_lucivy::query::SfxPrescanParam>,
        regex_prescan_params: Vec<ld_lucivy::query::RegexPrescanParam>,
    ) -> Self {
        Self { segments, sfx_prescan_params, regex_prescan_params }
    }
}

impl Node for PrescanShardNode {
    fn node_type(&self) -> &'static str { "prescan_shard" }
    fn inputs(&self) -> Vec<PortDef> {
        vec![PortDef::trigger("trigger")]
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("prescan", PortType::of::<PrescanResult>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        if self.sfx_prescan_params.is_empty() && self.regex_prescan_params.is_empty() {
            ctx.set_output("prescan", PortValue::new(
                (HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new()) as PrescanResult,
            ));
            return Ok(());
        }

        use ld_lucivy::query::{
            run_sfx_walk, tokenize_query, CachedSfxResult, CachedRegexResult,
            RawPostingEntry, build_resolver, run_regex_prescan,
        };
        use ld_lucivy::suffix_fst::file::SfxFileReader;
        use ld_lucivy::suffix_fst::section_file::detect_sfx_version_of;

        let mut sfx_cache = HashMap::new();
        let mut sfx_freqs: HashMap<String, u64> = HashMap::new();
        let mut regex_cache = HashMap::new();
        let mut regex_freqs: HashMap<String, u64> = HashMap::new();

        // --- SFX prescan (existing logic, unchanged) ---
        for seg_reader in &self.segments {
            for param in &self.sfx_prescan_params {
                let sfx_data = match seg_reader.sfx_file(param.field) {
                    Some(d) => d,
                    None => continue,
                };
                // Dispatch on the on-disk format, exactly like
                // ContainsQueryV3::prescan_segments does. This node used to open
                // every .sfx with the v1/v2 reader unconditionally, so any v3 index
                // reached through ShardedHandle failed outright on "invalid .sfx
                // magic bytes" — v3 + sharding had simply never been wired.
                //
                // The version comes from a four-byte header read: on a lazy
                // directory, `read_bytes()` of the whole slice materialised every
                // .sfx of every shard on every search (a batched search did it once
                // per batch — 572 loads of 117 files, 11.6 GB, for one query in the
                // browser) only to skip the segment as v3 right after.
                let version = detect_sfx_version_of(sfx_data).unwrap_or(1);
                // v3 segments are not prescanned here: `BuildWeightNode` hands
                // every v3 segment of every shard to `Query::prescan_segments`
                // at once — the same call `search_with_global_stats` makes —
                // which is the only place that knows how to prescan contains,
                // fuzzy AND regex v3 (each is parallel inside). This node used
                // to run the contains walk for v3 and skip fuzzy, so fuzzy and
                // regex prescanned themselves in `weight()` on shard 0 only:
                // a 4-shard index answered a quarter of the fuzzy results
                // (distributed coherence panel, 23 August).
                if version == 3 {
                    continue;
                }
                let sfx_bytes = sfx_data.read_bytes()
                    .map_err(|e| format!("read sfx: {e}"))?;
                let (doc_tf, highlights) = {
                    let sfx_reader = SfxFileReader::open(sfx_bytes.as_ref())
                        .map_err(|e| format!("open sfx: {e}"))?;

                    let pr = build_resolver(seg_reader, param.field)
                        .map_err(|e| format!("resolver: {e}"))?;
                    let resolver = |ord: u64| -> Vec<RawPostingEntry> {
                        pr.resolve(ord).into_iter().map(|e| {
                            RawPostingEntry {
                                doc_id: e.doc_id, token_index: e.position,
                                byte_from: e.byte_from, byte_to: e.byte_to,
                            }
                        }).collect()
                    };

                    let (tokens, seps) = tokenize_query(&param.query_text);
                    let seg_str = format!("{:?}", seg_reader.segment_id());
                    run_sfx_walk(
                        &sfx_reader, &resolver, &param.query_text,
                        &tokens, &seps,
                        param.anchor_start, param.exact_match,
                        param.continuation, param.strict_separators,
                        Some(&seg_str),
                        None,
                    )
                };

                let freq_key = format!("{}:{}", param.field.field_id(), param.query_text);
                *sfx_freqs.entry(freq_key.clone()).or_insert(0) += doc_tf.len() as u64;
                if !doc_tf.is_empty() {
                    sfx_cache.insert((freq_key, seg_reader.segment_id()), CachedSfxResult::new(doc_tf, highlights));
                }
            }
        }

        // --- Regex prescan (NEW) ---
        // DFA compiled inside run_regex_prescan per segment.
        for param in &self.regex_prescan_params {
            for seg_reader in &self.segments {
                // v3 segments: see above, prescanned by the query itself.
                let is_v3 = seg_reader.sfx_file(param.field)
                    .and_then(ld_lucivy::suffix_fst::section_file::detect_sfx_version_of)
                    == Some(3);
                if is_v3 { continue; }
                let (doc_tf, highlights) = run_regex_prescan(
                    seg_reader, param.field, &param.pattern, param.anchor_start,
                ).map_err(|e| format!("regex prescan: {e}"))?;

                *regex_freqs.entry(param.pattern.clone()).or_insert(0) += doc_tf.len() as u64;
                if !doc_tf.is_empty() {
                    regex_cache.insert(seg_reader.segment_id(), CachedRegexResult {
                        doc_tf, highlights, doc_coverage: Vec::new(),
                    });
                }
            }
        }

        ctx.metric("segments_scanned", (sfx_cache.len() + regex_cache.len()) as f64);
        ctx.set_output("prescan", PortValue::new(
            (sfx_cache, sfx_freqs, regex_cache, regex_freqs) as PrescanResult,
        ));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MergePrescanNode — aggregate prescan results from all shards
// ---------------------------------------------------------------------------

pub(crate) struct MergePrescanNode {
    /// Number of prescan nodes to gather — one per (shard, segment) pair.
    num_shards: usize,
}

impl MergePrescanNode {
    pub fn new(num_prescan_nodes: usize) -> Self {
        Self { num_shards: num_prescan_nodes }
    }
}

impl Node for MergePrescanNode {
    fn node_type(&self) -> &'static str { "merge_prescan" }
    fn inputs(&self) -> Vec<PortDef> {
        (0..self.num_shards)
            .map(|i| PortDef::required(
                Box::leak(format!("prescan_{i}").into_boxed_str()),
                PortType::of::<PrescanResult>(),
            ))
            .collect()
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("merged", PortType::of::<PrescanResult>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        let mut merged_sfx_cache = HashMap::new();
        let mut merged_sfx_freqs: HashMap<String, u64> = HashMap::new();
        let mut merged_regex_cache = HashMap::new();
        let mut merged_regex_freqs: HashMap<String, u64> = HashMap::new();

        for i in 0..self.num_shards {
            let port = format!("prescan_{i}");
            if let Some(value) = ctx.take_input(&port) {
                if let Some((sfx_cache, sfx_freqs, regex_cache, regex_freqs)) = value.take::<PrescanResult>() {
                    merged_sfx_cache.extend(sfx_cache);
                    for (key, freq) in sfx_freqs {
                        *merged_sfx_freqs.entry(key).or_insert(0) += freq;
                    }
                    merged_regex_cache.extend(regex_cache);
                    for (key, freq) in regex_freqs {
                        *merged_regex_freqs.entry(key).or_insert(0) += freq;
                    }
                }
            }
        }

        ctx.metric("total_segments", (merged_sfx_cache.len() + merged_regex_cache.len()) as f64);
        ctx.set_output("merged", PortValue::new(
            (merged_sfx_cache, merged_sfx_freqs, merged_regex_cache, merged_regex_freqs) as PrescanResult,
        ));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// BuildWeightNode — compile Weight with prescan results + global stats
// ---------------------------------------------------------------------------

pub(crate) struct BuildWeightNode {
    /// The view of each shard this search was given (`DagOpts::views`): its statistics, its prescan and the weight's
    /// cache are read in them, and the shards run the weight in the same ones.
    views: Vec<ld_lucivy::Searcher>,
    /// Pre-built query (constructed once before the DAG, not inside it).
    query: Box<dyn ld_lucivy::query::Query>,
    /// The query already prescanned every v3 segment (a batched search did
    /// it shard batch by shard batch): do not prescan again here.
    prescanned: bool,
    /// The shards this search visits, each with its allowed-id share. The
    /// prescan runs on these only, and on readers carrying the filter: a
    /// filtered search used to prescan every segment of every shard — walk,
    /// postings, verification, spans — and drop the rest at the collector.
    active: Vec<(usize, Option<Arc<HashSet<u64>>>)>,
    /// Federated search: statistics merged across nodes, which replace this
    /// node's aggregate and override the document frequencies its own
    /// prescan found (see [`DagOpts::global_stats`]).
    global_stats: Option<Arc<ExportableStats>>,
}

impl BuildWeightNode {
    pub fn new(
        views: Vec<ld_lucivy::Searcher>,
        query: Box<dyn ld_lucivy::query::Query>,
        active: Vec<(usize, Option<Arc<HashSet<u64>>>)>,
    ) -> Self {
        Self { views, query, prescanned: false, active, global_stats: None }
    }

    pub fn with_global_stats(mut self, stats: Option<Arc<ExportableStats>>) -> Self {
        self.global_stats = stats;
        self
    }

    pub fn prescanned(mut self, yes: bool) -> Self {
        self.prescanned = yes;
        self
    }
}

impl Node for BuildWeightNode {
    fn node_type(&self) -> &'static str { "build_weight" }
    fn inputs(&self) -> Vec<PortDef> {
        vec![
            PortDef::optional("prescan", PortType::of::<PrescanResult>()),
            PortDef::optional("trigger", PortType::Trigger),  // for fast path (no prescan)
        ]
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("weight", PortType::of::<Arc<dyn Weight>>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        // The search's views, never the shards' views of the moment: a merge between the preparation and the run
        // replaced prepared segments by one the weight's cache did not know, and its documents were lost.
        let searchers: Vec<ld_lucivy::Searcher> = self.views.clone();
        // Documents a filtered search scores against (see `with_subset_docs`);
        // None when no shard carries a filter.
        let mut subset_docs: Option<u64> = None;

        // Get prescan results from merge_prescan node
        let (sfx_cache, sfx_freqs, regex_cache, regex_freqs) = ctx.take_input("prescan")
            .and_then(|v| v.take::<PrescanResult>())
            .unwrap_or_default();

        // v3 segments of every shard, prescanned by the query itself (see
        // PrescanShardNode). Sets each sub-query's cache and its doc_freq
        // summed over all shards of this node.
        let mut v3_segments: Vec<ld_lucivy::SegmentReader> = Vec::new();
        let filtered = self.active.iter().any(|(_, f)| f.is_some());
        let mut allowed_docs = 0u64;
        let mut allowed_tokens: HashMap<ld_lucivy::schema::Field, u64> = HashMap::new();
        for (shard_id, allowed) in &self.active {
            let Some(searcher) = self.views.get(*shard_id) else { continue };
            for seg in searcher.segment_readers() {
                let is_v3 = seg.sfx_fields().next().is_some_and(|field| {
                    seg.sfx_file(field)
                        .and_then(ld_lucivy::suffix_fst::section_file::detect_sfx_version_of)
                        == Some(3)
                });
                let reader = match allowed {
                    Some(ids) => crate::sharded_handle::filtered_segment_reader(seg, ids)?,
                    None => seg.clone(),
                };
                allowed_docs += reader.num_docs() as u64;
                if filtered {
                    view_tokens(seg, &reader, &mut allowed_tokens)?;
                }
                if is_v3 { v3_segments.push(reader); }
            }
        }
        // A batched search prescanned every batch already and its node sees
        // one batch's filter: keep the corpus statistics there.
        if filtered && !self.prescanned {
            subset_docs = Some(allowed_docs);
        }
        let mut sfx_freqs = sfx_freqs;
        if !v3_segments.is_empty() {
            let refs: Vec<&ld_lucivy::SegmentReader> = v3_segments.iter().collect();
            if !self.prescanned {
                self.query.prescan_segments(&refs).map_err(|e| format!("v3 prescan: {e}"))?;
            }
            let mut v3_freqs = HashMap::new();
            self.query.collect_prescan_doc_freqs(&mut v3_freqs);
            for (k, v) in v3_freqs {
                *sfx_freqs.entry(k).or_insert(0) += v;
            }
        }

        // Inject SFX prescan results (v2 segments' cache extends the v3 one)
        if !sfx_freqs.is_empty() {
            self.query.set_global_contains_doc_freqs(&sfx_freqs);
            self.query.inject_prescan_cache(sfx_cache);
        }

        // Inject regex prescan results (v2 segments)
        if !regex_freqs.is_empty() {
            self.query.set_global_regex_doc_freqs(&regex_freqs);
            self.query.inject_regex_prescan_cache(regex_cache);
        }

        // Federated: the coordinator's statistics are the ones every node
        // scores with, and its document frequencies override what the local
        // prescan counted. The prescan still had to run — it is what fills
        // the cache the scorers replay; only the frequencies are global.
        let stats: Arc<dyn ld_lucivy::query::Bm25StatisticsProvider + Send + Sync> =
            match &self.global_stats {
                Some(global) => {
                    if !global.contains_doc_freqs.is_empty() {
                        self.query.set_global_contains_doc_freqs(&global.contains_doc_freqs);
                    }
                    if !global.regex_doc_freqs.is_empty() {
                        self.query.set_global_regex_doc_freqs(&global.regex_doc_freqs);
                    }
                    Arc::clone(global) as Arc<dyn ld_lucivy::query::Bm25StatisticsProvider + Send + Sync>
                }
                None => {
                    let mut local = AggregatedBm25StatsOwned::new(searchers);
                    if let Some(n) = subset_docs {
                        local = local.with_subset(n, allowed_tokens);
                    }
                    Arc::new(local)
                }
            };
        let searcher_0 = self.views.first().ok_or("build_weight: no view")?.clone();
        let enable_scoring = ld_lucivy::query::EnableScoring::enabled_from_statistics_provider(
            stats, &searcher_0,
        );
        let weight: Arc<dyn Weight> = self.query
            .weight(enable_scoring)
            .map_err(|e| format!("weight: {e}"))?
            .into();

        ctx.metric("compiled", 1.0);
        if self.query.prescan_truncated() {
            ctx.metric("truncated", 1.0);
        }
        door_between_preparing_and_running_a_search();
        ctx.set_output("weight", PortValue::new(weight));
        Ok(())
    }
}

/// Test door between the preparation of a search (prescan, statistics, the weight and its per-segment cache) and its
/// run on the shards: a witness merges the segments there, so that the run sees a view the preparation did not
/// (ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`, the section on the preparation). Nothing
/// outside a build with the test doors.
#[inline]
fn door_between_preparing_and_running_a_search() {
    #[cfg(feature = "failpoints")]
    fail::fail_point!("ShardedHandle::between_preparing_and_running_a_search");
}

// extract_contains_terms removed — prescan params are now derived from the
// built query via sfx_prescan_params(), so there's a single source of truth.

// ---------------------------------------------------------------------------
// SearchShardNode — execute weight on one shard (via shard pool)
// ---------------------------------------------------------------------------

pub(crate) struct SearchShardNode {
    shard_pool: luciole::Pool<ShardMsg>,
    shard_id: usize,
    top_k: usize,
    filter: Option<Arc<HashSet<u64>>>,
    /// The shard's view of this search, the one its weight was prepared in: the actor runs the weight there.
    view: ld_lucivy::Searcher,
}

impl SearchShardNode {
    pub fn new(shard_pool: luciole::Pool<ShardMsg>, shard_id: usize, top_k: usize, view: ld_lucivy::Searcher) -> Self {
        Self { shard_pool, shard_id, top_k, filter: None, view }
    }

    pub fn with_filter(mut self, filter: Arc<HashSet<u64>>) -> Self {
        self.filter = Some(filter);
        self
    }
}

impl Node for SearchShardNode {
    fn node_type(&self) -> &'static str { "search_shard" }
    fn inputs(&self) -> Vec<PortDef> {
        vec![
            PortDef::required("weight", PortType::of::<Arc<dyn Weight>>()),
            PortDef::optional("trigger", PortType::Trigger),
        ]
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("hits", PortType::of::<Vec<ShardedSearchResult>>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        let weight = ctx.input("weight")
            .ok_or("missing weight")?
            .downcast::<Arc<dyn Weight>>()
            .ok_or("wrong weight type")?
            .clone();

        let filter = self.filter.clone();
        let view = self.view.clone();
        let result = self.shard_pool.worker(self.shard_id).request(
            |r| ShardMsg::Search { weight, top_k: self.top_k, filter, view, reply: r },
            "search_shard",
        ).map_err(|e| format!("shard_{} request: {e}", self.shard_id))?;

        // The view the shard searched goes with every hit: its addresses mean
        // something in it only.
        let (view, hits) = result.map_err(|e| format!("shard_{}: {e}", self.shard_id))?;
        let results: Vec<ShardedSearchResult> = hits.into_iter()
            .map(|(score, addr)| ShardedSearchResult {
                score, shard_id: self.shard_id, doc_address: addr, view: Some(view.clone()),
            })
            .collect();

        ctx.metric("hits", results.len() as f64);
        ctx.set_output("hits", PortValue::new(results));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MergeResultsNode — binary heap merge from all shards
// ---------------------------------------------------------------------------

pub(crate) struct MergeResultsNode {
    num_shards: usize,
    top_k: usize,
}

impl MergeResultsNode {
    pub fn new(num_shards: usize, top_k: usize) -> Self {
        Self { num_shards, top_k }
    }
}

impl Node for MergeResultsNode {
    fn node_type(&self) -> &'static str { "merge_results" }
    fn inputs(&self) -> Vec<PortDef> {
        (0..self.num_shards)
            .map(|i| PortDef::required(
                Box::leak(format!("hits_{i}").into_boxed_str()),
                PortType::of::<Vec<ShardedSearchResult>>(),
            ))
            .collect()
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("results", PortType::of::<Vec<ShardedSearchResult>>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        let mut heap = BinaryHeap::with_capacity(self.top_k + 1);

        for i in 0..self.num_shards {
            let port = format!("hits_{i}");
            if let Some(value) = ctx.take_input(&port) {
                if let Some(hits) = value.take::<Vec<ShardedSearchResult>>() {
                    for r in hits {
                        heap.push(ScoredEntry {
                            score: r.score, shard_id: r.shard_id, doc_address: r.doc_address, view: r.view,
                        });
                        if heap.len() > self.top_k { heap.pop(); }
                    }
                }
            }
        }

        // into_sorted_vec() returns ascending by Ord. Our Ord is reversed
        // (min-heap), so ascending = highest score first. No reverse needed.
        let results: Vec<ShardedSearchResult> = heap
            .into_sorted_vec()
            .into_iter()
            .map(|e| ShardedSearchResult {
                score: e.score, shard_id: e.shard_id, doc_address: e.doc_address, view: e.view,
            })
            .collect();

        ctx.metric("total_results", results.len() as f64);
        ctx.set_output("results", PortValue::new(results));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// OutputNode — convergence point for single/multi shard results
// ---------------------------------------------------------------------------

pub(crate) struct OutputNode;

impl Node for OutputNode {
    fn node_type(&self) -> &'static str { "output" }
    fn inputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("results", PortType::of::<Vec<ShardedSearchResult>>())]
    }
    fn outputs(&self) -> Vec<PortDef> {
        vec![PortDef::required("results", PortType::of::<Vec<ShardedSearchResult>>())]
    }
    fn execute(&mut self, ctx: &mut NodeContext) -> Result<(), String> {
        if let Some(value) = ctx.take_input("results") {
            ctx.set_output("results", value);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// build_search_dag — factory
// ---------------------------------------------------------------------------

/// What a search DAG needs beyond its shards, its query and its filter.
#[derive(Default, Clone)]
pub(crate) struct DagOpts {
    /// The query already holds every v3 segment's prescan (a batched search
    /// did it shard batch by shard batch): the weight is compiled from that
    /// state and the statistics, without prescanning again.
    pub prescanned: bool,
    /// Federated search: statistics merged across nodes
    /// (`ExportableStats::merge`). They replace the local aggregate, and
    /// their document frequencies override what the local prescan counted,
    /// so every node scores on the same corpus without anything being
    /// copied or mounted.
    pub global_stats: Option<Arc<ExportableStats>>,
    /// One view per shard, taken once at the start of the search (`ShardedHandle::search_views`): the prescan, the
    /// statistics, the weight's cache and the run on every shard read these, so that a search is prepared and run in
    /// the same segments. Required: a DAG without one view per shard is refused.
    pub views: Vec<ld_lucivy::Searcher>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_search_dag(
    shards: &[Arc<LucivyHandle>],
    shard_pool: &luciole::Pool<ShardMsg>,
    pipeline: &Arc<luciole::StreamDag>,
    schema: &Schema,
    query_config: &QueryConfig,
    top_k: usize,
    highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
    filter: ShardFilter,
    opts: DagOpts,
) -> Result<Dag, String> {
    // Build the query once BEFORE the DAG — avoids DFA/regex compilation inside the DAG.
    let query = crate::query::build_query(
        query_config, schema, &shards[0].index, highlight_sink,
    )?;
    build_search_dag_with_query(shards, shard_pool, pipeline, top_k, filter, query, opts)
}

/// The search DAG over a query built by the caller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_search_dag_with_query(
    shards: &[Arc<LucivyHandle>],
    shard_pool: &luciole::Pool<ShardMsg>,
    pipeline: &Arc<luciole::StreamDag>,
    top_k: usize,
    filter: ShardFilter,
    query: Box<dyn ld_lucivy::query::Query>,
    opts: DagOpts,
) -> Result<Dag, String> {
    let prescanned = opts.prescanned;
    let mut dag = Dag::new();
    let num_shards = shards.len();
    if opts.views.len() != num_shards {
        return Err(format!(
            "a search DAG needs one view per shard: {} views for {num_shards} shards",
            opts.views.len()
        ));
    }
    // Shards that will run a search node, each with its filter. With a
    // per-shard filter, shards holding none of the allowed ids stay idle:
    // no bitset scan, no scoring, nothing to merge from them.
    let active: Vec<(usize, Option<Arc<HashSet<u64>>>)> = match &filter {
        ShardFilter::None => (0..num_shards).map(|i| (i, None)).collect(),
        ShardFilter::All(set) => (0..num_shards).map(|i| (i, Some(Arc::clone(set)))).collect(),
        ShardFilter::PerShard(per) => per
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.as_ref().map(|s| (i, Some(Arc::clone(s)))))
            .collect(),
        ShardFilter::Subset(ids) => ids.iter().map(|&i| (i, None)).collect(),
    };
    if active.is_empty() {
        return Err("no shard holds any of the allowed ids".into());
    }
    let is_multi = active.len() > 1;

    let sfx_prescan_params = query.sfx_prescan_params();
    let regex_prescan_params = query.regex_prescan_params();

    let needs_prescan = !sfx_prescan_params.is_empty() || !regex_prescan_params.is_empty();

    // drain → flush
    dag.add_node("drain", DrainNode::new(Arc::clone(pipeline)));
    dag.add_node("flush", FlushNode::new(shards.to_vec(), shard_pool.clone()));
    dag.connect("drain", "done", "flush", "trigger")?;

    // flush → branch: needs prescan?
    dag.add_node("needs_prescan", luciole::BranchNode(move || needs_prescan));
    dag.connect("flush", "done", "needs_prescan", "trigger")?;

    // ── Prescan path ───────────────────────────────────────────────────
    //
    // N>1: prescan_0..N ∥ → merge_prescan → build_weight
    // N=1: prescan_0 ──────────────────────→ build_weight  (no merge)

    // One prescan node per (shard, segment), not per shard. Flat fan-out means the
    // scheduler runs every segment concurrently; grouping by shard would force each
    // shard's segments to be walked sequentially inside an actor handler.
    //
    // A batched search (`prescanned`) runs one DAG per batch of shards: only
    // the batch's shards get prescan nodes, the others were or will be
    // covered by their own batch. The unbatched search keeps every shard.
    let mut prescan_units: Vec<Vec<ld_lucivy::index::SegmentReader>> = Vec::new();
    let prescan_shards: Vec<usize> = if prescanned {
        active.iter().map(|(i, _)| *i).collect()
    } else {
        (0..num_shards).collect()
    };
    for i in prescan_shards {
        // The search's view of the shard, the one the weight is built and run in.
        for seg in opts.views[i].segment_readers() {
            prescan_units.push(vec![seg.clone()]);
        }
    }
    // No segment anywhere (empty index): keep one node so the wiring below holds.
    if prescan_units.is_empty() {
        prescan_units.push(Vec::new());
    }
    let num_prescan = prescan_units.len();

    for (i, segments) in prescan_units.into_iter().enumerate() {
        let node_name = format!("prescan_{i}");
        dag.add_node(&node_name, PrescanShardNode::new(
            segments,
            sfx_prescan_params.clone(),
            regex_prescan_params.clone(),
        ));
        dag.connect("needs_prescan", "then", &node_name, "trigger")?;
    }

    dag.add_node("build_weight", BuildWeightNode::new(opts.views.clone(), query, active.clone())
        .prescanned(prescanned)
        .with_global_stats(opts.global_stats.clone()));
    dag.connect("needs_prescan", "else", "build_weight", "trigger")?;

    if num_prescan > 1 {
        dag.add_node("merge_prescan", MergePrescanNode::new(num_prescan));
        for i in 0..num_prescan {
            dag.connect(
                &format!("prescan_{i}"), "prescan",
                "merge_prescan", &format!("prescan_{i}"),
            )?;
        }
        dag.connect("merge_prescan", "merged", "build_weight", "prescan")?;
    } else {
        dag.connect("prescan_0", "prescan", "build_weight", "prescan")?;
    }

    // ── Search path ────────────────────────────────────────────────────
    //
    // N>1: search_0..N ∥ → merge_results → output
    // N=1: search_0 ─────────────────────→ output  (no merge)

    for (shard_id, f) in &active {
        let mut node = SearchShardNode::new(shard_pool.clone(), *shard_id, top_k, opts.views[*shard_id].clone());
        if let Some(f) = f {
            node = node.with_filter(Arc::clone(f));
        }
        dag.add_node(&format!("search_{shard_id}"), node);
        dag.connect("build_weight", "weight", &format!("search_{shard_id}"), "weight")?;
    }

    dag.add_node("output", OutputNode);

    if is_multi {
        // Merge inputs are numbered by position among the active shards,
        // not by shard id.
        dag.add_node("merge", MergeResultsNode::new(active.len(), top_k));
        for (pos, (shard_id, _)) in active.iter().enumerate() {
            dag.connect(
                &format!("search_{shard_id}"), "hits",
                "merge", &format!("hits_{pos}"),
            )?;
        }
        dag.connect("merge", "results", "output", "results")?;
    } else {
        dag.connect(&format!("search_{}", active[0].0), "hits", "output", "results")?;
    }

    Ok(dag)
}

/// Which shards a search visits, and with which allowed-id filter.
pub(crate) enum ShardFilter {
    /// Every shard, unfiltered.
    None,
    /// Every shard, the same allowed set (the router could not place every id).
    All(Arc<HashSet<u64>>),
    /// One entry per shard: its share of the allowed ids, `None` when it
    /// holds none of them and can stay idle.
    PerShard(Vec<Option<Arc<HashSet<u64>>>>),
    /// Only these shards, unfiltered — one batch of a search that streams
    /// the shards through a memory budget (see `ShardedHandle::search_internal`).
    Subset(Vec<usize>),
}


/// The tokens of each indexed text field over the documents `view` keeps alive (a filtered reader of `seg`),
/// added to `out`. Field norms keep a document's length exact up to 40 tokens and by steps of about an eighth
/// past it, and a step decodes to its lower bound: each length is read as the middle of its step instead,
/// which takes away the bias (a lower bound underestimates by 6 % on average, and not alike for short visible
/// versions and long hidden ones). The segment keeps the exact total of each field: the kept sum is scaled by
/// `exact total / sum of every document's estimate`, so that the subset's count is exact when the view is the
/// whole segment. One pass over the segment's norms, beside the one that built the filter.
fn view_tokens(
    seg: &ld_lucivy::SegmentReader,
    view: &ld_lucivy::SegmentReader,
    out: &mut HashMap<ld_lucivy::schema::Field, u64>,
) -> Result<(), String> {
    let schema = seg.schema();
    let alive = view.alive_bitset();
    for (field, entry) in schema.fields() {
        let ld_lucivy::schema::FieldType::Str(options) = entry.field_type() else { continue };
        if options.get_indexing_options().is_none_or(|o| !o.fieldnorms()) {
            continue;
        }
        let Ok(norms) = seg.get_fieldnorms_reader(field) else { continue };
        let exact = seg.inverted_index(field).map_err(|e| format!("inverted index: {e}"))?.total_num_tokens();
        // The middle of each step, once per norm id.
        let middle: Vec<f64> = (0..=255u16).map(|id| {
            let low = ld_lucivy::fieldnorm::FieldNormReader::id_to_fieldnorm(id as u8) as f64;
            let high = if id < 255 { ld_lucivy::fieldnorm::FieldNormReader::id_to_fieldnorm(id as u8 + 1) as f64 } else { low };
            if high - low <= 1.0 { low } else { (low + high - 1.0) / 2.0 }
        }).collect();
        let (mut every, mut kept) = (0f64, 0f64);
        for doc in 0..seg.max_doc() {
            let n = middle[norms.fieldnorm_id(doc) as usize];
            every += n;
            if alive.is_none_or(|a| a.is_alive(doc)) {
                kept += n;
            }
        }
        let tokens = if every <= 0.0 { 0 } else { (kept * exact as f64 / every).round() as u64 };
        *out.entry(field).or_insert(0) += tokens;
    }
    Ok(())
}
