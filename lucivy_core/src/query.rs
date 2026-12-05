//! Query and schema JSON parsing.
//!
//! Query routing with dual-field layout:
//!
//! - phrase, parse — stemmed field (recall: "run" matches "running")
//! - term, fuzzy, regex — raw field (precision: exact word forms, lowercase only)
//!
//! The user always references the base field name; routing is transparent.

use std::ops::Bound;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use ld_lucivy::query::{
    AllQuery, BooleanQuery, DisjunctionMaxQuery,
    HighlightSink, MoreLikeThisQuery, Occur, Query,
    RangeQuery, RegexQuery, TermQuery,
    ContainsQueryV3, FuzzyQueryV3, RegexQueryV3,
};
use ld_lucivy::schema::OwnedValue;
use ld_lucivy::schema::{Field, FieldType, IndexRecordOption, Schema, Term};
use ld_lucivy::Index;

// ─── Schema Config ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaConfig {
    pub fields: Vec<FieldDef>,
    pub tokenizer: Option<String>,
    /// Number of shards for token-aware sharding. None or 1 = no sharding.
    pub shards: Option<usize>,
    /// Only track tokens with global df below this threshold (default 5000).
    /// Higher = more memory, better routing for mid-frequency tokens.
    pub df_threshold: Option<u32>,
    /// Weight for total balance in hybrid shard routing, 0.0-1.0 (default 0.2).
    /// 0.0 = pure per-token routing, 1.0 = pure round-robin-like balance.
    pub balance_weight: Option<f64>,
    /// SFX is always enabled in v2. This field is ignored but kept for
    /// backwards compatibility with existing JSON configs.
    #[serde(default)]
    pub sfx: Option<bool>,
    /// SFX version: 4 (default since 4.0.0: a dictionary shared by the
    /// segments of each shard — see `shared_dictionary`), 3 (a suffix FST
    /// per segment), or 2 (the pre-3.0 engine).
    #[serde(default)]
    pub sfx_version: Option<u8>,
    /// Store each distinct token text once per shard instead of once per
    /// segment (`sfx_version` 4): the index is about 20 % smaller on disk
    /// and in RAM, at the price of a slightly slower query (×1.2 to ×1.6 at
    /// cold cache on 30 000 kernel files, the fuzzy ones faster) and of a
    /// commit that also writes the shard's new texts. Same answers: counts,
    /// spans and scores are identical either way. **On by default since
    /// 4.0.0**; `false` keeps a suffix FST per segment (indexing ×1.5
    /// faster, an index 23 % bigger).
    #[serde(default)]
    pub shared_dictionary: Option<bool>,
    /// Do not write the three derived sidecars of each segment (`.posmap`,
    /// `.word_pos_map`, `.sibling_v3` — about a third of the index on disk)
    /// and rebuild them in RAM, byte for byte, when the index is opened or
    /// reloaded (segments in parallel, only the new ones). Same answers. The
    /// price: opening reads every segment's postings, and the rebuilt
    /// structures are resident in RAM where a mapped file costs only what a
    /// query touches. Off by default; fixed at creation.
    #[serde(default)]
    pub derived_in_ram: Option<bool>,
    /// `false`: the postings keep each token's documents and frequencies,
    /// not its positions, and the position sidecars are not written — the
    /// kernel index about ×2.6 its text instead of ×6. Every match is then
    /// found as candidate documents and verified on the stored text, so
    /// every text field must be stored. Same answers; spans and matches
    /// across tokens cost a read of the candidates. Default `true`; fixed
    /// at creation; excludes `derived_in_ram` (4.1).
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positions: Option<bool>,
    /// Shard dictionary: a search waits for the background fold of the
    /// last commit's texts (default), so that its cost never depends on
    /// when it runs; `false` searches at once over the pending parts.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictionary_wait: Option<bool>,
    /// **The writer is born at the first write or commit** (lucivy 4.6.1), not at the opening: an index only read
    /// holds no writer, no writer lock, no indexing workers. For a host that keeps many bases open. Default `false`.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lazy_writer: Option<bool>,
    /// **The writer's indexing threads**, declared per index (lucivy 4.6.1). Default: the machine's parallelism (1 on
    /// wasm32). `LUCIVY_WRITER_THREADS`, a diagnostic knob, wins over it.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writer_threads: Option<usize>,
    /// **The writer's memory budget in bytes, in total** (split between its threads), declared per index (lucivy
    /// 4.6.1). Default: 25 MB per thread natively, 15 MB on wasm32. `LUCIVY_WRITER_HEAP` wins over it.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writer_heap: Option<usize>,
    /// **The lookup cache of the shard dictionary** (lucivy 4.6.2): its first size and its ceiling, in slots of
    /// 16 bytes, rounded up to powers of two. It starts at the first size (or twice the texts of a written index)
    /// and doubles as it fills. Defaults 4 096 and 2²² (64 MB); a host holding many bases lowers the ceiling.
    /// Fixed at creation.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookup_cache_min_slots: Option<u32>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookup_cache_max_slots: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FieldDef {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub stored: Option<bool>,
    /// Controls numeric field indexing (default false). Text and string fields
    /// are always indexed: explicit false is ignored and reported by
    /// `crate::handle::schema_warnings` when the schema is built.
    pub indexed: Option<bool>,
    pub fast: Option<bool>,
}

impl SchemaConfig {
    /// The field types `build_schema` accepts.
    pub const FIELD_TYPES: [&'static str; 5] = ["text", "string", "u64", "i64", "f64"];

    /// Reject a config that would build a broken or surprising index, with
    /// messages that say what was expected. Serde already refuses unknown
    /// KEYS (`deny_unknown_fields`: a `"shard"` typo names the valid keys);
    /// this checks what serde cannot: values.
    pub fn validate(&self) -> Result<(), String> {
        if self.fields.is_empty() {
            return Err("schema has no fields — declare at least one, e.g. \
                        {\"fields\":[{\"name\":\"content\",\"type\":\"text\"}]}".into());
        }
        let mut seen = std::collections::HashSet::new();
        for f in &self.fields {
            if f.name == crate::handle::NODE_ID_FIELD {
                return Err(format!(
                    "field name {:?} is reserved (added automatically, u64, stamped by add_document)",
                    f.name));
            }
            if !seen.insert(f.name.as_str()) {
                return Err(format!("duplicate field name {:?}", f.name));
            }
            if !Self::FIELD_TYPES.contains(&f.field_type.as_str()) {
                return Err(format!(
                    "field {:?}: unknown type {:?} — expected one of {:?}",
                    f.name, f.field_type, Self::FIELD_TYPES));
            }
        }
        if self.shards == Some(0) {
            return Err("shards must be >= 1 (omit the key for a single shard)".into());
        }
        if let Some(w) = self.balance_weight {
            if !(0.0..=1.0).contains(&w) {
                return Err(format!("balance_weight must be within 0.0..=1.0, got {w}"));
            }
        }
        if let Some(v) = self.sfx_version {
            if v != 2 && v != 3 && v != 4 {
                return Err(format!("sfx_version must be 2, 3 or 4 (shared shard dictionary), got {v}"));
            }
        }
        match (self.shared_dictionary, self.sfx_version) {
            (Some(true), Some(v)) if v != 4 => {
                return Err(format!("shared_dictionary: true means sfx_version 4, but sfx_version is {v}"));
            }
            (Some(false), Some(4)) => {
                return Err("shared_dictionary: false contradicts sfx_version 4".into());
            }
            _ => {}
        }
        if let (Some(min), Some(max)) = (self.lookup_cache_min_slots, self.lookup_cache_max_slots) {
            if min > max {
                return Err(format!("lookup_cache_min_slots ({min}) is above lookup_cache_max_slots ({max})"));
            }
        }
        if self.positions == Some(false) {
            if self.derived_in_ram == Some(true) {
                return Err("positions: false leaves nothing for derived_in_ram to rebuild: choose one".into());
            }
            if self.effective_sfx_version() < 3 {
                return Err("positions: false needs sfx_version 3 or 4".into());
            }
            if let Some(f) = self.fields.iter().find(|f| f.field_type == "text" && f.stored == Some(false)) {
                return Err(format!(
                    "positions: false verifies every match on the stored text: text field {:?} must be stored",
                    f.name));
            }
        }
        Ok(())
    }

    /// The SFX version this config asks for: `sfx_version` when given,
    /// else 3 under `shared_dictionary: false`, else 4 — the shard
    /// dictionary is the default since 4.0.0 (6 September 2026: −23 % of
    /// index on the kernel, indexing ×1.5, queries ×0.8-1.6, the regex at
    /// 240 ms on the whole kernel judged acceptable). An existing index
    /// keeps the version its `meta.json` says.
    pub fn effective_sfx_version(&self) -> u8 {
        match (self.sfx_version, self.shared_dictionary) {
            (Some(v), _) => v,
            (None, Some(false)) => 3,
            (None, _) => 4,
        }
    }

    /// True when the index keeps one dictionary per shard (`sfx_version` 4).
    pub fn uses_shared_dictionary(&self) -> bool {
        self.effective_sfx_version() == 4
    }

    /// Parse a STORED `_config.json`, surviving keys written by other
    /// versions of this struct: unknown keys are dropped (they were already
    /// accepted when the index was created), then the strict path runs.
    /// For user-provided configs, deserialize normally instead — a typo
    /// must fail loudly, not vanish.
    pub fn from_stored_json(data: &[u8]) -> Result<SchemaConfig, String> {
        let mut v: serde_json::Value = serde_json::from_slice(data)
            .map_err(|e| format!("invalid config JSON: {e}"))?;
        let known = ["fields", "tokenizer", "shards", "df_threshold",
                     "balance_weight", "sfx", "sfx_version", "shared_dictionary", "derived_in_ram",
                     "positions", "dictionary_wait", "lazy_writer", "writer_threads", "writer_heap",
                     "lookup_cache_min_slots", "lookup_cache_max_slots"];
        let known_field = ["name", "type", "stored", "indexed", "fast"];
        if let Some(obj) = v.as_object_mut() {
            obj.retain(|k, _| known.contains(&k.as_str()));
            if let Some(fields) = obj.get_mut("fields").and_then(|f| f.as_array_mut()) {
                for f in fields {
                    if let Some(fo) = f.as_object_mut() {
                        fo.retain(|k, _| known_field.contains(&k.as_str()));
                    }
                }
            }
        }
        serde_json::from_value(v).map_err(|e| format!("invalid config: {e}"))
    }
}


// ─── Query Config ───────────────────────────────────────────────────────────

#[derive(Deserialize, Clone)]
pub struct FilterClause {
    pub field: Option<String>,
    pub op: String, // "eq", "ne", "lt", "lte", "gt", "gte", "in", "between", "not_in", "starts_with", "contains", "must", "should", "must_not"
    pub value: Option<serde_json::Value>,
    /// Fuzzy distance for "contains" op (default 1).
    pub distance: Option<u8>,
    /// Sub-clauses for composite ops (must/should/must_not).
    pub clauses: Option<Vec<FilterClause>>,
}

#[derive(Deserialize, Default, Clone)]
pub struct QueryConfig {
    #[serde(rename = "type")]
    pub query_type: String,
    pub field: Option<String>,
    pub fields: Option<Vec<String>>,
    pub value: Option<String>,
    pub terms: Option<Vec<String>>,
    pub pattern: Option<String>,
    pub distance: Option<u8>,
    /// Fuzzy validation metric: `"levenshtein"` (default, a substring within
    /// `distance` edits) or `"jaro_winkler"` (a substring whose Jaro-Winkler
    /// similarity is at least `min_similarity`; `distance` then only sizes
    /// the candidate set, default 2).
    pub fuzzy_metric: Option<String>,
    /// Jaro-Winkler acceptance threshold, `0.0..=1.0` (default 0.9).
    pub min_similarity: Option<f32>,
    pub strict_separators: Option<bool>,
    pub regex: Option<bool>,
    // Boolean query sub-clauses
    pub must: Option<Vec<QueryConfig>>,
    pub should: Option<Vec<QueryConfig>>,
    pub must_not: Option<Vec<QueryConfig>>,
    // Filter clauses on non-text fields
    pub filters: Option<Vec<FilterClause>>,
    // DisjunctionMax: sub-queries + tie_breaker
    pub queries: Option<Vec<QueryConfig>>,
    pub tie_breaker: Option<f32>,
    // PhrasePrefixQuery: max_expansions for last-term prefix
    pub max_expansions: Option<u32>,
    /// Anchor search to token start (SI=0 only). When true, the query matches
    /// only at the beginning of tokens — equivalent to the old "startsWith" type.
    /// Default: false (substring match anywhere in token).
    pub anchor_start: Option<bool>,
    /// Require the match to cover the entire token(s), not just a prefix.
    /// When true: "rag3" only matches the token "rag3", not "rag3db".
    /// Cross-token aware: "rag3weaver" matches "rag3"+"weaver" if both are
    /// covered entirely. Default: false (prefix match allowed).
    pub exact_match: Option<bool>,
    // MoreLikeThis: tuning parameters
    pub min_doc_frequency: Option<u64>,
    pub max_doc_frequency: Option<u64>,
    pub min_term_frequency: Option<usize>,
    pub max_query_terms: Option<usize>,
    pub min_word_length: Option<usize>,
    pub max_word_length: Option<usize>,
    pub boost_factor: Option<f32>,
    /// The keys of the JSON that this struct does not know (`boost`,
    /// `offset`, `slop`, a typo…). They have no effect on the search; they are
    /// kept so that `query_warnings` can name them instead of letting the
    /// caller believe they were applied (ticket of 7 November 2026).
    /// lucivy 4.4.2, `contains_split` with a distance: how its words share one error budget per document —
    /// `sum` (the boolean sum of 4.4.1, the default), `flat`, `idf`, `window`, `soft` (`ld_lucivy::query::BudgetMode`).
    pub budget: Option<String>,
    #[serde(flatten)]
    pub unknown_keys: std::collections::BTreeMap<String, serde_json::Value>,
    /// Internal: this leaf is already one of the two apostrophe forms of its
    /// value (see `apostrophe_forms`), and is not split again. Never read
    /// from JSON.
    #[serde(skip)]
    #[doc(hidden)]
    pub apostrophe_form: bool,
}

// ─── Field Resolution ───────────────────────────────────────────────────────

/// Resolve a field by name from the query config.
/// If `use_raw` is true and a `._raw` counterpart exists, use that instead.
fn resolve_field(
    config: &QueryConfig,
    schema: &Schema,
) -> Result<Field, String> {
    let name = config
        .field
        .as_deref()
        .ok_or_else(|| if config.fields.is_some() {
            "this query type reads 'field' (singular); 'fields' only applies to \
             'parse' and 'boolean' — wrap per-field queries in boolean.should \
             to search several fields".to_string()
        } else {
            "query requires 'field'".to_string()
        })?;
    schema
        .get_field(name)
        .map_err(|_| format!("unknown field: {name}"))
}

// ─── Split Expansion ────────────────────────────────────────────────────────

/// Returns true if the string contains at least one alphanumeric character.
fn has_alnum(s: &str) -> bool {
    s.chars().any(|c| c.is_alphanumeric())
}

/// Expand a `_split` query into a boolean should of per-word sub-queries.
/// Filters out tokens with no alphanumeric characters (e.g. ":" "—").
/// If only one word remains, returns a single sub-query (no boolean wrapper).
/// Propagates `anchor_start` and `distance` to each sub-query.
fn expand_split(config: &QueryConfig, sub_type: &str) -> QueryConfig {
    let value = config.value.as_deref().unwrap_or("");
    let words: Vec<&str> = value.split_whitespace().filter(|w| has_alnum(w)).collect();

    if words.len() <= 1 {
        return QueryConfig {
            query_type: sub_type.to_string(),
            field: config.field.clone(),
            value: Some(if words.is_empty() { value.to_string() } else { words[0].to_string() }),
            distance: config.distance,
            fuzzy_metric: config.fuzzy_metric.clone(),
            min_similarity: config.min_similarity,
            anchor_start: config.anchor_start,
            ..Default::default()
        };
    }

    let should: Vec<QueryConfig> = words.iter()
        .map(|w| QueryConfig {
            query_type: sub_type.to_string(),
            field: config.field.clone(),
            value: Some(w.to_string()),
            distance: config.distance,
            fuzzy_metric: config.fuzzy_metric.clone(),
            min_similarity: config.min_similarity,
            anchor_start: config.anchor_start,
            ..Default::default()
        })
        .collect();

    QueryConfig {
        query_type: "boolean".into(),
        should: Some(should),
        ..Default::default()
    }
}

/// SFX is always enabled in v2 — no-op kept for call-site clarity.
fn require_sfx(_index: &Index) -> Result<(), String> {
    Ok(())
}

// ─── Query Building ─────────────────────────────────────────────────────────

pub fn build_query(
    config: &QueryConfig,
    schema: &Schema,
    index: &Index,
    highlight_sink: Option<Arc<HighlightSink>>,
) -> Result<Box<dyn Query>, String> {
    let text_query = match config.query_type.as_str() {
        "term" => {
            // Compat: term → contains with anchor_start + exact_match.
            // Cross-token aware: "rag3weaver" matches even if tokenized as "rag3"+"weaver".
            require_sfx(index)?;
            let mut compat = config.clone();
            compat.anchor_start = Some(true);
            compat.exact_match = Some(true);
            build_contains_query(&compat, schema, highlight_sink)
        }
        "fuzzy" => {
            // Compat: fuzzy → contains with distance.
            require_sfx(index)?;
            let mut compat = config.clone();
            if compat.distance.is_none() {
                compat.distance = Some(1);
            }
            build_contains_query(&compat, schema, highlight_sink)
        }
        "phrase" => {
            // Compat: phrase → contains (SFX multi-token handles adjacency,
            // cross-token, and highlights — superset of PhraseQuery).
            require_sfx(index)?;
            build_contains_query(config, schema, highlight_sink)
        }
        "regex" => {
            // Compat: regex → contains with regex=true.
            require_sfx(index)?;
            let mut compat = config.clone();
            compat.regex = Some(true);
            // Use pattern or value as the regex
            if compat.value.is_none() {
                compat.value = compat.pattern.clone();
            }
            build_contains_query(&compat, schema, highlight_sink)
        }
        "contains" | "sfx_contains" => {
            require_sfx(index)?;
            // A `contains` over several `fields`, one error budget per document (the errors of the best field, the
            // BM25 of all): a typo in two fields is not paid twice. At distance 0 the same query is a plain union with
            // summed BM25 — 4.5.0 refused it there, and refused a single field given as `fields` (4.5.1).
            match (&config.fields, config.field.is_none()) {
                (Some(fields), true) if fields.len() == 1 => {
                    let one = QueryConfig { field: Some(fields[0].clone()), fields: None, ..config.clone() };
                    build_contains_query(&one, schema, highlight_sink)
                }
                (Some(fields), true) if fields.len() > 1 => {
                    let per_field = fields.iter()
                        .map(|f| {
                            let one = QueryConfig { field: Some(f.clone()), fields: None, ..config.clone() };
                            build_contains_query(&one, schema, highlight_sink.clone())
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Box::new(ld_lucivy::query::BestFieldQuery::new(per_field)) as Box<dyn Query>)
                }
                _ => build_contains_query(config, schema, highlight_sink),
            }
        }
        "startsWith" => {
            require_sfx(index)?;
            let mut anchored = config.clone();
            anchored.anchor_start = Some(true);
            build_contains_query(&anchored, schema, highlight_sink)
        }
        "contains_split" | "sfx_contains_split" => {
            require_sfx(index)?;
            let expanded = expand_split(config, "contains");
            // lucivy 4.4.2: with a distance and a `budget` other than `sum` (the default, the boolean sum of 4.4.1),
            // the words share one error budget per document (`ErrorBudgetQuery`). `window` gives each word a sink of
            // its own, to know where it was found.
            let distance = config.distance.unwrap_or(0);
            let mode = match config.budget.as_deref() {
                None | Some("sum") => None,
                Some(name) => Some(ld_lucivy::query::BudgetMode::parse(name)
                    .ok_or_else(|| format!("unknown budget '{name}' (sum | flat | idf | window | soft)"))?),
            };
            match (&expanded.should, distance, mode) {
                (Some(words), d, Some(mode)) if d > 0 && words.len() > 1 => {
                    let words = words.iter()
                        .map(|w| {
                            let sink = if mode == ld_lucivy::query::BudgetMode::Window {
                                Some(Arc::new(HighlightSink::new()))
                            } else {
                                highlight_sink.clone()
                            };
                            Ok(ld_lucivy::query::BudgetWord {
                                query: build_query(w, schema, index, sink.clone())?,
                                sink: if mode == ld_lucivy::query::BudgetMode::Window { sink } else { None },
                                len: w.value.as_deref().map(str::len).unwrap_or(0),
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    Ok(Box::new(ld_lucivy::query::ErrorBudgetQuery::new(words, d as u32 + 1, mode)) as Box<dyn Query>)
                }
                _ => build_query(&expanded, schema, index, highlight_sink).map(|q| q as Box<dyn Query>),
            }
        }
        "startsWith_split" => {
            require_sfx(index)?;
            let mut anchored = config.clone();
            anchored.anchor_start = Some(true);
            let expanded = expand_split(&anchored, "contains");
            build_query(&expanded, schema, index, highlight_sink)
                .map(|q| q as Box<dyn Query>)
        }
        "boolean" => build_boolean_query(config, schema, index, highlight_sink),
        "parse" => {
            // Two shapes, picked by the VALUE, one semantics (24 August 2026):
            //
            // - boolean syntax (AND/OR/NOT, quotes, +/-, parentheses) →
            //   lowered to `boolean` over substring `contains`, one leaf per
            //   term and field. It went to the QueryParser until today —
            //   whole terms on the inverted index, no highlights — and before
            //   that the branch was unreachable: the dispatch sent every value
            //   to contains, and plain values did LITERAL substring ("Rust
            //   safety" no longer found "Rust … safety").
            //
            // - plain words → OR of substring `contains`, per word and per
            //   field: the v2 parser's OR-of-terms semantics.
            //
            // Both report highlights. `query_warnings` names the shape.
            require_sfx(index)?;
            let value = config.value.as_deref()
                .ok_or("parse query requires 'value'")?;
            let expanded = if value_has_parser_syntax(value) {
                expand_parse_boolean(config)?
            } else {
                expand_parse_simple(config)
            };
            build_query(&expanded, schema, index, highlight_sink)
        }
        "phrase_prefix" => {
            // Compat: phrase_prefix → contains (SFX multi-token already does
            // prefix match on last token — same as PhrasePrefixQuery but with
            // cross-token awareness and highlights).
            require_sfx(index)?;
            build_contains_query(config, schema, highlight_sink)
        }
        "disjunction_max" => build_disjunction_max_query(config, schema, index, highlight_sink),
        "more_like_this" => build_more_like_this_query(config, schema),
        other => Err(format!("unknown query type: {other}")),
    }?;

    // Wrap with filter clauses if present.
    if let Some(ref filters) = config.filters {
        if !filters.is_empty() {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            clauses.push((Occur::Must, text_query));
            for filter in filters {
                clauses.push((Occur::Must, build_filter_clause(filter, schema)?));
            }
            return Ok(Box::new(BooleanQuery::new(clauses)));
        }
    }

    Ok(text_query)
}

/// Contains query: substring search via suffix FST (.sfx file).
/// Zero stored text reads — direct proof via suffix walk + inverted index.
///
/// In regex mode (`regex: true`), uses RegexContinuationQuery for cross-token regex matching.
/// In fuzzy mode (default), uses SuffixContainsQuery with optional Levenshtein distance.
/// With `anchor_start=true`, restricts to SI=0 matches (token start = startsWith).
/// The apostrophes a text may be written with: the straight one, and the
/// typographic ones (right and left single quotation marks, modifier letter
/// apostrophe).
const APOSTROPHES: [char; 4] = ['\'', '\u{2019}', '\u{2018}', '\u{02BC}'];

/// The two forms of a value with an apostrophe — every apostrophe straight,
/// every apostrophe `’` — or `None` when it has none.
pub(crate) fn apostrophe_forms(value: &str) -> Option<(String, String)> {
    if !value.contains(APOSTROPHES) {
        return None;
    }
    let straight: String = value.chars().map(|c| if APOSTROPHES.contains(&c) { '\'' } else { c }).collect();
    let typographic: String = value.chars().map(|c| if APOSTROPHES.contains(&c) { '\u{2019}' } else { c }).collect();
    Some((straight, typographic))
}

fn build_contains_query(
    config: &QueryConfig,
    schema: &Schema,
    highlight_sink: Option<Arc<HighlightSink>>,
) -> Result<Box<dyn Query>, String> {
    let is_regex = config.regex.unwrap_or(false);
    if is_regex {
        return build_contains_regex(config, schema, highlight_sink);
    }

    // A value with an apostrophe is searched under both of its forms: the
    // straight `'` is a separator, the typographic `’` is content
    // (`is_content_char`), so a text written with one was not found by the
    // other, even at distance 1 — `Vue d'ensemble` against `Vue d’ensemble`
    // (ticket of 7 November 2026). Done at query time, the index is
    // unchanged and indexes written before keep answering.
    if !config.apostrophe_form {
        if let Some((straight, typographic)) = config.value.as_deref().and_then(apostrophe_forms) {
            let leaf = |value: String| QueryConfig {
                value: Some(value),
                apostrophe_form: true,
                ..config.clone()
            };
            let clauses: Vec<(Occur, Box<dyn Query>)> = vec![
                (Occur::Should, build_contains_query(&leaf(straight), schema, highlight_sink.clone())?),
                (Occur::Should, build_contains_query(&leaf(typographic), schema, highlight_sink)?),
            ];
            return Ok(Box::new(BooleanQuery::new(clauses)));
        }
    }

    let field = resolve_field(config, schema)?;
    let value = config.value.as_deref().ok_or("contains query requires 'value'")?;
    let jaro_winkler = match config.fuzzy_metric.as_deref().map(|m| m.to_ascii_lowercase()) {
        None => false,
        Some(m) if m == "levenshtein" => false,
        Some(m) if m == "jaro_winkler" || m == "jaro-winkler" || m == "jw" => true,
        Some(m) => return Err(format!("unknown fuzzy_metric '{m}' (levenshtein | jaro_winkler)")),
    };
    // Jaro-Winkler decides among the pigeonhole's candidates, so it needs a
    // distance to generate them: 2 unless the caller said otherwise.
    let distance = if jaro_winkler {
        config.distance.filter(|&d| d > 0).unwrap_or(2)
    } else {
        config.distance.unwrap_or(0)
    };
    let anchor_start = config.anchor_start.unwrap_or(false);

    // Fuzzy d>=1: FuzzyQueryV3 (trigram pigeonhole, auto-detects SFX3 vs v2).
    if distance > 0 {
        let mut query = FuzzyQueryV3::new(field, value.to_string(), distance)
            .with_strict_separators(config.strict_separators.unwrap_or(false));
        if jaro_winkler {
            let min_similarity = config.min_similarity.unwrap_or(0.9).clamp(0.0, 1.0);
            query = query.with_metric(
                ld_lucivy::suffix_fst::briques::jaro_winkler::FuzzyMetric::JaroWinkler { min_similarity },
            );
        }
        if let Some(sink) = highlight_sink {
            let field_name = config.field.clone().unwrap_or_default();
            query = query.with_highlight_sink(sink, field_name);
        }
        return Ok(Box::new(query));
    }

    // Exact (d=0): ContainsQueryV3 (auto-detects SFX3 vs v2).
    let exact_match = config.exact_match.unwrap_or(false);
    let mut query = ContainsQueryV3::new(field, value.to_string())
        .with_strict_separators(config.strict_separators.unwrap_or(false));
    if anchor_start {
        query = query.with_anchor_start();
    }
    if exact_match {
        query = query.with_exact_match();
    }
    if let Some(sink) = highlight_sink {
        let field_name = config.field.clone().unwrap_or_default();
        query = query.with_highlight_sink(sink, field_name);
    }
    Ok(Box::new(query))
}

/// Contains query in regex mode: cross-token regex via RegexContinuationQuery.
fn build_contains_regex(
    config: &QueryConfig,
    schema: &Schema,
    highlight_sink: Option<Arc<HighlightSink>>,
) -> Result<Box<dyn Query>, String> {
    let field = resolve_field(config, schema)?;
    let pattern = config.value.as_deref().ok_or("contains regex query requires 'value'")?;
    let _distance = config.distance.unwrap_or(0);

    let mut query = RegexQueryV3::new(field, pattern.to_string(), false /* contains */);
    if let Some(sink) = highlight_sink {
        let field_name = config.field.clone().unwrap_or_default();
        query = query.with_highlight_sink(sink, field_name);
    }
    Ok(Box::new(query))
}

// build_starts_with_query removed — startsWith is now handled by
// build_contains_query with anchor_start=true.

/// Escape regex special characters in a string.
fn regex_escape(s: &str) -> String {
    let mut escaped = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.*+?()[]{}|^$".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Regex query: pattern applies to raw field terms (lowercased, not stemmed).
fn build_boolean_query(
    config: &QueryConfig,
    schema: &Schema,
    index: &Index,
    highlight_sink: Option<Arc<HighlightSink>>,
) -> Result<Box<dyn Query>, String> {
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

    if let Some(ref must) = config.must {
        for sub in must {
            clauses.push((Occur::Must, build_query(sub, schema, index, highlight_sink.clone())?));
        }
    }
    if let Some(ref should) = config.should {
        for sub in should {
            clauses.push((Occur::Should, build_query(sub, schema, index, highlight_sink.clone())?));
        }
    }
    if let Some(ref must_not) = config.must_not {
        for sub in must_not {
            clauses.push((Occur::MustNot, build_query(sub, schema, index, None)?));
        }
    }

    if clauses.is_empty() {
        return Err("boolean query has no clauses".to_string());
    }

    Ok(Box::new(BooleanQuery::new(clauses)))
}

/// Disjunction max query: max score among sub-queries, with optional tie_breaker.
/// Useful for multi-field search: best match across fields wins.
fn build_disjunction_max_query(
    config: &QueryConfig,
    schema: &Schema,
    index: &Index,
    highlight_sink: Option<Arc<HighlightSink>>,
) -> Result<Box<dyn Query>, String> {
    let sub_configs = config.queries.as_ref()
        .ok_or("disjunction_max query requires 'queries'")?;

    if sub_configs.is_empty() {
        return Err("disjunction_max query has no sub-queries".into());
    }

    let disjuncts: Vec<Box<dyn Query>> = sub_configs.iter()
        .map(|sub| build_query(sub, schema, index, highlight_sink.clone()))
        .collect::<Result<Vec<_>, _>>()?;

    let tie_breaker = config.tie_breaker.unwrap_or(0.0);
    Ok(Box::new(DisjunctionMaxQuery::with_tie_breaker(disjuncts, tie_breaker)))
}

/// MoreLikeThis query: find documents similar to the given text.
/// Uses value as the reference text, field as the target field.
fn build_more_like_this_query(
    config: &QueryConfig,
    schema: &Schema,
) -> Result<Box<dyn Query>, String> {
    let field = resolve_field(config, schema)?;
    let value = config.value.as_deref()
        .ok_or("more_like_this query requires 'value' (reference text)")?;

    let mut builder = MoreLikeThisQuery::builder();
    if let Some(v) = config.min_doc_frequency { builder = builder.with_min_doc_frequency(v); }
    if let Some(v) = config.max_doc_frequency { builder = builder.with_max_doc_frequency(v); }
    if let Some(v) = config.min_term_frequency { builder = builder.with_min_term_frequency(v); }
    if let Some(v) = config.max_query_terms { builder = builder.with_max_query_terms(v); }
    if let Some(v) = config.min_word_length { builder = builder.with_min_word_length(v); }
    if let Some(v) = config.max_word_length { builder = builder.with_max_word_length(v); }
    if let Some(v) = config.boost_factor { builder = builder.with_boost_factor(v); }

    let doc_fields = vec![(field, vec![OwnedValue::Str(value.to_string())])];
    Ok(Box::new(builder.with_document_fields(doc_fields)))
}

/// Parse query: already uses the field's configured tokenizer (stemmed pipeline).
/// True when `value` uses QueryParser syntax: boolean operators as whole
/// uppercase words, quoted phrases, or +/- prefixes on a word.
pub fn value_has_parser_syntax(value: &str) -> bool {
    if value.contains('"') {
        return true;
    }
    value.split_whitespace().any(|w| {
        matches!(w, "AND" | "OR" | "NOT")
            || (w.len() > 1 && (w.starts_with('+') || w.starts_with('-')))
    })
}

/// `parse` with a plain value: OR of substring `contains`, one per word and
/// per field (`fields` if given, else `field`).
fn expand_parse_simple(config: &QueryConfig) -> QueryConfig {
    let value = config.value.as_deref().unwrap_or("");
    let field_names: Vec<Option<String>> = match &config.fields {
        Some(fs) if !fs.is_empty() => fs.iter().cloned().map(Some).collect(),
        _ => vec![config.field.clone()],
    };
    let words: Vec<&str> = value.split_whitespace().filter(|w| has_alnum(w)).collect();
    let mut should = Vec::new();
    for field in &field_names {
        if words.is_empty() {
            should.push(QueryConfig {
                query_type: "contains".into(),
                field: field.clone(),
                value: Some(value.to_string()),
                ..Default::default()
            });
            continue;
        }
        for w in &words {
            should.push(QueryConfig {
                query_type: "contains".into(),
                field: field.clone(),
                value: Some(w.to_string()),
                ..Default::default()
            });
        }
    }
    if should.len() == 1 {
        return should.pop().unwrap();
    }
    QueryConfig {
        query_type: "boolean".into(),
        should: Some(should),
        ..Default::default()
    }
}

// ─── parse: boolean syntax → composite of contains ─────────────────────────
//
// `AND` / `OR` / `NOT` (whole uppercase words), `+word` (required), `-word`
// (excluded), `"quoted phrase"` (one contains over the whole phrase — SFX
// adjacency), and parentheses standing on their own for grouping. Every
// leaf is a substring `contains` over `fields`, so the boolean branch keeps
// the semantics of the plain branch and reports highlights. The QueryParser
// it replaces matched whole terms on the inverted index and could not.
//
// Precedence: NOT > AND > OR; words side by side are OR (the parser's
// default). A group needs at least one positive clause — `NOT foo` alone
// matches nothing meaningful and is refused rather than silently empty.

#[derive(Debug, Clone, PartialEq)]
enum ParseAst {
    Leaf(String),
    Required(Box<ParseAst>),
    Not(Box<ParseAst>),
    And(Vec<ParseAst>),
    Or(Vec<ParseAst>),
}

#[derive(Debug, Clone, PartialEq)]
enum ParseTok {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Text(String),
}

fn tokenize_parse_syntax(value: &str) -> Vec<ParseTok> {
    let mut out = Vec::new();
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() { i += 1; continue; }
        if c == '"' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j] != '"' { j += 1; }
            let text: String = chars[start..j].iter().collect();
            if !text.trim().is_empty() { out.push(ParseTok::Text(text.trim().to_string())); }
            i = if j < chars.len() { j + 1 } else { j };
            continue;
        }
        // `+word` / `-word` / `+"phrase"`: the sign is its own token only
        // when followed by something; a lone `-` is a word.
        if (c == '+' || c == '-') && i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
            out.push(if c == '+' { ParseTok::Plus } else { ParseTok::Minus });
            i += 1;
            continue;
        }
        // A parenthesis is grouping when it stands alone or opens/closes a
        // word (`(foo`, `foo)`), never inside one (`printf(`, `f(x)`).
        if c == '(' {
            out.push(ParseTok::LParen);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '"' { i += 1; }
        let mut word: String = chars[start..i].iter().collect();
        let mut closers = 0;
        while word.len() > 1 && word.ends_with(')') && !word.contains('(') {
            word.pop();
            closers += 1;
        }
        match word.as_str() {
            "AND" => out.push(ParseTok::And),
            "OR" => out.push(ParseTok::Or),
            "NOT" => out.push(ParseTok::Not),
            _ => out.push(ParseTok::Text(word)),
        }
        for _ in 0..closers { out.push(ParseTok::RParen); }
    }
    out
}

struct ParseCursor<'a> {
    toks: &'a [ParseTok],
    pos: usize,
}

impl<'a> ParseCursor<'a> {
    fn peek(&self) -> Option<&'a ParseTok> { self.toks.get(self.pos) }
    fn bump(&mut self) -> Option<&'a ParseTok> { let t = self.toks.get(self.pos); self.pos += 1; t }

    fn parse_or(&mut self) -> Result<ParseAst, String> {
        let mut items = vec![self.parse_and()?];
        loop {
            match self.peek() {
                Some(ParseTok::Or) => { self.bump(); items.push(self.parse_and()?); }
                Some(ParseTok::RParen) | None => break,
                Some(ParseTok::And) => return Err("dangling AND".into()),
                Some(_) => items.push(self.parse_and()?),
            }
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { ParseAst::Or(items) })
    }

    fn parse_and(&mut self) -> Result<ParseAst, String> {
        let mut items = vec![self.parse_unary()?];
        while let Some(ParseTok::And) = self.peek() {
            self.bump();
            items.push(self.parse_unary()?);
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { ParseAst::And(items) })
    }

    fn parse_unary(&mut self) -> Result<ParseAst, String> {
        match self.peek() {
            Some(ParseTok::Not) | Some(ParseTok::Minus) => {
                self.bump();
                Ok(ParseAst::Not(Box::new(self.parse_unary()?)))
            }
            Some(ParseTok::Plus) => {
                self.bump();
                Ok(ParseAst::Required(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_atom(),
        }
    }

    fn parse_atom(&mut self) -> Result<ParseAst, String> {
        match self.bump() {
            Some(ParseTok::LParen) => {
                let inner = self.parse_or()?;
                match self.peek() {
                    Some(ParseTok::RParen) => { self.bump(); }
                    _ => return Err("unbalanced '(' — a parenthesis inside a word (`f(x`) is literal, one standing alone groups".into()),
                }
                Ok(inner)
            }
            Some(ParseTok::Text(t)) => Ok(ParseAst::Leaf(t.clone())),
            Some(ParseTok::RParen) => Err("unbalanced ')'".into()),
            Some(other) => Err(format!("unexpected {other:?}")),
            None => Err("expected a term".into()),
        }
    }
}

fn parse_boolean_syntax(value: &str) -> Result<ParseAst, String> {
    let toks = tokenize_parse_syntax(value);
    if toks.is_empty() { return Err("parse query has no terms".into()); }
    let mut cur = ParseCursor { toks: &toks, pos: 0 };
    let ast = cur.parse_or()?;
    if cur.pos < toks.len() {
        return Err(format!("unexpected {:?} after the query", toks[cur.pos]));
    }
    Ok(ast)
}

/// `parse` with boolean syntax: the syntax tree lowered to `boolean` /
/// `contains` configs, every leaf spread over `fields`.
fn expand_parse_boolean(config: &QueryConfig) -> Result<QueryConfig, String> {
    let value = config.value.as_deref().unwrap_or("");
    let field_names: Vec<Option<String>> = match &config.fields {
        Some(fs) if !fs.is_empty() => fs.iter().cloned().map(Some).collect(),
        _ => vec![config.field.clone()],
    };
    let ast = parse_boolean_syntax(value).map_err(|e| format!("parse query {value:?}: {e}"))?;
    lower_parse_ast(&ast, &field_names)
}

fn lower_parse_ast(ast: &ParseAst, fields: &[Option<String>]) -> Result<QueryConfig, String> {
    let leaf = |text: &str| -> QueryConfig {
        let mut should: Vec<QueryConfig> = fields.iter().map(|f| QueryConfig {
            query_type: "contains".into(),
            field: f.clone(),
            value: Some(text.to_string()),
            ..Default::default()
        }).collect();
        if should.len() == 1 { should.pop().unwrap() } else {
            QueryConfig { query_type: "boolean".into(), should: Some(should), ..Default::default() }
        }
    };
    // Split a group's members into must / should / must_not.
    let group = |items: &[ParseAst], conjunctive: bool| -> Result<QueryConfig, String> {
        let (mut must, mut should, mut must_not) = (Vec::new(), Vec::new(), Vec::new());
        for it in items {
            match it {
                ParseAst::Not(inner) => must_not.push(lower_parse_ast(inner, fields)?),
                ParseAst::Required(inner) => must.push(lower_parse_ast(inner, fields)?),
                other => if conjunctive {
                    must.push(lower_parse_ast(other, fields)?)
                } else {
                    should.push(lower_parse_ast(other, fields)?)
                },
            }
        }
        if must.is_empty() && should.is_empty() {
            return Err("a group needs at least one positive term (NOT/- alone matches nothing)".into());
        }
        // Lucene rule: once something is required, bare terms only score.
        Ok(QueryConfig {
            query_type: "boolean".into(),
            must: if must.is_empty() { None } else { Some(must) },
            should: if should.is_empty() { None } else { Some(should) },
            must_not: if must_not.is_empty() { None } else { Some(must_not) },
            ..Default::default()
        })
    };
    match ast {
        ParseAst::Leaf(t) => Ok(leaf(t)),
        ParseAst::Required(inner) => lower_parse_ast(inner, fields),
        ParseAst::Not(_) => Err("a query cannot be only a negation".into()),
        ParseAst::And(items) => group(items, true),
        ParseAst::Or(items) => group(items, false),
    }
}

// ─── Filter Clause Building ────────────────────────────────────────────────

/// Helper: extract a JSON value as the appropriate Term for a given field type.
fn json_to_term(field: Field, field_type: &FieldType, value: &serde_json::Value) -> Result<Term, String> {
    match field_type {
        FieldType::U64(_) => {
            let v = value.as_u64().ok_or_else(|| format!("expected u64 value, got {value}"))?;
            Ok(Term::from_field_u64(field, v))
        }
        FieldType::I64(_) => {
            let v = value.as_i64().ok_or_else(|| format!("expected i64 value, got {value}"))?;
            Ok(Term::from_field_i64(field, v))
        }
        FieldType::F64(_) => {
            let v = value.as_f64().ok_or_else(|| format!("expected f64 value, got {value}"))?;
            Ok(Term::from_field_f64(field, v))
        }
        FieldType::Str(_) => {
            let v = value.as_str().ok_or_else(|| format!("expected string value, got {value}"))?;
            Ok(Term::from_field_text(field, v))
        }
        _ => Err("unsupported field type for filter".to_string()),
    }
}

/// A filter clause as a query. The schema resolves the field and its type;
/// nothing here needs the index itself (it used to be threaded through, and
/// only ever passed to this function's own recursive calls).
fn build_filter_clause(
    filter: &FilterClause,
    schema: &Schema,
) -> Result<Box<dyn Query>, String> {
    // Composite ops (must/should/must_not) — no field required.
    match filter.op.as_str() {
        "must" | "should" | "must_not" => {
            let sub_clauses = filter.clauses.as_ref()
                .ok_or_else(|| format!("'{}' filter requires 'clauses'", filter.op))?;
            let occur = match filter.op.as_str() {
                "must" => Occur::Must,
                "should" => Occur::Should,
                "must_not" => Occur::MustNot,
                _ => unreachable!(),
            };
            let clauses: Vec<(Occur, Box<dyn Query>)> = sub_clauses
                .iter()
                .map(|c| Ok((occur, build_filter_clause(c, schema)?)))
                .collect::<Result<Vec<_>, String>>()?;
            if clauses.is_empty() {
                return Err(format!("'{}' filter requires at least one clause", filter.op));
            }
            // MustNot-only BooleanQuery matches nothing — add AllQuery as positive clause.
            if filter.op == "must_not" {
                let mut full_clauses = vec![(Occur::Must, Box::new(AllQuery) as Box<dyn Query>)];
                full_clauses.extend(clauses);
                return Ok(Box::new(BooleanQuery::new(full_clauses)));
            }
            return Ok(Box::new(BooleanQuery::new(clauses)));
        }
        _ => {}
    }

    // Scalar ops — field required.
    let field_name = filter.field.as_deref()
        .ok_or_else(|| format!("'{}' filter requires 'field'", filter.op))?;
    let field = schema
        .get_field(field_name)
        .map_err(|_| format!("unknown filter field: {field_name}"))?;
    let field_type = schema.get_field_entry(field).field_type().clone();

    let value = || filter.value.as_ref()
        .ok_or_else(|| format!("'{}' filter requires 'value'", filter.op));

    match filter.op.as_str() {
        "eq" => {
            let term = json_to_term(field, &field_type, value()?)?;
            Ok(Box::new(TermQuery::new(term, IndexRecordOption::Basic)))
        }
        "ne" => {
            let term = json_to_term(field, &field_type, value()?)?;
            let eq_query = TermQuery::new(term, IndexRecordOption::Basic);
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Must, Box::new(AllQuery) as Box<dyn Query>),
                (Occur::MustNot, Box::new(eq_query) as Box<dyn Query>),
            ])))
        }
        "lt" => {
            let term = json_to_term(field, &field_type, value()?)?;
            Ok(Box::new(RangeQuery::new(Bound::Unbounded, Bound::Excluded(term))))
        }
        "lte" => {
            let term = json_to_term(field, &field_type, value()?)?;
            Ok(Box::new(RangeQuery::new(Bound::Unbounded, Bound::Included(term))))
        }
        "gt" => {
            let term = json_to_term(field, &field_type, value()?)?;
            Ok(Box::new(RangeQuery::new(Bound::Excluded(term), Bound::Unbounded)))
        }
        "gte" => {
            let term = json_to_term(field, &field_type, value()?)?;
            Ok(Box::new(RangeQuery::new(Bound::Included(term), Bound::Unbounded)))
        }
        "in" => {
            let values = value()?.as_array().ok_or("'in' operator requires an array value")?;
            let clauses: Vec<(Occur, Box<dyn Query>)> = values
                .iter()
                .map(|v| {
                    let term = json_to_term(field, &field_type, v)?;
                    Ok((Occur::Should, Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>))
                })
                .collect::<Result<Vec<_>, String>>()?;
            if clauses.is_empty() {
                return Err("'in' filter requires at least one value".to_string());
            }
            Ok(Box::new(BooleanQuery::new(clauses)))
        }
        "between" => {
            let arr = value()?.as_array()
                .ok_or("'between' filter requires a [lo, hi] array value")?;
            if arr.len() != 2 {
                return Err("'between' filter requires exactly [lo, hi]".to_string());
            }
            let lo = json_to_term(field, &field_type, &arr[0])?;
            let hi = json_to_term(field, &field_type, &arr[1])?;
            let range_lo = RangeQuery::new(Bound::Included(lo), Bound::Unbounded);
            let range_hi = RangeQuery::new(Bound::Unbounded, Bound::Included(hi));
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Must, Box::new(range_lo) as Box<dyn Query>),
                (Occur::Must, Box::new(range_hi) as Box<dyn Query>),
            ])))
        }
        "not_in" => {
            let values = value()?.as_array().ok_or("'not_in' operator requires an array value")?;
            let inner_clauses: Vec<(Occur, Box<dyn Query>)> = values
                .iter()
                .map(|v| {
                    let term = json_to_term(field, &field_type, v)?;
                    Ok((Occur::Should, Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn Query>))
                })
                .collect::<Result<Vec<_>, String>>()?;
            if inner_clauses.is_empty() {
                return Err("'not_in' filter requires at least one value".to_string());
            }
            let in_query = BooleanQuery::new(inner_clauses);
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Must, Box::new(AllQuery) as Box<dyn Query>),
                (Occur::MustNot, Box::new(in_query) as Box<dyn Query>),
            ])))
        }
        "starts_with" => {
            let prefix = value()?.as_str()
                .ok_or("'starts_with' filter requires a string value")?;
            let lower = prefix.to_lowercase();
            // Exact match of the prefix itself.
            let exact = TermQuery::new(
                Term::from_field_text(field, &lower),
                IndexRecordOption::Basic,
            );
            // Prefix + at least one more char (.+ avoids the empty-match limitation of .*).
            let escaped = regex_escape(&lower);
            let regex = RegexQuery::from_pattern(&format!("{escaped}.+"), field)
                .map_err(|e| format!("invalid starts_with pattern: {e}"))?;
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Should, Box::new(exact) as Box<dyn Query>),
                (Occur::Should, Box::new(regex) as Box<dyn Query>),
            ])))
        }
        "contains" => {
            let substr = value()?.as_str()
                .ok_or("'contains' filter requires a string value")?;
            let distance = filter.distance.unwrap_or(0);
            let config = QueryConfig {
                query_type: "contains".into(),
                field: Some(field_name.to_string()),
                value: Some(substr.to_string()),
                distance: Some(distance),
                ..Default::default()
            };
            build_contains_query(&config, schema, None)
        }
        other => Err(format!("unknown filter operator: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ld_lucivy::schema::{INDEXED, STORED, STRING};
    use serde_json::json;

    // ─── regex_escape ───────────────────────────────────────────────────

    #[test]
    fn test_regex_escape_plain() {
        assert_eq!(regex_escape("hello"), "hello");
    }

    #[test]
    fn test_regex_escape_special_chars() {
        assert_eq!(regex_escape("a.b*c+d"), r"a\.b\*c\+d");
    }

    #[test]
    fn test_regex_escape_all_special() {
        assert_eq!(
            regex_escape(r"()[]{}|^$.*+?\"),
            r"\(\)\[\]\{\}\|\^\$\.\*\+\?\\"
        );
    }

    #[test]
    fn test_regex_escape_empty() {
        assert_eq!(regex_escape(""), "");
    }

    // ─── json_to_term ───────────────────────────────────────────────────

    fn make_test_schema() -> Schema {
        let mut builder = Schema::builder();
        builder.add_u64_field("count", INDEXED | STORED);
        builder.add_i64_field("offset", INDEXED | STORED);
        builder.add_f64_field("score", INDEXED | STORED);
        builder.add_text_field("name", STRING | STORED);
        builder.build()
    }

    #[test]
    fn test_json_to_term_u64() {
        let schema = make_test_schema();
        let field = schema.get_field("count").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        let term = json_to_term(field, ft, &json!(42)).unwrap();
        assert_eq!(term, Term::from_field_u64(field, 42));
    }

    #[test]
    fn test_json_to_term_i64() {
        let schema = make_test_schema();
        let field = schema.get_field("offset").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        let term = json_to_term(field, ft, &json!(-10)).unwrap();
        assert_eq!(term, Term::from_field_i64(field, -10));
    }

    #[test]
    fn test_json_to_term_f64() {
        let schema = make_test_schema();
        let field = schema.get_field("score").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        let term = json_to_term(field, ft, &json!(3.14)).unwrap();
        assert_eq!(term, Term::from_field_f64(field, 3.14));
    }

    #[test]
    fn test_json_to_term_str() {
        let schema = make_test_schema();
        let field = schema.get_field("name").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        let term = json_to_term(field, ft, &json!("hello")).unwrap();
        assert_eq!(term, Term::from_field_text(field, "hello"));
    }

    #[test]
    fn test_json_to_term_type_mismatch() {
        let schema = make_test_schema();
        let field = schema.get_field("count").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        assert!(json_to_term(field, ft, &json!("not a number")).is_err());
    }

    #[test]
    fn test_json_to_term_i64_from_positive() {
        let schema = make_test_schema();
        let field = schema.get_field("offset").unwrap();
        let ft = schema.get_field_entry(field).field_type();
        let term = json_to_term(field, ft, &json!(100)).unwrap();
        assert_eq!(term, Term::from_field_i64(field, 100));
    }

    // ─── QueryConfig deserialization ─────────────────────────────────────

    #[test]
    fn test_query_config_contains() {
        let json = r#"{"type":"contains","field":"body","value":"programming"}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.query_type, "contains");
        assert_eq!(config.field.as_deref(), Some("body"));
        assert_eq!(config.value.as_deref(), Some("programming"));
        assert_eq!(config.regex, None);
        assert_eq!(config.distance, None);
    }

    #[test]
    fn test_query_config_contains_regex() {
        let json = r#"{"type":"contains","field":"body","value":"program[a-z]+","regex":true}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.query_type, "contains");
        assert_eq!(config.regex, Some(true));
    }

    #[test]
    fn test_query_config_contains_hybrid() {
        let json = r#"{"type":"contains","field":"body","value":"program[a-z]+","regex":true,"distance":1}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.regex, Some(true));
        assert_eq!(config.distance, Some(1));
    }

    #[test]
    fn test_query_config_fuzzy() {
        let json = r#"{"type":"fuzzy","field":"body","value":"programing","distance":2}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.query_type, "fuzzy");
        assert_eq!(config.distance, Some(2));
    }

    #[test]
    fn test_query_config_phrase() {
        let json =
            r#"{"type":"phrase","field":"body","terms":["systems","programming"]}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.query_type, "phrase");
        assert_eq!(
            config.terms.as_ref().unwrap(),
            &["systems", "programming"]
        );
    }

    #[test]
    fn test_query_config_with_filters() {
        let json = r#"{"type":"contains","field":"body","value":"rust","filters":[{"field":"count","op":"gte","value":5}]}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        let filters = config.filters.as_ref().unwrap();
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0].field.as_deref(), Some("count"));
        assert_eq!(filters[0].op, "gte");
    }

    #[test]
    fn test_query_config_boolean() {
        let json = r#"{"type":"boolean","must":[{"type":"term","field":"body","value":"rust"}],"must_not":[{"type":"term","field":"body","value":"python"}]}"#;
        let config: QueryConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.query_type, "boolean");
        assert_eq!(config.must.as_ref().unwrap().len(), 1);
        assert_eq!(config.must_not.as_ref().unwrap().len(), 1);
        assert!(config.should.is_none());
    }

    // ─── build_filter_clause ────────────────────────────────────────────

    fn make_filter(field: &str, op: &str, value: serde_json::Value) -> FilterClause {
        FilterClause {
            field: Some(field.into()),
            op: op.into(),
            value: Some(value),
            distance: None,
            clauses: None,
        }
    }

    fn make_filter_index() -> (Schema, Index) {
        use ld_lucivy::schema::{TextFieldIndexing, TextOptions};

        let mut builder = Schema::builder();
        builder.add_u64_field("count", INDEXED | STORED);
        builder.add_i64_field("offset", INDEXED | STORED);
        builder.add_f64_field("score", INDEXED | STORED);
        builder.add_text_field("name", STRING | STORED);
        // Raw field for "name" (lowercase only, for contains/fuzzy precision)
        let raw_indexing = TextFieldIndexing::default()
            .set_tokenizer("default")
            .set_index_option(ld_lucivy::schema::IndexRecordOption::WithFreqsAndPositionsAndOffsets);
        builder.add_text_field("name._raw", TextOptions::default().set_indexing_options(raw_indexing));

        let schema = builder.build();
        let index = Index::create_in_ram(schema.clone());

        (schema, index)
    }

    fn assert_filter_ok(filter: &FilterClause) {
        let (schema, index) = make_filter_index();
        assert!(build_filter_clause(filter, &schema).is_ok());
    }

    fn assert_filter_err(filter: &FilterClause) {
        let (schema, index) = make_filter_index();
        assert!(build_filter_clause(filter, &schema).is_err());
    }

    #[test]
    fn test_filter_clause_eq() {
        assert_filter_ok(&make_filter("count", "eq", json!(42)));
    }

    #[test]
    fn test_filter_clause_ne() {
        assert_filter_ok(&make_filter("count", "ne", json!(0)));
    }

    #[test]
    fn test_filter_clause_range_ops() {
        for op in &["lt", "lte", "gt", "gte"] {
            assert_filter_ok(&make_filter("offset", op, json!(100)));
        }
    }

    #[test]
    fn test_filter_clause_in() {
        assert_filter_ok(&make_filter("count", "in", json!([1, 2, 3])));
    }

    #[test]
    fn test_filter_clause_in_empty() {
        assert_filter_err(&make_filter("count", "in", json!([])));
    }

    #[test]
    fn test_filter_clause_unknown_op() {
        assert_filter_err(&make_filter("count", "like", json!("foo")));
    }

    #[test]
    fn test_filter_clause_unknown_field() {
        assert_filter_err(&make_filter("nonexistent", "eq", json!(1)));
    }

    #[test]
    fn test_filter_clause_f64() {
        assert_filter_ok(&make_filter("score", "gte", json!(0.5)));
    }

    #[test]
    fn test_filter_clause_string_eq() {
        assert_filter_ok(&make_filter("name", "eq", json!("hello")));
    }

    // ─── New ops ──────────────────────────────────────────────────────

    #[test]
    fn test_filter_clause_between() {
        assert_filter_ok(&make_filter("offset", "between", json!([-10, 100])));
    }

    #[test]
    fn test_filter_clause_between_bad_arity() {
        assert_filter_err(&make_filter("offset", "between", json!([1])));
        assert_filter_err(&make_filter("offset", "between", json!([1, 2, 3])));
    }

    #[test]
    fn test_filter_clause_not_in() {
        assert_filter_ok(&make_filter("count", "not_in", json!([1, 2, 3])));
    }

    #[test]
    fn test_filter_clause_not_in_empty() {
        assert_filter_err(&make_filter("count", "not_in", json!([])));
    }

    #[test]
    fn test_filter_clause_starts_with() {
        let (schema, index) = make_filter_index();
        let filter = make_filter("name", "starts_with", json!("hel"));
        let result = build_filter_clause(&filter, &schema);
        assert!(result.is_ok(), "starts_with failed: {:?}", result.err());
    }

    #[test]
    fn test_filter_clause_contains() {
        assert_filter_ok(&make_filter("name", "contains", json!("ell")));
    }

    #[test]
    fn test_filter_clause_contains_with_fuzzy() {
        let (schema, index) = make_filter_index();
        let filter = FilterClause {
            field: Some("name".into()),
            op: "contains".into(),
            value: Some(json!("helo")),
            distance: Some(2),
            clauses: None,
        };
        assert!(build_filter_clause(&filter, &schema).is_ok());
    }

    // ─── Composite ops ────────────────────────────────────────────────

    #[test]
    fn test_filter_clause_must_composite() {
        let filter = FilterClause {
            field: None,
            op: "must".into(),
            value: None,
            distance: None,
            clauses: Some(vec![
                make_filter("count", "gte", json!(10)),
                make_filter("score", "lte", json!(0.9)),
            ]),
        };
        assert_filter_ok(&filter);
    }

    #[test]
    fn test_filter_clause_should_composite() {
        let filter = FilterClause {
            field: None,
            op: "should".into(),
            value: None,
            distance: None,
            clauses: Some(vec![
                make_filter("name", "eq", json!("alice")),
                make_filter("name", "eq", json!("bob")),
            ]),
        };
        assert_filter_ok(&filter);
    }

    #[test]
    fn test_filter_clause_must_not_composite() {
        let filter = FilterClause {
            field: None,
            op: "must_not".into(),
            value: None,
            distance: None,
            clauses: Some(vec![
                make_filter("count", "eq", json!(0)),
            ]),
        };
        assert_filter_ok(&filter);
    }

    #[test]
    fn test_filter_clause_composite_empty_clauses() {
        let filter = FilterClause {
            field: None,
            op: "must".into(),
            value: None,
            distance: None,
            clauses: Some(vec![]),
        };
        assert_filter_err(&filter);
    }

    #[test]
    fn test_filter_clause_composite_missing_clauses() {
        let filter = FilterClause {
            field: None,
            op: "must".into(),
            value: None,
            distance: None,
            clauses: None,
        };
        assert_filter_err(&filter);
    }
}
