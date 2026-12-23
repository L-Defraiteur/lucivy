//! Queries on an index without positions (`positions: false`, 4.1).
//!
//! Such an index keeps, per token ordinal, the documents it occurs in and how
//! many times (`SFP6`, `WSP6`), and nothing that says where. A query is
//! answered in two steps.
//!
//! 1. **Candidates, from the index.** The FST phase runs as on any index — it
//!    reads no position: the tokens that hold the needle, and the chains of
//!    tokens that spell it across their boundaries (`fst_walk`). A chain's
//!    documents are the intersection, position by position, of the union of
//!    its alternatives' documents; a position given as a prefix
//!    (`Alts::Prefix`) constrains nothing. There is no sibling table to
//!    supplement the walk, so every head the FST knows is walked forward —
//!    the falling walk's and the FST candidates' — which is what the
//!    positional pipeline does when it cannot check a head backwards. A fuzzy
//!    query takes the documents of the same pigeonhole pieces or n-grams as
//!    the positional pipeline (`composite::fuzzy_generator`), a regex those of
//!    its required literals (`regex_verified::plan`), or every document when
//!    it has none. What comes out is a superset of the matching documents.
//! 2. **Matches, from the stored text.** Every candidate's stored values are
//!    searched with the definitions the ground truth uses
//!    (`lucivy_core/tests/test_sfx_v3_ground_truth.rs`): for a literal,
//!    `grep_spans` and `filter_boundaries` — Unicode lowercase, separators
//!    removed on both sides in relaxed mode, overlapping occurrences, a span
//!    from the first matched character to the end of the last, word
//!    boundaries read around it; for a fuzzy query, `fuzzy_spans` or
//!    `jaro_spans` on the same folded text; for a regex, `find_iter` on the
//!    value. The spans are exact — offsets within the value, as the
//!    positional pipeline reports them — a document's frequency is its number
//!    of occurrences, and a fuzzy document's tier is its best occurrence.
//!
//! A candidate whose field has no stored value is an error, never a silent
//! miss: `positions: false` requires stored text fields
//! (`SchemaConfig::validate`).

use std::collections::HashMap;
use std::sync::Arc;

use common::OwnedBytes;

use crate::query::posting_resolver::{DocFilter, PostingResolver};
use crate::schema::Field;
use crate::suffix_fst::briques::composite::{self, FuzzyGenerator};
use crate::suffix_fst::briques::fst_walk::{self, Alts, TokenChainV3};
use crate::suffix_fst::briques::jaro_winkler::{self, FuzzyMetric};
use crate::suffix_fst::briques::regex_verified::RegexPlan;
use crate::suffix_fst::briques::{fuzzy_spans, orchestrator, resolve};
use crate::suffix_fst::file_v3::SfxFileReaderV3;
use crate::suffix_fst::gmap::GmapReader;
use crate::suffix_fst::word_sfxpost::WordSfxPostReader;
use crate::tokenizer::equal_chunk::is_content_char;
use crate::{DocId, SegmentReader};

/// `(documents with their frequency, sorted by document; highlights)` — what
/// a segment's prescan returns.
pub type PrescanOutput = (Vec<(DocId, u32)>, Vec<(DocId, usize, usize)>);

/// A fuzzy prescan's output: `PrescanOutput` plus each document's tier.
pub type FuzzyPrescanOutput = (Vec<(DocId, u32)>, Vec<(DocId, usize, usize)>, Vec<(DocId, f32)>);

/// Occurrences found in one stored value: `(from, to, score)` byte spans of
/// the value; `score` is what a fuzzy tier reads (an edit distance, a
/// similarity), 0 otherwise.
type Found = Vec<(usize, usize, f32)>;

// ─── Entry points ───────────────────────────────────────────────────────────

/// The prescan of a literal query (`contains`, `term`, `startsWith`, phrase)
/// on one segment of an index without positions.
#[allow(clippy::too_many_arguments)]
pub fn contains_prescan(
    seg_reader: &SegmentReader,
    reader: &SfxFileReaderV3,
    resolver: &dyn PostingResolver,
    field: Field,
    query: &str,
    anchor_start: bool,
    exact_match: bool,
    strict_separators: bool,
    want_spans: bool,
) -> crate::Result<PrescanOutput> {
    let Some(q) = orchestrator::effective_query(query, strict_separators) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let strip = !strict_separators;
    let (mut needle, mut scratch) = (Vec::new(), Vec::new());
    fold_into(query, strip, &mut needle, &mut scratch);
    if needle.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let since = std::time::Instant::now();
    let words = WordPostings::load(seg_reader, field);
    let words = words.reader();
    let mut bits = DocBits::new(seg_reader.max_doc());
    add_literal_candidates(&mut bits, reader, resolver, words.as_ref(), &q, anchor_start, strict_separators);
    let candidates = bits.into_sorted();

    let bounded = anchor_start || exact_match;
    let (mut hay, mut back) = (Vec::new(), Vec::new());
    let label = || format!("contains {query:?} strict={strict_separators} anchor={anchor_start} exact={exact_match}");
    // No quick test first, unlike the fuzzy path: nearly every candidate of
    // a literal holds it, and a second fold of each cost 9 to 28 % on the
    // literal rows of the 10 000-file panel (11 September 2026).
    let found = verify_stored(seg_reader, field, &candidates, &label, since, |text, out| {
        fold_into(text, strip, &mut hay, &mut back);
        for_each_occurrence(&hay, &needle, |s| {
            let (from, to) = source_span(&back, s, s + needle.len());
            if !bounded || boundaries_ok(text, from, to, exact_match) {
                out.push((from, to, 0.0));
            }
        });
    })?;
    Ok(flatten(&found, want_spans))
}

/// The prescan of a fuzzy query (Levenshtein or Jaro-Winkler) on one
/// segment of an index without positions. Distance 0 is the literal query,
/// as in the positional pipeline (`orchestrator::fuzzy_v3`).
#[allow(clippy::too_many_arguments)]
pub fn fuzzy_prescan(
    seg_reader: &SegmentReader,
    reader: &SfxFileReaderV3,
    resolver: &dyn PostingResolver,
    field: Field,
    query: &str,
    distance: u8,
    strict_separators: bool,
    metric: FuzzyMetric,
) -> crate::Result<FuzzyPrescanOutput> {
    let empty = || Ok((Vec::new(), Vec::new(), Vec::new()));
    if distance > 3 {
        return empty();
    }
    let Some(q) = orchestrator::effective_query(query, strict_separators) else {
        return empty();
    };
    if distance == 0 {
        // The tiers of a fuzzy query are read off its spans: it keeps them.
        let (doc_tf, highlights) = contains_prescan(
            seg_reader, reader, resolver, field, &q, false, false, strict_separators, true)?;
        let coverage = highlights.iter().map(|&(d, _, _)| (d, 0.0)).collect();
        return Ok((doc_tf, highlights, coverage));
    }

    // The positional pipeline's own candidate generator, decided from the
    // FST alone; a query it cannot cut into n-grams finds nothing there,
    // and finds nothing here.
    let since = std::time::Instant::now();
    let (ngrams, _, _, generator, _) = composite::fuzzy_generator(reader, &q, distance, strict_separators);
    if ngrams.is_empty() {
        return empty();
    }
    let lower = q.to_lowercase();
    // The pieces of a pigeonhole cut, kept to place the windows of the verification (below).
    let piece_ranges: Option<Vec<(usize, usize)>> = match &generator {
        FuzzyGenerator::Pieces(pieces) => Some(pieces.clone()),
        _ => None,
    };
    let literals: Vec<String> = match generator {
        // An occurrence within `d` edits holds one of the `d + 1` pieces intact.
        FuzzyGenerator::Pieces(pieces) => pieces.iter().map(|&(a, b)| lower[a..b].to_string()).collect(),
        // An occurrence holds at least `threshold` of the n-grams, so at
        // least one of any `keep` of them: the rarest, as the positional
        // pipeline takes.
        FuzzyGenerator::Pivot(keep) => {
            let mut ranked: Vec<(usize, &String)> = ngrams.iter()
                .map(|g| (fst_walk::fst_candidates_count_v3(reader, g, false, strict_separators), g))
                .collect();
            ranked.sort();
            ranked.into_iter().take(keep.max(1)).map(|(_, g)| g.clone()).collect()
        }
        // Holding the threshold of the n-grams means holding one of them.
        FuzzyGenerator::AllNgrams => ngrams.clone(),
    };
    let words = WordPostings::load(seg_reader, field);
    let words = words.reader();
    let mut bits = DocBits::new(seg_reader.max_doc());
    for lit in &literals {
        add_literal_candidates(&mut bits, reader, resolver, words.as_ref(), lit, false, strict_separators);
    }
    let candidates = bits.into_sorted();

    let strip = !strict_separators;
    let (mut needle, mut scratch) = (Vec::new(), Vec::new());
    fold_into(&q, strip, &mut needle, &mut scratch);
    let d = distance as usize;
    // **Windows around the pieces** (Levenshtein, pigeonhole cut). An occurrence within `d` edits holds one of
    // the `d + 1` pieces intact, at its offset in the needle give or take `d`; so every end offset of an
    // occurrence lies near an occurrence of a piece in the value, and the edit distance only has to run there.
    // Before, it ran over every candidate's whole value: a long needle is not bit-parallel (`last_row`, over 64
    // bytes), and a short common piece makes a third of the documents candidates — 23 MB and 6.5 s per segment
    // for the 230-byte query of the archivist (ticket of 14 November 2026). The pieces are folded as the needle
    // is; folding goes character by character, so the folded pieces must spell the needle, else the whole value
    // is read as before.
    let windows: Option<Vec<(Vec<u8>, usize)>> = match (&metric, &piece_ranges) {
        (FuzzyMetric::Levenshtein, Some(ranges)) => {
            let mut folded = Vec::new();
            let mut spelled = Vec::new();
            for &(a, b) in ranges {
                let mut piece = Vec::new();
                fold_bytes(&lower[a..b], strip, &mut piece);
                let offset = spelled.len();
                spelled.extend_from_slice(&piece);
                if !piece.is_empty() {
                    folded.push((piece, offset));
                }
            }
            (spelled == needle && !folded.is_empty()).then_some(folded)
        }
        _ => None,
    };
    let (mut quick, mut hay, mut back) = (Vec::new(), Vec::new(), Vec::new());
    let mut spans_found: Vec<(usize, usize, u32)> = Vec::new();
    let label = || format!("fuzzy {q:?} d={distance} {metric:?} pieces={literals:?} windows={}", windows.is_some());
    let found = verify_stored(seg_reader, field, &candidates, &label, since, |text, out| {
        if let Some(pieces) = &windows {
            fold_bytes(text, strip, &mut quick);
            if !pieces.iter().any(|(p, _)| holds(&quick, p)) {
                return;
            }
            fold_into(text, strip, &mut hay, &mut back);
            spans_found.clear();
            for (lo, hi) in piece_windows(&hay, pieces, needle.len(), d) {
                crate::suffix_fst::briques::profile::bump(|c| &c.n_stored_dp_bytes, (hi - lo) as u64);
                for (s, e, dist) in fuzzy_spans::fuzzy_spans_long(&needle, &hay[lo..hi], d) {
                    spans_found.push((lo + s, lo + e, dist));
                }
            }
            for &(s, e, dist) in &spans_found {
                let (from, to) = source_span(&back, s, e);
                out.push((from, to, dist as f32));
            }
            return;
        }
        // Every occurrence (Levenshtein or Jaro-Winkler) is within `d`
        // edits: a value where nothing is — most candidates of a common
        // piece — is dropped after one bit-parallel pass over its bytes.
        fold_bytes(text, strip, &mut quick);
        crate::suffix_fst::briques::profile::bump(|c| &c.n_stored_dp_bytes, quick.len() as u64);
        if !fuzzy_spans::within_distance(&needle, &quick, d) {
            return;
        }
        fold_into(text, strip, &mut hay, &mut back);
        crate::suffix_fst::briques::profile::bump(|c| &c.n_stored_dp_bytes, hay.len() as u64);
        match metric {
            FuzzyMetric::Levenshtein => {
                for (s, e, dist) in fuzzy_spans::fuzzy_spans_long(&needle, &hay, d) {
                    let (from, to) = source_span(&back, s, e);
                    out.push((from, to, dist as f32));
                }
            }
            FuzzyMetric::JaroWinkler { min_similarity } => {
                for (s, e, sim) in jaro_spans_windowed(&needle, &hay, d, min_similarity) {
                    let (from, to) = source_span(&back, s, e);
                    out.push((from, to, sim));
                }
            }
        }
    })?;

    // Tiers, as `composite::verify_candidates` computes them: the smallest
    // verified edit distance, or the best similarity on the miss-count scale.
    let coverage = found.iter().map(|(doc, occ)| {
        let tier = match metric {
            FuzzyMetric::Levenshtein => -occ.iter().map(|o| o.2).fold(f32::INFINITY, f32::min),
            FuzzyMetric::JaroWinkler { .. } => {
                let best = occ.iter().map(|o| o.2).fold(0.0f32, f32::max);
                -((1.0 - best) * 10.0)
            }
        };
        (*doc, tier)
    }).collect();
    let (doc_tf, highlights) = flatten(&found, true);
    Ok((doc_tf, highlights, coverage))
}

/// Whether `hay` holds `needle`: the scan of `for_each_occurrence`, stopped at the first.
fn holds(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || hay.len() < needle.len() {
        return false;
    }
    let last_start = hay.len() - needle.len();
    let mut i = 0;
    while i <= last_start {
        match hay[i..=last_start].iter().position(|&b| b == needle[0]) {
            None => return false,
            Some(p) => {
                let s = i + p;
                if &hay[s..s + needle.len()] == needle {
                    return true;
                }
                i = s + 1;
            }
        }
    }
    false
}

/// The disjoint windows of `hay` where an occurrence of a needle of `m` bytes within `d` edits can end, from
/// the occurrences of its pieces (`(folded piece, offset in the needle)`): an occurrence holding a piece found
/// at `p` starts in `[p - o - d, p - o + d]` and ends at most `m + d` later. Each window starts far enough
/// before (`4d + 2` bytes more) for the semi-global distance of every end offset it holds to be the one the
/// whole value gives, and overlapping windows are merged, so a run of acceptable end offsets is never cut —
/// `fuzzy_spans_long` on the windows finds the occurrences, and the spans, it finds on the whole value.
fn piece_windows(hay: &[u8], pieces: &[(Vec<u8>, usize)], m: usize, d: usize) -> Vec<(usize, usize)> {
    let mut windows: Vec<(usize, usize)> = Vec::new();
    for (piece, offset) in pieces {
        for_each_occurrence(hay, piece, |p| {
            let start = p.saturating_sub(offset + 4 * d + 2);
            let end = (p + (m - offset) + 3 * d + 2).min(hay.len());
            windows.push((start, end));
        });
    }
    windows.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(windows.len());
    for (s, e) in windows {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// The prescan of a regex on one segment of an index without positions:
/// the documents of its required literals (every document when it has
/// none), each value searched by `re` — case-insensitive, as the query and
/// the ground truth build it.
pub fn regex_prescan(
    seg_reader: &SegmentReader,
    reader: &SfxFileReaderV3,
    resolver: &dyn PostingResolver,
    field: Field,
    plan: &RegexPlan,
    re: &regex::Regex,
) -> crate::Result<PrescanOutput> {
    let since = std::time::Instant::now();
    let max_doc = seg_reader.max_doc();
    let candidates: Vec<u32> = if plan.literals.is_empty() {
        (0..max_doc).collect()
    } else {
        let words = WordPostings::load(seg_reader, field);
        let words = words.reader();
        let mut bits = DocBits::new(max_doc);
        for lit in &plan.literals {
            // Strict: the regex reads the raw text, separators included.
            add_literal_candidates(&mut bits, reader, resolver, words.as_ref(), lit, false, true);
        }
        bits.into_sorted()
    };
    let label = || format!("regex {:?} literals={:?}", re.as_str(), plan.literals);
    let found = verify_stored(seg_reader, field, &candidates, &label, since, |text, out| {
        for m in re.find_iter(text) {
            if m.start() == m.end() {
                continue;
            }
            out.push((m.start(), m.end(), 0.0));
        }
    })?;
    Ok(flatten(&found, true))
}

// ─── Candidates ─────────────────────────────────────────────────────────────

/// A segment's `.word_sfxpost` and `.gmap`, held for the readers built on them.
struct WordPostings {
    bytes: Option<OwnedBytes>,
    gmap: Option<OwnedBytes>,
}

impl WordPostings {
    fn load(seg_reader: &SegmentReader, field: Field) -> Self {
        let load = |ext: &str| seg_reader.sfx_index_file(ext, field).and_then(|f| f.read_bytes().ok());
        Self { bytes: load("word_sfxpost"), gmap: load("gmap") }
    }

    /// The word postings reader, asked by global id on a dictionary segment.
    fn reader(&self) -> Option<WordSfxPostReader<'_>> {
        let r = WordSfxPostReader::open(self.bytes.as_ref()?)?;
        Some(match self.gmap.as_ref().and_then(|g| GmapReader::open(g)) {
            Some(g) => r.with_gmap(g),
            None => r,
        })
    }
}

/// A set of a segment's documents, one bit each.
struct DocBits {
    words: Vec<u64>,
    max_doc: u32,
}

impl DocBits {
    fn new(max_doc: u32) -> Self {
        Self { words: vec![0u64; (max_doc as usize).div_ceil(64)], max_doc }
    }

    #[inline]
    fn insert(&mut self, doc: u32) {
        if doc < self.max_doc {
            self.words[doc as usize / 64] |= 1u64 << (doc % 64);
        }
    }

    fn into_sorted(self) -> Vec<u32> {
        let mut out = Vec::new();
        for (i, &w) in self.words.iter().enumerate() {
            let mut w = w;
            while w != 0 {
                let b = w.trailing_zeros();
                out.push(i as u32 * 64 + b);
                w &= w - 1;
            }
        }
        out
    }
}

/// `LUCIVY_CHAIN_PARITY=1`: every query of at most 24 bytes also enumerates its chains as before the incident of
/// 22 December 2026 and checks that `chain_docs_union` gives the very same documents — the proof, over a whole test
/// suite, that the offset-by-offset union loses or adds nothing. Longer queries are skipped: their enumeration is the
/// explosion itself.
fn chain_parity_check(q: &str) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LUCIVY_CHAIN_PARITY").is_ok_and(|v| v == "1")) && q.len() <= 24
}

/// Panics when the chains' documents (`chain_docs`, the enumeration) differ from `union`.
fn assert_same_docs(q: &str, pipeline: &str, chains: &[TokenChainV3], union: &[u32], fetch: &dyn Fn(&[u64]) -> Vec<u32>) {
    let mut lists: HashMap<*const Vec<u64>, Arc<Vec<u32>>> = HashMap::new();
    let mut by_chains: Vec<u32> = chains.iter().flat_map(|c| chain_docs(c, &mut lists, fetch)).collect();
    by_chains.sort_unstable();
    by_chains.dedup();
    if pipeline == "word" {
        // The union follows one branch per word length; the enumeration keeps one group at the longest length (the
        // chain builder's, for the index with positions): the enumeration's documents are a part of the union's.
        let extra: Vec<u32> = by_chains.iter().filter(|d| union.binary_search(d).is_err()).copied().collect();
        assert!(extra.is_empty(), "chain parity (word) on {q:?}: documents of the enumeration outside the union: {extra:?}");
    } else {
        assert_eq!(by_chains, union, "chain parity ({pipeline}) on {q:?}: the enumerated chains against the union");
    }
}

/// The documents of a chain: its explicit positions' document lists, the
/// shortest first, each narrowing the running set by a binary search — a
/// chain's head is usually rare and its later positions common. `lists`
/// memoizes one list per alternatives list (chains built from the same
/// remainder share it: `TokenChainV3::ordinals`).
fn chain_docs(
    chain: &TokenChainV3,
    lists: &mut HashMap<*const Vec<u64>, Arc<Vec<u32>>>,
    fetch: &dyn Fn(&[u64]) -> Vec<u32>,
) -> Vec<u32> {
    let mut mine: Vec<Arc<Vec<u32>>> = Vec::with_capacity(chain.ordinals.len());
    for alts in &chain.ordinals {
        // A prefix position is tested on the text by the positional
        // resolvers; here it constrains nothing (the set stays a superset).
        let Alts::Ids(ids) = alts else { continue };
        let docs = lists.entry(Arc::as_ptr(ids)).or_insert_with(|| Arc::new(fetch(ids))).clone();
        if docs.is_empty() {
            return Vec::new();
        }
        mine.push(docs);
    }
    mine.sort_by_key(|l| l.len());
    let Some(first) = mine.first() else { return Vec::new() };
    let mut acc: Vec<u32> = first.as_ref().clone();
    for l in &mine[1..] {
        acc.retain(|d| l.binary_search(d).is_ok());
        if acc.is_empty() {
            break;
        }
    }
    acc
}

/// Sorted, deduplicated documents of a set of chunk ordinals.
fn chunk_docs(resolver: &dyn PostingResolver, ids: &[u64]) -> Vec<u32> {
    let mut out = Vec::new();
    for &o in ids {
        resolver.for_each_doc(o, &mut |d, _| out.push(d));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Sorted, deduplicated documents of a set of word-stripped ordinals.
fn word_docs(words: &WordSfxPostReader<'_>, ids: &[u64]) -> Vec<u32> {
    let mut out = Vec::new();
    for &o in ids {
        words.for_each_doc(o as u32, |d, _| out.push(d));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Add to `bits` every document that may hold the (effective) query `q`:
/// the documents of the tokens that hold it whole, and of every chain that
/// spells it — chunk chains always, word chains in relaxed mode.
fn add_literal_candidates(
    bits: &mut DocBits,
    reader: &SfxFileReaderV3,
    resolver: &dyn PostingResolver,
    words: Option<&WordSfxPostReader<'_>>,
    q: &str,
    anchor_start: bool,
    strict_separators: bool,
) {
    // Tokens holding the whole query (all partitions the mode reads).
    let singles = fst_walk::fst_candidates_v3(reader, q, anchor_start, strict_separators);
    for c in &singles {
        if c.is_word_stripped() {
            if let Some(w) = words {
                w.for_each_doc(c.raw_ordinal as u32, |d, _| bits.insert(d));
            }
        } else {
            resolver.for_each_doc(c.raw_ordinal, &mut |d, _| bits.insert(d));
        }
    }

    // A prefix position (`Alts::Prefix`) is only built on a shard
    // dictionary; here it simply constrains nothing.
    let prefix_alts = reader.memo().is_some();
    let query_len = q.to_lowercase().len();

    // Chunk chains: every head forward.
    let mut splits = fst_walk::falling_walk_chunks(reader, q);
    let chunk_singles: Vec<_> = singles.iter().filter(|c| !c.is_word_stripped()).cloned().collect();
    splits.extend(fst_walk::splits_from_fst_candidates(&chunk_singles, query_len));
    fst_walk::sort_and_dedup_splits(&mut splits);
    // The documents of every chunk chain, computed offset by offset of the query
    // without enumerating the chains (`fst_walk::chain_docs_union`): their number
    // is exponential in the query's length (incident of 22 December 2026).
    let mut fetch_chunks = |ids: &[u64]| chunk_docs(resolver, ids);
    let chunk_union = fst_walk::chain_docs_union(reader, &splits, q, false, prefix_alts, anchor_start, &mut fetch_chunks);
    if chain_parity_check(q) {
        let mut chains = fst_walk::cross_chunk_chain_from_splits(reader, &splits, q, prefix_alts);
        if anchor_start {
            chains.retain(|c| c.first_sti == 0);
        }
        assert_same_docs(q, "chunk", &chains, &chunk_union, &|ids: &[u64]| chunk_docs(resolver, ids));
    }
    for d in chunk_union {
        bits.insert(d);
    }

    // Word chains (relaxed): separators do not exist, words are spelled
    // across their own boundaries.
    if !strict_separators {
        if let Some(w) = words {
            let mut wsplits = fst_walk::falling_walk_words(reader, q);
            wsplits.extend(
                fst_walk::splits_from_fst_candidates(&singles, query_len)
                    .into_iter()
                    .filter(|s| s.parent.sep_len != 0),
            );
            fst_walk::sort_and_dedup_splits(&mut wsplits);
            let mut fetch_words = |ids: &[u64]| word_docs(w, ids);
            let word_union = fst_walk::chain_docs_union(reader, &wsplits, q, true, prefix_alts, anchor_start, &mut fetch_words);
            if chain_parity_check(q) {
                let mut wchains = fst_walk::cross_word_chain_from_splits(reader, &wsplits, q, prefix_alts);
                if anchor_start {
                    wchains.retain(|c| c.first_sti == 0);
                }
                assert_same_docs(q, "word", &wchains, &word_union, &|ids: &[u64]| word_docs(w, ids));
            }
            for d in word_union {
                bits.insert(d);
            }
        }
    }
}

// ─── Verification on the stored text ────────────────────────────────────────

/// `text` folded as the ground truth folds it: Unicode lowercase, and in
/// relaxed mode (`strip`) without its separators. Each byte of `out`
/// remembers the offset and byte length of the source character it came
/// from (`back`), so that a span is reported on the source even where
/// folding changes a character's length.
pub(crate) fn fold_into(text: &str, strip: bool, out: &mut Vec<u8>, back: &mut Vec<(u32, u8)>) {
    out.clear();
    back.clear();
    for (off, ch) in text.char_indices() {
        if strip && !is_content_char(ch) {
            continue;
        }
        let n = ch.len_utf8() as u8;
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase() as u8);
            back.push((off as u32, n));
            continue;
        }
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            for &b in lc.encode_utf8(&mut buf).as_bytes() {
                out.push(b);
                back.push((off as u32, n));
            }
        }
    }
}

/// `fold_into` without the map back to the source: the folded bytes alone,
/// one pass, the ASCII case without decoding characters.
pub(crate) fn fold_bytes(text: &str, strip: bool, out: &mut Vec<u8>) {
    out.clear();
    if text.is_ascii() {
        if strip {
            out.extend(text.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase()));
        } else {
            out.extend(text.bytes().map(|b| b.to_ascii_lowercase()));
        }
        return;
    }
    for ch in text.chars() {
        if strip && !is_content_char(ch) {
            continue;
        }
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase() as u8);
            continue;
        }
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            out.extend_from_slice(lc.encode_utf8(&mut buf).as_bytes());
        }
    }
}

/// The source span of the folded bytes `[s, e)`: from the start of the
/// character of `s` to the end of the character of `e - 1`.
#[inline]
fn source_span(back: &[(u32, u8)], s: usize, e: usize) -> (usize, usize) {
    let (last, n) = back[e - 1];
    (back[s].0 as usize, last as usize + n as usize)
}

/// Every start offset of `needle` in `hay`, overlapping ones included — the
/// ground truth's `find_all`.
pub(crate) fn for_each_occurrence(hay: &[u8], needle: &[u8], mut f: impl FnMut(usize)) {
    if needle.is_empty() || hay.len() < needle.len() {
        return;
    }
    let first = needle[0];
    let last_start = hay.len() - needle.len();
    let mut i = 0;
    while i <= last_start {
        match hay[i..=last_start].iter().position(|&b| b == first) {
            None => return,
            Some(p) => {
                let s = i + p;
                if &hay[s..s + needle.len()] == needle {
                    f(s);
                }
                i = s + 1;
            }
        }
    }
}

/// Word boundaries of a span in its source value — the ground truth's
/// `filter_boundaries`: it starts a word when the character before it is a
/// separator or the value starts there; for `exact`, it also ends one.
fn boundaries_ok(text: &str, from: usize, to: usize, exact: bool) -> bool {
    let before_ok = from == 0
        || text.get(..from).and_then(|t| t.chars().last()).is_none_or(|c| !is_content_char(c));
    if !exact {
        return before_ok;
    }
    let after_ok = to >= text.len()
        || text.get(to..).and_then(|t| t.chars().next()).is_none_or(|c| !is_content_char(c));
    before_ok && after_ok
}

/// `jaro_winkler::jaro_spans` on a whole value, run only where an
/// occurrence can be. Every occurrence is within `slack` edits of the
/// needle, so it ends at an offset `e` where the best edit distance of the
/// needle against a substring ending there (`fuzzy_spans::last_row`) is at
/// most `slack`, and it is at most `needle chars + slack` characters (four
/// bytes each, at most) long. The windows `[e - reach, e]` around those
/// offsets, merged when they meet, hold every occurrence; two occurrences in
/// different windows cannot overlap, so the groups `jaro_spans` forms — and
/// the one occurrence it keeps per group — are the same as on the whole
/// value. The bit-parallel row costs about ten operations per byte; the
/// similarity is computed on a few short windows instead of everywhere.
pub(crate) fn jaro_spans_windowed(needle: &[u8], hay: &[u8], slack: usize, min_similarity: f32) -> Vec<(usize, usize, f32)> {
    let n = hay.len();
    if needle.is_empty() || n == 0 {
        return Vec::new();
    }
    let last = fuzzy_spans::last_row(needle, hay);
    let needle_chars = std::str::from_utf8(needle).map_or(needle.len(), |s| s.chars().count());
    let reach = (needle_chars + slack) * 4;
    let is_boundary = |i: usize| i == 0 || i >= n || (hay[i] & 0xC0) != 0x80;
    let mut out = Vec::new();
    let flush = |a: usize, b: usize, out: &mut Vec<(usize, usize, f32)>| {
        for (s, t, sim) in jaro_winkler::jaro_spans(needle, &hay[a..b], slack, min_similarity) {
            out.push((a + s, a + t, sim));
        }
    };
    let mut window: Option<(usize, usize)> = None;
    for (e, &dist) in last.iter().enumerate().skip(1) {
        if dist as usize > slack {
            continue;
        }
        let mut start = e.saturating_sub(reach);
        while !is_boundary(start) { start -= 1; }
        let mut end = e;
        while !is_boundary(end) { end += 1; }
        window = match window {
            Some((a, b)) if start <= b => Some((a, b.max(end))),
            Some((a, b)) => { flush(a, b, &mut out); Some((start, end)) }
            None => Some((start, end)),
        };
    }
    if let Some((a, b)) = window {
        flush(a, b, &mut out);
    }
    out
}

/// Hand every candidate's stored values to `matcher`; return, per document
/// with at least one occurrence, its occurrences (duplicates dropped, in
/// order). Stops at the match cap (`resolve::max_matches_per_segment`) as
/// the positional resolvers do, and says so.
fn verify_stored(
    seg_reader: &SegmentReader,
    field: Field,
    candidates: &[u32],
    label: &dyn Fn() -> String,
    candidates_since: std::time::Instant,
    mut matcher: impl FnMut(&str, &mut Found),
) -> crate::Result<Vec<(DocId, Found)>> {
    let candidates_ns = candidates_since.elapsed().as_nanos();
    let t_verify = std::time::Instant::now();
    let mut bytes_read = 0usize;
    let filter = seg_reader.doc_filter();
    let store = seg_reader.get_store_reader(4)
        .map_err(|e| crate::LucivyError::SystemError(format!("positions: false: open the document store: {e}")))?;
    let cap = resolve::max_matches_per_segment();
    let mut total = 0usize;
    let mut out: Vec<(DocId, Found)> = Vec::new();
    let mut found: Found = Vec::new();
    for &doc in candidates {
        if let Some(f) = filter {
            if !f.contains(doc) {
                continue;
            }
        }
        let stored: crate::LucivyDocument = store.get(doc)?;
        let mut has_value = false;
        let mut doc_found: Found = Vec::new();
        for (f, v) in stored.field_values() {
            if f != field {
                continue;
            }
            use crate::schema::document::Value;
            let Some(text) = v.as_value().as_str() else { continue };
            has_value = true;
            bytes_read += text.len();
            found.clear();
            matcher(text, &mut found);
            // Two folded starts can fall in one source character: one span.
            found.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
            doc_found.extend_from_slice(&found);
        }
        if !has_value {
            return Err(crate::LucivyError::SystemError(format!(
                "positions: false: document {doc} is a candidate for field {field:?} but has no stored value \
                 there — an index without positions verifies on the stored text")));
        }
        if !doc_found.is_empty() {
            total += doc_found.len();
            out.push((doc, doc_found));
            if total >= cap {
                resolve::note_truncated(total);
                break;
            }
        }
    }
    if diag_enabled() {
        eprintln!("[stored] {}: {} candidates of {} documents ({:.2} ms), {} matched, {:.2} MB of stored text searched ({:.2} ms)",
            label(), candidates.len(), seg_reader.max_doc(), candidates_ns as f64 / 1e6,
            out.len(), bytes_read as f64 / 1e6, t_verify.elapsed().as_secs_f64() * 1e3);
    }
    Ok(out)
}

/// `V3_DIAG_STORED=1`: one line per segment and query on stderr —
/// candidates, matches, stored text read, the time of each phase.
fn diag_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("V3_DIAG_STORED").is_ok())
}

/// `(doc, tf)` sorted by document and the highlights, from per-document
/// occurrences.
fn flatten(found: &[(DocId, Found)], want_spans: bool) -> PrescanOutput {
    let mut doc_tf = Vec::with_capacity(found.len());
    let mut highlights = Vec::new();
    for (doc, occ) in found {
        doc_tf.push((*doc, occ.len() as u32));
        if !want_spans {
            continue;
        }
        for &(from, to, _) in occ {
            highlights.push((*doc, from, to));
        }
    }
    (doc_tf, highlights)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str, needle: &str, strict: bool, anchor: bool, exact: bool) -> Vec<(usize, usize)> {
        let (mut n, mut nb, mut h, mut hb) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        fold_into(needle, !strict, &mut n, &mut nb);
        fold_into(text, !strict, &mut h, &mut hb);
        let mut out = Vec::new();
        for_each_occurrence(&h, &n, |s| {
            let (from, to) = source_span(&hb, s, s + n.len());
            if !(anchor || exact) || boundaries_ok(text, from, to, exact) {
                out.push((from, to));
            }
        });
        out.dedup();
        out
    }

    #[test]
    fn the_predicate_is_the_ground_truths() {
        // Overlapping occurrences, case folded.
        assert_eq!(spans("aaA", "aa", true, false, false), vec![(0, 2), (1, 3)]);
        // Strict keeps the separator; relaxed drops it on both sides, and
        // the span runs from the first matched char to the end of the last.
        assert_eq!(spans("spin_lock spinlock spin lock", "spin_lock", true, false, false), vec![(0, 9)]);
        assert_eq!(spans("spin_lock spinlock spin lock", "spin_lock", false, false, false),
            vec![(0, 9), (10, 18), (19, 28)]);
        // Folding that changes the length reports source offsets.
        assert_eq!(spans("DÉJÀ vu", "déjà", true, false, false), vec![(0, 6)]);
        // Word start and whole word read the characters around the span.
        assert_eq!(spans("unlock lock clock", "lock", true, true, false), vec![(7, 11)]);
        assert_eq!(spans("mutex mut mutable", "mut", true, true, true), vec![(6, 9)]);
        assert_eq!(spans("lock", "lock", true, true, true), vec![(0, 4)]);
        // A needle that is only separators in relaxed mode folds to nothing.
        let (mut n, mut nb) = (Vec::new(), Vec::new());
        fold_into("_ -", true, &mut n, &mut nb);
        assert!(n.is_empty());
    }

    #[test]
    fn windowed_jaro_finds_what_the_whole_value_finds() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
        for case in 0..1500 {
            let alpha = 2 + (case % 4) as u64;
            let m = 2 + (next() % 8) as usize;
            let n = (next() % 150) as usize;
            let needle: Vec<u8> = (0..m).map(|_| b'a' + (next() % alpha) as u8).collect();
            let hay: Vec<u8> = (0..n).map(|_| b'a' + (next() % alpha) as u8).collect();
            for slack in 1..=2usize {
                for min_sim in [0.7f32, 0.85, 0.9] {
                    assert_eq!(
                        jaro_spans_windowed(&needle, &hay, slack, min_sim),
                        jaro_winkler::jaro_spans(&needle, &hay, slack, min_sim),
                        "needle {:?} hay {:?} slack={slack} min_sim={min_sim}",
                        String::from_utf8_lossy(&needle), String::from_utf8_lossy(&hay));
                }
            }
        }
        // Multi-byte text: the windows stay on character boundaries.
        let text = "schédule déjà schdule ŝchedule sched_clock ".repeat(50);
        let mut hay = Vec::new();
        let mut back = Vec::new();
        fold_into(&text, true, &mut hay, &mut back);
        assert_eq!(jaro_spans_windowed(b"schdule", &hay, 1, 0.9), jaro_winkler::jaro_spans(b"schdule", &hay, 1, 0.9));
    }

    #[test]
    fn the_quick_fold_is_the_folded_text() {
        for text in ["Spin_Lock spinlock", "DÉJÀ vu, İstanbul ß ǅ", "可以理解。mutex_lock", "", "__--"] {
            for strip in [false, true] {
                let (mut a, mut back, mut b) = (Vec::new(), Vec::new(), Vec::new());
                fold_into(text, strip, &mut a, &mut back);
                fold_bytes(text, strip, &mut b);
                assert_eq!(a, b, "{text:?} strip={strip}");
            }
        }
    }

    #[test]
    fn doc_bits_round_trip() {
        let mut b = DocBits::new(200);
        for d in [0u32, 63, 64, 65, 199, 7, 64, 250] {
            b.insert(d);
        }
        assert_eq!(b.into_sorted(), vec![0, 7, 63, 64, 65, 199]);
    }
}
