//! BriquesContext — unified access to all index files for query-time briques.
//!
//! Single struct passed to all briques functions instead of 10+ Option params.
//! Adding a new index file = one field here + loading it in one place.
//! Missing required file = panic with clear message (no silent fallback).


use crate::query::posting_resolver::PostingResolver;
use crate::DocId;
use crate::suffix_fst::file_v3::SfxFileReaderV3;
use crate::suffix_fst::posmap::PosMapReader;
use crate::suffix_fst::word_sfxpost::WordSfxPostReader;
use crate::suffix_fst::sibling_table::SiblingTableReader;
use crate::suffix_fst::termtexts_v3::TermTextsReaderV3;
use crate::suffix_fst::word_pos_map::WordPosMapReader;

/// Unified context for all query-time briques.
///
/// All index file access goes through this struct. Functions that need
/// a specific file call `ctx.require_*()` which panics if the file
/// wasn't loaded — this surfaces config errors immediately instead of
/// silently degrading.
pub struct BriquesContext<'a> {
    // ── Required (always present) ────────────────────────────────
    /// The segment's suffix FST (`.sfx`) with its decoded parent entries.
    pub reader: &'a SfxFileReaderV3,
    /// Resolves a token ordinal to its posting list (doc, position).
    pub resolver: &'a dyn PostingResolver,

    // ── Query params ─────────────────────────────────────────────
    /// When set, only matches in these documents are kept.
    pub filter_docs: Option<&'a dyn crate::query::posting_resolver::DocFilter>,

    /// When true, briques dump detailed traces to stderr.
    pub debug: bool,

    /// Trace ID for structured QueryTrace. None = no tracing (zero overhead).
    /// Set via trace::trace_begin() in V3_DIAG mode.
    pub trace_id: Option<u64>,

    // ── Optional index files ─────────────────────────────────────
    // Loaded from segment reader. None = file not present in this segment.
    /// `.posmap`: (doc, position) → token ordinal, the reverse of the posting index.
    pub posmap: Option<PosMapReader<'a>>,
    /// `.word_sfxpost`: postings of the word-stripped partition (0x02).
    pub word_sfxpost: Option<WordSfxPostReader<'a>>,
    /// `.sibling_v3`: for each token ordinal, the ordinals that follow it in the text.
    pub sibling_v3: Option<SiblingTableReader<'a>>,
    /// `.termtexts`: token ordinal → token text, with segment-level word stats.
    pub termtexts: Option<TermTextsReaderV3<'a>>,
    /// Inverse of word_sfxpost: word-stripped ordinal starting at (doc, pos).
    /// None on segments written before the map carried ordinals; the word
    /// pipeline then resolves through posting lists as before.
    pub word_posmap: Option<WordPosMapReader<'a>>,
    /// Dictionary segment: whether THIS segment may hold a word over the
    /// suffix cap, from its `.gmap` (layout 2). The shard's `.termtexts`
    /// answers for the whole shard, and one long word anywhere made every
    /// segment walk the chunk chains. `None` = ask `termtexts`.
    pub segment_long_words: Option<bool>,
}

impl<'a> BriquesContext<'a> {
    /// The pruner of the chunk chains (see `fst_walk::ChainPruner`): on a segment with a posmap, the one the
    /// strict chain resolution reads; `None` without one, where the chains are resolved from the postings.
    pub fn chain_pruner(&self) -> Option<super::fst_walk::ChainPruner<'_>> {
        self.posmap.as_ref().map(|posmap| super::fst_walk::ChainPruner {
            resolver: self.resolver,
            filter_docs: self.filter_docs,
            posmap,
            termtexts: self.termtexts.as_ref(),
        })
    }

    // ── Require methods (panic if missing) ───────────────────────

    /// The posmap reader; panics if `.posmap` was not loaded for this segment.
    pub fn require_posmap(&self) -> &PosMapReader<'a> {
        self.posmap.as_ref().expect("posmap required but not loaded — check index config")
    }

    /// The word-stripped postings reader; panics if `.word_sfxpost` was not loaded.
    pub fn require_word_sfxpost(&self) -> &WordSfxPostReader<'a> {
        self.word_sfxpost.as_ref().expect("word_sfxpost required but not loaded — check index config")
    }

    /// The sibling table reader; panics if `.sibling_v3` was not loaded.
    pub fn require_sibling_v3(&self) -> &SiblingTableReader<'a> {
        self.sibling_v3.as_ref().expect("sibling_v3 required but not loaded — check index config")
    }

    /// The term texts reader; panics if `.termtexts` was not loaded.
    pub fn require_termtexts(&self) -> &TermTextsReaderV3<'a> {
        self.termtexts.as_ref().expect("termtexts required but not loaded — check index config")
    }

    // ── Byte offsets ─────────────────────────────────────────────

    /// Source byte offset of `position` in `doc_id`.
    ///
    /// Two backends, by what the segment carries: a `.posmap` with byte
    /// checkpoints (`PMP4`) derives it from the checkpoint before the
    /// position and the `own_len` (termtexts META) of the positions in
    /// between; an older segment reads it from the chunk posting at that
    /// position, which still carries its span. No brique reads a posting's
    /// `byte_from` directly any more: this is the one place that knows
    /// where the offsets live. `None` past the document, on an empty slot,
    /// or without `.posmap`.
    pub fn byte_at(&self, doc_id: DocId, position: u32) -> Option<u32> {
        let pm = self.posmap.as_ref()?;
        if pm.has_byte_checkpoints() {
            let tt = self.termtexts.as_ref()?;
            return pm.byte_at(doc_id, position, |ord| tt.meta(ord).map(|m| m.own_len));
        }
        let ord = pm.ordinal_at(doc_id, position)?;
        self.resolver.resolve_doc_at(ord as u64, doc_id, position).map(|e| e.byte_from)
    }

    // ── Convenience: check if word pipeline is available ─────────

    /// True if all files needed for the word pipeline (relaxed mode) are loaded:
    /// `.posmap`, `.termtexts` (its META answers "does this chunk hold content?",
    /// which `.bytemap` used to) and a non-empty `.word_sfxpost`.
    ///
    /// Presence is not enough: an empty `.word_sfxpost` (0 ordinals) opens fine and
    /// would make every partition 0x02 resolution silently return nothing. Require
    /// actual content so a degraded index fails visibly instead.
    pub fn has_word_pipeline(&self) -> bool {
        self.posmap.is_some()
            && self.termtexts.is_some()
            && self.word_sfxpost.as_ref().is_some_and(|w| w.num_ordinals() > 0)
    }

    /// True unless `.termtexts` proves every word of this segment fits under
    /// the word suffix cap. When false, the word pipeline alone reaches every
    /// in-word occurrence and the relaxed literal can skip the chunk chains.
    /// Missing file or pre-STATS file → true (pessimistic).
    pub fn may_have_long_words(&self) -> bool {
        match self.segment_long_words {
            Some(v) => v,
            None => self.termtexts.as_ref().is_none_or(|t| t.may_have_long_words()),
        }
    }

    /// True if sibling-based chain building is available.
    pub fn has_sibling_chains(&self) -> bool {
        self.sibling_v3.is_some() && self.termtexts.is_some()
    }

    // ── Trace helpers (no-op when trace_id is None) ──────────────

    /// Push a labelled event with key/value data to the query trace, if tracing is on.
    pub fn trace(&self, label: &str, data: &[(&str, &dyn std::fmt::Display)]) {
        if let Some(tid) = self.trace_id {
            super::trace::trace_event(tid, label, data);
        }
    }

    /// Convenience: trace with a pre-formatted message.
    pub fn trace_msg(&self, msg: &str) {
        if let Some(tid) = self.trace_id {
            super::trace::trace_event(tid, msg, &[]);
        }
    }

    /// Open a nested trace section (increases depth), if tracing is on.
    pub fn trace_enter(&self, label: &str) {
        if let Some(tid) = self.trace_id {
            super::trace::trace_enter(tid, label);
        }
    }

    /// Close the current trace section opened by `trace_enter`, if tracing is on.
    pub fn trace_exit(&self) {
        if let Some(tid) = self.trace_id {
            super::trace::trace_exit(tid);
        }
    }
}
