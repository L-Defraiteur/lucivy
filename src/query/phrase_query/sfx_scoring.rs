//! Shared SFX scoring layer — reusable Weight/Scorer for all v3 query types.
//!
//! `SfxWeight` creates an `SfxScorer` from pre-scanned (doc_tf, highlights) cache.
//! `SfxScorer` iterates documents with BM25 scoring + optional coverage boost.
//!
//! Used by: ContainsQueryV3, FuzzyQueryV3, RegexQueryV3.

use std::collections::HashMap;
use std::sync::Arc;

use crate::docset::{DocSet, TERMINATED};
use crate::fieldnorm::FieldNormReader;
use crate::index::SegmentId;
use crate::query::bm25::Bm25Weight;
use crate::query::phrase_query::scoring_utils::HighlightSink;
use crate::query::{EmptyScorer, Explanation, Scorer, Weight};
use crate::schema::Field;
use crate::{DocId, Score, SegmentReader};

// ─── CachedPrescan ────────────────────────────────────────────────────────

/// Cached prescan result for one segment. Unified format for all query types.
#[derive(Clone, Debug)]
pub struct CachedPrescan {
    /// Per-document term frequency pairs: (doc_id, tf).
    pub doc_tf: Vec<(DocId, u32)>,
    /// Highlight byte offsets: (doc_id, byte_from, byte_to).
    pub highlights: Vec<(DocId, usize, usize)>,
    /// Per-document score tier for fuzzy matches, added to BM25 as
    /// `tier * 1000` by the scorer: `-(miss count)` under Levenshtein,
    /// `-(1 - similarity) * 10` under Jaro-Winkler. Empty for exact queries.
    pub coverage: Vec<(DocId, f32)>,
}

impl CachedPrescan {
    /// Wraps a prescan result; `doc_tf` must be sorted by doc id without duplicates (checked in debug builds).
    pub fn new(doc_tf: Vec<(DocId, u32)>, highlights: Vec<(DocId, usize, usize)>) -> Self {
        // The scorer built on this list is a DocSet: monotonic by contract.
        debug_assert!(
            doc_tf.windows(2).all(|w| w[0].0 < w[1].0),
            "prescan doc_tf must be sorted by doc and free of duplicates"
        );
        Self { doc_tf, highlights, coverage: Vec::new() }
    }

    /// Attaches the fuzzy score tiers the scorer will add to BM25.
    pub fn with_coverage(mut self, coverage: Vec<(DocId, f32)>) -> Self {
        self.coverage = coverage;
        self
    }

    /// A prescan result with no matching documents.
    pub fn empty() -> Self {
        Self { doc_tf: Vec::new(), highlights: Vec::new(), coverage: Vec::new() }
    }
}

/// Count term frequency per document from sorted doc_ids.
pub fn count_tf_sorted(doc_ids: &[DocId]) -> Vec<(DocId, u32)> {
    if doc_ids.is_empty() { return Vec::new(); }
    let mut result = Vec::with_capacity(doc_ids.len() / 2 + 1);
    let mut prev = doc_ids[0];
    let mut count = 1u32;
    for &d in &doc_ids[1..] {
        if d == prev { count += 1; }
        else { result.push((prev, count)); prev = d; count = 1; }
    }
    result.push((prev, count));
    result
}

// ─── SfxWeight ────────────────────────────────────────────────────────────

/// Weight that creates scorers from pre-scanned (doc_tf, highlights) cache.
/// Shared by all v3 query types — no SFX file access in the scorer path.
pub struct SfxWeight {
    pub(crate) raw_field: Field,
    /// Cache key prefix (e.g. "1:mutex_lock" for field 1, query "mutex_lock").
    pub(crate) cache_key: String,
    /// Pre-scanned results keyed by (cache_key, segment_id).
    pub(crate) prescan_cache: HashMap<(String, SegmentId), CachedPrescan>,
    /// Global doc_freq for BM25 IDF (aggregated across all segments/shards).
    pub(crate) global_doc_freq: u64,
    /// Whether BM25 scoring is enabled.
    pub(crate) scoring_enabled: bool,
    /// Global total docs (from EnableScoring, for cross-shard BM25).
    pub(crate) global_num_docs: u64,
    /// Global total tokens for the field (for average fieldnorm).
    pub(crate) global_num_tokens: u64,
    /// Highlight sink for emitting byte offsets.
    pub(crate) highlight_sink: Option<Arc<HighlightSink>>,
    /// Field name for highlight grouping.
    pub(crate) highlight_field_name: String,
}

impl SfxWeight {
    /// Hand the prescan's spans to the sink, one insert per document.
    ///
    /// Only the documents the reader holds alive: a filtered search (and the
    /// highlight repair pass of `ShardedHandle`) narrows the reader's alive
    /// bitset to the allowed ids, and the sink must not see the rest — that
    /// is what keeps the repair pass under the span cap.
    fn emit_highlights(&self, reader: &SegmentReader, highlights: &[(DocId, usize, usize)]) {
        let Some(ref sink) = self.highlight_sink else { return };
        let segment_id = reader.segment_id();
        let alive = reader.alive_bitset();
        let mut i = 0;
        while i < highlights.len() {
            let doc_id = highlights[i].0;
            let mut j = i;
            while j < highlights.len() && highlights[j].0 == doc_id { j += 1; }
            if alive.is_none_or(|a| a.is_alive(doc_id)) {
                let spans: Vec<[usize; 2]> = highlights[i..j].iter().map(|&(_, f, t)| [f, t]).collect();
                sink.insert(segment_id, doc_id, &self.highlight_field_name, spans);
            }
            i = j;
        }
    }

    fn build_scorer(
        &self, reader: &SegmentReader, boost: Score,
        doc_tf: Vec<(DocId, u32)>,
        coverage: &[(DocId, f32)],
    ) -> crate::Result<Box<dyn Scorer>> {
        let fieldnorm_reader = if let Some(fnr) = reader
            .fieldnorms_readers()
            .get_field(self.raw_field)?
        {
            fnr
        } else {
            FieldNormReader::constant(reader.max_doc(), 1)
        };

        let bm25_weight = if self.scoring_enabled {
            let (total_num_docs, total_num_tokens) = if self.global_num_docs > 0 {
                (self.global_num_docs, self.global_num_tokens)
            } else {
                let inverted_index = reader.inverted_index(self.raw_field)?;
                ((reader.max_doc() as u64).max(1), inverted_index.total_num_tokens())
            };
            let average_fieldnorm = total_num_tokens as Score / total_num_docs as Score;
            let doc_freq = if self.global_doc_freq > 0 { self.global_doc_freq } else { doc_tf.len() as u64 };
            Bm25Weight::for_one_term(doc_freq, total_num_docs, average_fieldnorm)
        } else {
            Bm25Weight::for_one_term(0, 1, 1.0)
        };

        let scorer = SfxScorer::new(doc_tf, bm25_weight.boost_by(boost), fieldnorm_reader);
        Ok(Box::new(if coverage.is_empty() {
            scorer
        } else {
            scorer.with_coverage(coverage.to_vec())
        }))
    }
}

impl Weight for SfxWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> crate::Result<Box<dyn Scorer>> {
        let segment_id = reader.segment_id();

        if let Some(cached) = self.prescan_cache.get(&(self.cache_key.clone(), segment_id)) {
            if cached.doc_tf.is_empty() {
                return Ok(Box::new(EmptyScorer));
            }
            self.emit_highlights(reader, &cached.highlights);
            return self.build_scorer(reader, boost, cached.doc_tf.clone(), &cached.coverage);
        }

        // No cache hit — prescan should have populated this.
        if crate::diag::is_verbose() {
            eprintln!("[sfx_weight] cache miss for segment {:?} key {:?} ({} cached)",
                segment_id, self.cache_key, self.prescan_cache.len());
        }
        // A v3 prescan records every segment that has a suffix file for the field, a segment without a hit included.
        // So a weight that was prepared (its cache holds something) and misses a v3 segment was prepared in another
        // view of the index than the one it runs in: a merge or a commit between the two brought a segment its
        // preparation never saw. An empty scorer here dropped that segment's documents without a word (ticket
        // `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`, the section on the preparation): it is an
        // error that says so. A v2 segment without a hit is not recorded by its prescan, and a weight built without
        // any prescan has an empty cache: both still score nothing here, as before.
        let unprepared_v3 = !self.prescan_cache.is_empty()
            && reader
                .sfx_file(self.raw_field)
                .and_then(crate::suffix_fst::section_file::detect_sfx_version_of)
                == Some(3);
        if unprepared_v3 {
            return Err(crate::LucivyError::InternalError(format!(
                "a segment not prepared by this search: segment {segment_id:?} is not among the {} segments its \
                 prescan saw for {:?}; the search was prepared in another view of the index than the one it runs in, \
                 and would have lost this segment's documents without an error",
                self.prescan_cache.len(),
                self.cache_key,
            )));
        }
        Ok(Box::new(EmptyScorer))
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> crate::Result<Explanation> {
        let mut scorer = self.scorer(reader, 1.0)?;
        if scorer.seek(doc) != doc {
            return Err(crate::LucivyError::InvalidArgument(format!(
                "Document {doc} does not match"
            )));
        }
        Ok(Explanation::new("SfxWeight", scorer.score()))
    }
}

// ─── SfxScorer ────────────────────────────────────────────────────────────

/// Scorer that iterates pre-verified doc IDs with BM25 scoring.
/// Reusable by all query types — just needs (doc_id, tf) pairs.
pub struct SfxScorer {
    candidates: Vec<(DocId, u32)>,
    cursor: usize,
    bm25_weight: Bm25Weight,
    fieldnorm_reader: FieldNormReader,
    /// Per-doc coverage boost for fuzzy (matched_trigrams / total_trigrams).
    coverage_boost: HashMap<DocId, f32>,
}

impl SfxScorer {
    /// Builds a scorer over sorted `(doc_id, tf)` candidates with the given BM25 weight and field norms.
    pub fn new(
        candidates: Vec<(DocId, u32)>,
        bm25_weight: Bm25Weight,
        fieldnorm_reader: FieldNormReader,
    ) -> Self {
        Self { candidates, cursor: 0, bm25_weight, fieldnorm_reader, coverage_boost: HashMap::new() }
    }

    /// Attaches per-document fuzzy penalties, added to the BM25 score as `penalty * 1000`.
    pub fn with_coverage(mut self, coverage: Vec<(DocId, f32)>) -> Self {
        self.coverage_boost = coverage.into_iter().collect();
        self
    }
}

impl DocSet for SfxScorer {
    fn advance(&mut self) -> DocId {
        self.cursor += 1;
        self.doc()
    }

    fn doc(&self) -> DocId {
        if self.cursor < self.candidates.len() {
            self.candidates[self.cursor].0
        } else {
            TERMINATED
        }
    }

    fn size_hint(&self) -> u32 {
        self.candidates.len() as u32
    }

    fn seek(&mut self, target: DocId) -> DocId {
        while self.doc() < target {
            if self.advance() == TERMINATED {
                return TERMINATED;
            }
        }
        self.doc()
    }
}

impl Scorer for SfxScorer {
    fn score(&mut self) -> Score {
        if self.cursor >= self.candidates.len() { return 0.0; }
        let (doc, tf) = self.candidates[self.cursor];
        let fieldnorm_id = self.fieldnorm_reader.fieldnorm_id(doc);
        let base_score = self.bm25_weight.score(fieldnorm_id, tf);
        if let Some(&miss_penalty) = self.coverage_boost.get(&doc) {
            miss_penalty * 1000.0 + base_score
        } else {
            base_score
        }
    }
}
