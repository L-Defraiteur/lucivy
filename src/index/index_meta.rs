use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::SegmentComponent;
use crate::index::SegmentId;
use crate::schema::Schema;
use crate::store::Compressor;
use crate::{Inventory, Opstamp, TrackedObject};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteMeta {
    num_deleted_docs: u32,
    pub opstamp: Opstamp,
}

#[derive(Clone, Default)]
pub(crate) struct SegmentMetaInventory {
    inventory: Inventory<InnerSegmentMeta>,
}

impl SegmentMetaInventory {
    /// Lists all living `SegmentMeta` object at the time of the call.
    pub fn all(&self) -> Vec<SegmentMeta> {
        self.inventory
            .list()
            .into_iter()
            .map(SegmentMeta::from)
            .collect::<Vec<_>>()
    }

    pub fn new_segment_meta(&self, segment_id: SegmentId, max_doc: u32) -> SegmentMeta {
        let inner = InnerSegmentMeta {
            segment_id,
            max_doc,
            sfx_field_ids: vec![],
            include_temp_doc_store: Arc::new(AtomicBool::new(true)),
            deletes: None,
        };
        SegmentMeta::from(self.inventory.track(inner))
    }
}

/// `SegmentMeta` contains simple meta information about a segment.
///
/// For instance the number of docs it contains,
/// how many are deleted, etc.
#[derive(Clone)]
pub struct SegmentMeta {
    tracked: TrackedObject<InnerSegmentMeta>,
}

impl fmt::Debug for SegmentMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        self.tracked.fmt(f)
    }
}

impl serde::Serialize for SegmentMeta {
    fn serialize<S>(
        &self,
        serializer: S,
    ) -> Result<<S as serde::Serializer>::Ok, <S as serde::Serializer>::Error>
    where
        S: serde::Serializer,
    {
        self.tracked.serialize(serializer)
    }
}

impl From<TrackedObject<InnerSegmentMeta>> for SegmentMeta {
    fn from(tracked: TrackedObject<InnerSegmentMeta>) -> SegmentMeta {
        SegmentMeta { tracked }
    }
}

impl SegmentMeta {
    // Creates a new `SegmentMeta` object.

    /// Returns the segment id.
    pub fn id(&self) -> SegmentId {
        self.tracked.segment_id
    }

    /// Removes the Component::TempStore from the alive list and
    /// therefore marks the temp docstore file to be deleted by
    /// the garbage collection.
    pub fn untrack_temp_docstore(&self) {
        self.tracked
            .include_temp_doc_store
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Field IDs that have per-field SFX files.
    pub fn sfx_field_ids(&self) -> &[u32] {
        &self.tracked.sfx_field_ids
    }

    /// Set the SFX field IDs on this segment meta.
    #[must_use]
    pub fn with_sfx_field_ids(self, sfx_field_ids: Vec<u32>) -> SegmentMeta {
        let tracked = self.tracked.map(move |inner| InnerSegmentMeta {
            segment_id: inner.segment_id,
            max_doc: inner.max_doc,
            sfx_field_ids,
            deletes: inner.deletes.clone(),
            include_temp_doc_store: inner.include_temp_doc_store.clone(),
        });
        SegmentMeta { tracked }
    }

    /// Returns the number of deleted documents.
    pub fn num_deleted_docs(&self) -> u32 {
        self.tracked
            .deletes
            .as_ref()
            .map(|delete_meta| delete_meta.num_deleted_docs)
            .unwrap_or(0u32)
    }

    /// Returns the list of files that
    /// are required for the segment meta.
    /// Note: Some of the returned files may not exist depending on the state of the segment.
    ///
    /// This is useful as the way lucivy removes files
    /// is by removing all files that have been created by lucivy
    /// and are not used by any segment anymore.
    pub fn list_files(&self) -> HashSet<PathBuf> {
        self.list_files_for(crate::index::segment_component::ANY_SFX_VERSION, false)
    }

    /// The files of this segment, as written by the `sfx_version` pipeline.
    ///
    /// `ANY_SFX_VERSION` names every registry file — the superset, and what
    /// `list_files` answers. A caller that knows the index's `sfx_version`
    /// should pass it: a v3 segment does not carry `.gapmap`, `.sepmap` or
    /// `.sibling`, and naming them costs an open that always fails, on every
    /// garbage collection pass and every walk of an index's size.
    ///
    /// A segment with no deletes has no `.del` file either: naming
    /// `<segment>.0.del` was the same kind of phantom. `derived_in_ram`
    /// leaves out the three derived sidecars, which such an index never
    /// writes (`IndexSettings::derived_in_ram`).
    pub fn list_files_for(&self, sfx_version: u8, derived_in_ram: bool) -> HashSet<PathBuf> {
        let include_temp = self
            .tracked
            .include_temp_doc_store
            .load(std::sync::atomic::Ordering::Relaxed);
        let has_deletes = self.delete_opstamp().is_some();

        let sfx_fields = &self.tracked.sfx_field_ids;
        SegmentComponent::components_for(sfx_fields, sfx_version, derived_in_ram)
            .into_iter()
            .filter(|comp| include_temp || *comp != SegmentComponent::TempStore)
            .filter(|comp| has_deletes || *comp != SegmentComponent::Delete)
            .map(|component| self.relative_path(component))
            .collect::<HashSet<PathBuf>>()
    }

    /// Returns the relative path of a component of our segment.
    ///
    /// It just joins the segment id with the extension
    /// associated with a segment component.
    pub fn relative_path(&self, component: SegmentComponent) -> PathBuf {
        let mut path = self.id().uuid_string();
        let ext = match &component {
            SegmentComponent::Delete => format!(".{}.del", self.delete_opstamp().unwrap_or(0)),
            SegmentComponent::TempStore => ".store.temp".to_string(),
            other => format!(".{}", other.extension()),
        };
        path.push_str(&ext);
        PathBuf::from(path)
    }

    /// Return the highest doc id + 1
    ///
    /// If there are no deletes, then num_docs = max_docs
    /// and all the doc ids contains in this segment
    /// are exactly (0..max_doc).
    pub fn max_doc(&self) -> u32 {
        self.tracked.max_doc
    }

    /// Return the number of documents in the segment.
    pub fn num_docs(&self) -> u32 {
        self.max_doc() - self.num_deleted_docs()
    }

    /// Returns the `Opstamp` of the last delete operation
    /// taken in account in this segment.
    pub fn delete_opstamp(&self) -> Option<Opstamp> {
        self.tracked
            .deletes
            .as_ref()
            .map(|delete_meta| delete_meta.opstamp)
    }

    /// Returns true iff the segment meta contains
    /// delete information.
    pub fn has_deletes(&self) -> bool {
        self.num_deleted_docs() > 0
    }

    /// Updates the max_doc value from the `SegmentMeta`.
    pub fn with_max_doc(self, max_doc: u32) -> SegmentMeta {
        assert_eq!(self.tracked.max_doc, 0);
        assert!(self.tracked.deletes.is_none());
        let tracked = self.tracked.map(move |inner_meta| InnerSegmentMeta {
            segment_id: inner_meta.segment_id,
            max_doc,
            sfx_field_ids: inner_meta.sfx_field_ids.clone(),
            deletes: None,
            include_temp_doc_store: Arc::new(AtomicBool::new(true)),
        });
        SegmentMeta { tracked }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_delete_meta(self, num_deleted_docs: u32, opstamp: Opstamp) -> SegmentMeta {
        assert!(
            num_deleted_docs <= self.max_doc(),
            "There cannot be more deleted docs than there are docs."
        );
        let delete_meta = DeleteMeta {
            num_deleted_docs,
            opstamp,
        };
        let tracked = self.tracked.map(move |inner_meta| InnerSegmentMeta {
            segment_id: inner_meta.segment_id,
            max_doc: inner_meta.max_doc,
            sfx_field_ids: inner_meta.sfx_field_ids.clone(),
            include_temp_doc_store: Arc::new(AtomicBool::new(true)),
            deletes: Some(delete_meta),
        });
        SegmentMeta { tracked }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InnerSegmentMeta {
    segment_id: SegmentId,
    max_doc: u32,
    pub deletes: Option<DeleteMeta>,
    /// Field IDs that have per-field SFX files (.sfx + .sfxpost).
    /// Used by list_files() to protect these files from garbage collection.
    #[serde(default)]
    pub(crate) sfx_field_ids: Vec<u32>,
    /// If you want to avoid the SegmentComponent::TempStore file to be covered by
    /// garbage collection and deleted, set this to true. This is used during merge.
    #[serde(skip)]
    #[serde(default = "default_temp_store")]
    pub(crate) include_temp_doc_store: Arc<AtomicBool>,
}
fn default_temp_store() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

impl InnerSegmentMeta {
    pub fn track(self, inventory: &SegmentMetaInventory) -> SegmentMeta {
        SegmentMeta {
            tracked: inventory.inventory.track(self),
        }
    }
}

fn return_true() -> bool {
    true
}

fn is_true(val: &bool) -> bool {
    *val
}

/// Search Index Settings.
///
/// Contains settings which are applied on the whole
/// index, like presort documents.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct IndexSettings {
    /// The `Compressor` used to compress the doc store.
    #[serde(default)]
    pub docstore_compression: Compressor,
    /// If set to true, docstore compression will happen on a dedicated thread.
    /// (defaults: true)
    #[doc(hidden)]
    #[serde(default = "return_true")]
    #[serde(skip_serializing_if = "is_true")]
    pub docstore_compress_dedicated_thread: bool,
    #[serde(default = "default_docstore_blocksize")]
    /// The size of each block that will be compressed and written to disk
    pub docstore_blocksize: usize,
    /// Build suffix FST (.sfx + .sfxpost) for contains/startsWith queries.
    /// SFX (suffix FST) is always enabled in v2 — required for contains/startsWith/fuzzy/regex.
    /// Kept as a field for backwards compatibility with serialized IndexSettings, but always true.
    #[serde(default = "return_true")]
    #[serde(skip_serializing_if = "is_true")]
    pub sfx_enabled: bool,
    /// SFX version: 2 (legacy, sibling table + gapmap), 3 (overlap +
    /// word-stripped, the documented engine, a suffix FST per segment) or 4
    /// (the same engine with one dictionary per shard, `suffix_fst::dictionary`;
    /// `shared_dictionary` in the schema config). New segments are built with
    /// this version; existing segments keep theirs and the query layer detects
    /// the version from the file magic.
    ///
    /// New indexes default to 3 (`Default`). A meta.json WITHOUT the field was
    /// written by a version that omitted it for v2, so the serde default stays
    /// 2; the field is now always written so the two never get confused.
    #[serde(default = "sfx_version_when_absent")]
    pub sfx_version: u8,
    /// Do not write the three derived sidecars of a v3 segment — `.posmap`,
    /// `.word_pos_map`, `.sibling_v3`, a third of a kernel index — and
    /// rebuild them in RAM, byte for byte, when a segment reader opens
    /// (`suffix_fst::derived`; the readers open in parallel, and a reload
    /// reuses what it already built). Smaller on disk; in RAM the rebuilt
    /// structures are resident where a mapped file costs only what a query
    /// touches, and opening the index pays the rebuild — never a query. Off
    /// by default; fixed at creation (`derived_in_ram` in the schema config).
    #[serde(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub derived_in_ram: bool,
    /// **The oldest lucivy that may open this index** (20 November 2026, 4.3.13). A version older than this refuses
    /// to open it and says which version it needs, before any writer or garbage collection: a newer index may keep
    /// files (the tagged generations of 4.4) that an older collector would take for garbage. Absent on every index
    /// written before 4.4.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_lucivy: Option<String>,
    /// Postings without positions (`positions: false` in the schema config,
    /// 4.1): `.sfxpost` and `.word_sfxpost` keep each ordinal's documents
    /// and term frequencies only (`SFP6`, `WSP6`), and `.posmap`,
    /// `.word_pos_map`, `.sibling_v3` are not written. A query takes its
    /// candidate documents from the index and verifies them on the stored
    /// text (`docs/08-09-2026/01-chantier-positions-optionnelles.md`).
    /// Fixed at creation; excludes `derived_in_ram`, which would have
    /// nothing to rebuild from.
    #[serde(default = "return_true")]
    #[serde(skip_serializing_if = "is_true")]
    pub positions: bool,
    /// On a shard-dictionary index, a search waits for the background fold
    /// of the last commit's texts before it runs (`Index::wait_dictionary_fold`),
    /// so that it never walks the pending pairs on top of the generations —
    /// a query always costs what the settled dictionary costs. `false` lets
    /// a search run at once over more parts (`dictionary_wait` in the schema
    /// config; `LUCIVY_DICT_WAIT=0` overrides for a measurement).
    #[serde(default = "return_true")]
    #[serde(skip_serializing_if = "is_true")]
    pub dictionary_wait: bool,
    /// Shard dictionary: the first size of the lookup cache, in slots of 16 bytes (`LookupCacheBounds`, lucivy
    /// 4.6.2). Default 4 096; a written index starts at twice its texts.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookup_cache_min_slots: Option<u32>,
    /// Shard dictionary: the ceiling of the lookup cache, in slots of 16 bytes (lucivy 4.6.2). Default 2²²
    /// (64 MB), 2¹⁸ on wasm32. A host holding many bases bounds each one's here.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookup_cache_max_slots: Option<u32>,
}

/// Version of an index whose meta.json predates the field: those were v2.
fn sfx_version_when_absent() -> u8 { 2 }

fn is_false(val: &bool) -> bool { !*val }

impl IndexSettings {
    /// Whether this index's segments leave out the three derived sidecars
    /// (`.posmap`, `.word_pos_map`, `.sibling_v3`): rebuilt in RAM at open
    /// (`derived_in_ram`), or with no use at all (`positions: false`). What
    /// every file list and every writer asks — a file never written must
    /// never be named.
    pub fn skips_derived_files(&self) -> bool {
        self.derived_in_ram || !self.positions
    }
}

/// Must be a function to be compatible with serde defaults
fn default_docstore_blocksize() -> usize {
    16_384
}

impl Default for IndexSettings {
    fn default() -> Self {
        Self {
            docstore_compression: Compressor::default(),
            docstore_blocksize: default_docstore_blocksize(),
            // On WASM, thread::spawn for the docstore compressor risks deadlock:
            // the emscripten pthread pool is limited, and a sync_channel(3) blocks
            // the actor handler when the compression thread can't be scheduled.
            // Inline compression is safer and fast enough for WASM workloads.
            #[cfg(target_arch = "wasm32")]
            docstore_compress_dedicated_thread: false,
            #[cfg(not(target_arch = "wasm32"))]
            docstore_compress_dedicated_thread: true,
            sfx_enabled: true,
            sfx_version: 3,
            derived_in_ram: false,
            positions: true,
            dictionary_wait: true,
            lookup_cache_min_slots: None,
            lookup_cache_max_slots: None,
            min_lucivy: None,
        }
    }
}

/// The order to sort by
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum Order {
    /// Ascending Order
    Asc,
    /// Descending Order
    Desc,
}

impl Order {
    /// return if the Order is ascending
    pub fn is_asc(&self) -> bool {
        self == &Order::Asc
    }
    /// return if the Order is descending
    pub fn is_desc(&self) -> bool {
        self == &Order::Desc
    }
}

/// The shard dictionary of an index whose `sfx_version` is 4
/// (`suffix_fst::dictionary`): which generation is live, the next global
/// id to mint, and the fields that have one. Absent on every other index.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SfxDictionaryMeta {
    /// The live generations, ascending (`dict-<g>.<field>.*`): each holds
    /// the ids minted by one span of commits, a compaction replaces several
    /// by one.
    #[serde(default)]
    pub generations: Vec<u64>,
    /// Number the next generation written will bear.
    #[serde(default)]
    pub next_generation: u64,
    /// First global id not yet minted, per field: ids are dense per field,
    /// since `.termtexts` is indexed by id and a hole costs its entry.
    #[serde(default)]
    pub next_ids: std::collections::BTreeMap<u32, u64>,
    /// Fields with a dictionary.
    pub field_ids: Vec<u32>,
    /// Segments whose own dictionary pair (`<uuid>.<field>.minted.sfx` and
    /// `.minted.termtexts` — `.newsfx` / `.newtexts` before 4.3 —: the FST
    /// and texts of the ids they minted, built on their
    /// build thread) is a live part of the dictionary, not yet folded into a
    /// generation. A commit names its new segments here and returns; a
    /// background fold merges them into the next generation and the next
    /// commit names that instead (`indexer::dictionary_commit`). Empty on an
    /// index whose folds are all done — and on every meta written before
    /// 6 September 2026.
    #[serde(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_segments: Vec<String>,
    /// **The reprieve generation** (19 November 2026): the texts the last dead-text compaction found cited by
    /// no committed segment, kept and read for one more cycle. The next compaction keeps those a `.gmap` cites
    /// again (a segment it did not see: the lost words of rag3weaver's code base) and lets the others go. A
    /// generation no longer in `generations` (merged by a fold) is no reprieve any more.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reprieve_generation: Option<u64>,
}

impl SfxDictionaryMeta {
    /// The files of every live generation and pending pair, relative to the
    /// index directory.
    pub fn files(&self) -> Vec<PathBuf> {
        self.generations.iter().flat_map(|&g| self.files_of(g))
            .chain(self.pending_segments.iter().flat_map(|u| self.pair_files(u)))
            .collect()
    }

    /// The dictionary pair of one pending segment, per field.
    pub fn pair_files(&self, segment_uuid: &str) -> Vec<PathBuf> {
        // Both names: the inventory keeps whichever exists.
        self.field_ids.iter().flat_map(|&f| {
            crate::suffix_fst::dictionary::pair_file_names(segment_uuid, f).into_iter().flat_map(|(a, b)| [a, b])
        }).collect()
    }

    /// The files of one generation.
    pub fn files_of(&self, generation: u64) -> Vec<PathBuf> {
        use crate::suffix_fst::dictionary::{dictionary_file_name, GENERATION_EXTENSIONS};
        self.field_ids.iter().flat_map(|&f| {
            GENERATION_EXTENSIONS.into_iter().map(move |ext| PathBuf::from(dictionary_file_name(generation, f, ext)))
        }).collect()
    }
}

/// **The file that marks a tagged index** (lucivy 4.4): `{"kept": [g…], "current": g}` in a shard's directory, the
/// generations kept on disk as `meta.<g>.json`. Its presence makes every `meta.json` carry `min_lucivy`, so that an
/// older lucivy refuses the index instead of collecting the kept generations as garbage.
pub const TAGGED_GENERATIONS_FILE: &str = "generations.json";

/// The kept tagged generations of a directory (`TAGGED_GENERATIONS_FILE`), empty on an untagged one.
pub fn kept_tagged_generations(directory: &dyn crate::Directory) -> Vec<u64> {
    directory
        .atomic_read(std::path::Path::new(TAGGED_GENERATIONS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["kept"].as_array().map(|a| a.iter().filter_map(|g| g.as_u64()).collect()))
        .unwrap_or_default()
}

/// **The first lucivy that reads a tagged shard by its floor** (4.6.0): a shard that took no change in a tagged commit
/// writes no meta of that generation. A tagged `meta.json` says at least this version in `min_lucivy`.
pub const TAGGED_FLOORS_SINCE: &str = "4.6.0";

/// **The oldest lucivy that reads every file this version writes** (23 December 2026): the mark of a durable tagged
/// index, never the version that wrote it — an index created by 4.7.1 said 4.7.1, and 4.7.0 refused it; 4.6.3 reads,
/// completes, reverts and reopens an index the 4.7 line completed. Raised by any change of the written form (a file,
/// a field of a meta, an encoding), and never below `TAGGED_FLOORS_SINCE`.
pub const WRITTEN_FORM_SINCE: &str = "4.6.3";

/// **The oldest lucivy that may open an index between a `commit_visible` and its next durable point**: 4.7.0, the
/// first that knows the files not synced yet (`_unsynced`) and syncs them before building on them. A meta written in
/// that interval says it; the next durable point lowers it to `WRITTEN_FORM_SINCE`.
pub const DEFERRED_FORM_SINCE: &str = "4.7.0";

/// **The `min_lucivy` a tagged meta is written with**, from the one it says; `None` keeps it. The floor of the form
/// being written — `DEFERRED_FORM_SINCE` while syncs are deferred, `WRITTEN_FORM_SINCE` otherwise — when it says none,
/// an older one, or one that a version no newer than this one set (4.6.0 to 4.7.1 marked a new tagged index with their
/// own version); a newer version's mark is kept, its index is refused anyway.
pub fn tagged_mark(current: Option<&str>) -> Option<String> {
    let parse = |v: &str| -> Vec<u64> {
        v.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()
    };
    let floor =
        if crate::directory::deferred_sync::any_deferring() { DEFERRED_FORM_SINCE } else { WRITTEN_FORM_SINCE };
    match current.map(parse) {
        Some(v) if v == parse(floor) => None,
        Some(v) if v > parse(env!("CARGO_PKG_VERSION")) => None,
        _ => Some(floor.to_string()),
    }
}

/// The meta file of a kept tagged generation.
pub fn tagged_meta_path(g: u64) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("meta.{g}.json"))
}

/// Meta information about the `Index`.
///
/// This object is serialized on disk in the `meta.json` file.
/// It keeps information about
/// * the searchable segments,
/// * the index `docstamp`
/// * the schema
#[derive(Clone, Serialize)]
pub struct IndexMeta {
    /// `IndexSettings` to configure index options.
    #[serde(default)]
    pub index_settings: IndexSettings,
    /// List of `SegmentMeta` information associated with each finalized segment of the index.
    pub segments: Vec<SegmentMeta>,
    /// Index `Schema`
    pub schema: Schema,
    /// Opstamp associated with the last `commit` operation.
    pub opstamp: Opstamp,
    /// Payload associated with the last commit.
    ///
    /// Upon commit, clients can optionally add a small `String` payload to their commit
    /// to help identify this commit.
    /// This payload is entirely unused by lucivy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    /// The shard dictionary, on an index with `sfx_version` 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfx_dictionary: Option<SfxDictionaryMeta>,
}

#[derive(Deserialize, Debug)]
struct UntrackedIndexMeta {
    pub segments: Vec<InnerSegmentMeta>,
    #[serde(default)]
    pub index_settings: IndexSettings,
    pub schema: Schema,
    pub opstamp: Opstamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
    #[serde(default)]
    pub sfx_dictionary: Option<SfxDictionaryMeta>,
}

impl UntrackedIndexMeta {
    pub fn track(self, inventory: &SegmentMetaInventory) -> IndexMeta {
        IndexMeta {
            index_settings: self.index_settings,
            segments: self
                .segments
                .into_iter()
                .map(|inner_seg_meta| inner_seg_meta.track(inventory))
                .collect::<Vec<SegmentMeta>>(),
            schema: self.schema,
            opstamp: self.opstamp,
            payload: self.payload,
            sfx_dictionary: self.sfx_dictionary,
        }
    }
}

impl IndexMeta {
    /// Files of the live dictionary generation, none without a dictionary.
    pub fn dictionary_files(&self) -> Vec<PathBuf> {
        self.sfx_dictionary.as_ref().map(|d| d.files()).unwrap_or_default()
    }

    /// Create an `IndexMeta` object representing a brand new `Index`
    /// with the given index.
    ///
    /// This new index does not contains any segments.
    /// Opstamp will the value `0u64`.
    pub fn with_schema(schema: Schema) -> IndexMeta {
        IndexMeta {
            index_settings: IndexSettings::default(),
            segments: vec![],
            schema,
            opstamp: 0u64,
            payload: None,
            sfx_dictionary: None,
        }
    }

    pub(crate) fn deserialize(
        meta_json: &str,
        inventory: &SegmentMetaInventory,
    ) -> serde_json::Result<IndexMeta> {
        let untracked_meta_json: UntrackedIndexMeta = serde_json::from_str(meta_json)?;
        Ok(untracked_meta_json.track(inventory))
    }
}

impl fmt::Debug for IndexMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            serde_json::ser::to_string(self)
                .expect("JSON serialization for IndexMeta should never fail.")
        )
    }
}

#[cfg(test)]
mod tests {

    use super::IndexMeta;
    use crate::index::index_meta::UntrackedIndexMeta;
    use crate::schema::{Schema, TEXT};
    use crate::store::Compressor;
    #[cfg(feature = "zstd-compression")]
    use crate::store::ZstdCompressor;
    use crate::IndexSettings;

    #[test]
    fn test_serialize_metas() {
        let schema = {
            let mut schema_builder = Schema::builder();
            schema_builder.add_text_field("text", TEXT);
            schema_builder.build()
        };
        let index_metas = IndexMeta {
            index_settings: IndexSettings {
                docstore_compression: Compressor::None,
                ..Default::default()
            },
            segments: Vec::new(),
            schema,
            opstamp: 0u64,
            payload: None,
            sfx_dictionary: None,
        };
        let json = serde_json::ser::to_string(&index_metas).expect("serialization failed");
        assert_eq!(
            json,
            r#"{"index_settings":{"docstore_compression":"none","docstore_blocksize":16384,"sfx_version":3},"segments":[],"schema":[{"name":"text","type":"text","options":{"indexing":{"record":"position","fieldnorms":true,"tokenizer":"default"},"stored":false,"fast":false}}],"opstamp":0}"#
        );

        let deser_meta: UntrackedIndexMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(index_metas.index_settings, deser_meta.index_settings);
        assert_eq!(index_metas.schema, deser_meta.schema);
        assert_eq!(index_metas.opstamp, deser_meta.opstamp);
    }

    #[test]
    #[cfg(feature = "zstd-compression")]
    fn test_serialize_metas_zstd_compressor() {
        let schema = {
            let mut schema_builder = Schema::builder();
            schema_builder.add_text_field("text", TEXT);
            schema_builder.build()
        };
        let index_metas = IndexMeta {
            index_settings: IndexSettings {
                docstore_compression: crate::store::Compressor::Zstd(ZstdCompressor {
                    compression_level: Some(4),
                }),
                docstore_blocksize: 1_000_000,
                ..Default::default()
            },
            segments: Vec::new(),
            schema,
            opstamp: 0u64,
            payload: None,
            sfx_dictionary: None,
        };
        let json = serde_json::ser::to_string(&index_metas).expect("serialization failed");
        assert_eq!(
            json,
            r#"{"index_settings":{"docstore_compression":"zstd(compression_level=4)","docstore_blocksize":1000000,"sfx_version":3},"segments":[],"schema":[{"name":"text","type":"text","options":{"indexing":{"record":"position","fieldnorms":true,"tokenizer":"default"},"stored":false,"fast":false}}],"opstamp":0}"#
        );

        let deser_meta: UntrackedIndexMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(index_metas.index_settings, deser_meta.index_settings);
        assert_eq!(index_metas.schema, deser_meta.schema);
        assert_eq!(index_metas.opstamp, deser_meta.opstamp);
    }

    #[test]
    #[cfg(all(feature = "lz4-compression", feature = "zstd-compression"))]
    fn test_serialize_metas_invalid_comp() {
        let json = r#"{"index_settings":{"docstore_compression":"zsstd","docstore_blocksize":1000000},"segments":[],"schema":[{"name":"text","type":"text","options":{"indexing":{"record":"position","fieldnorms":true,"tokenizer":"default"},"stored":false,"fast":false}}],"opstamp":0}"#;

        let err = serde_json::from_str::<UntrackedIndexMeta>(json).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unknown variant `zsstd`, expected one of `none`, `lz4`, `zstd`, \
             `zstd(compression_level=5)` at line 1 column 49"
                .to_string()
        );

        let json = r#"{"index_settings":{"docstore_compression":"zstd(bla=10)","docstore_blocksize":1000000},"segments":[],"schema":[{"name":"text","type":"text","options":{"indexing":{"record":"position","fieldnorms":true,"tokenizer":"default"},"stored":false,"fast":false}}],"opstamp":0}"#;

        let err = serde_json::from_str::<UntrackedIndexMeta>(json).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unknown zstd option \"bla\" at line 1 column 56".to_string()
        );
    }

    #[test]
    #[cfg(not(feature = "zstd-compression"))]
    fn test_serialize_metas_unsupported_comp() {
        let json = r#"{"index_settings":{"docstore_compression":"zstd","docstore_blocksize":1000000},"segments":[],"schema":[{"name":"text","type":"text","options":{"indexing":{"record":"position","fieldnorms":true,"tokenizer":"default"},"stored":false,"fast":false}}],"opstamp":0}"#;

        let err = serde_json::from_str::<UntrackedIndexMeta>(json).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unsupported variant `zstd`, please enable Lucivy's `zstd-compression` feature at \
             line 1 column 48"
                .to_string()
        );
    }

    #[test]
    #[cfg(feature = "lz4-compression")]
    fn test_index_settings_default() {
        use crate::store::Compressor;

        let mut index_settings = IndexSettings::default();
        assert_eq!(
            index_settings,
            IndexSettings {
                docstore_compression: Compressor::default(),
                docstore_compress_dedicated_thread: true,
                docstore_blocksize: 16_384,
                sfx_enabled: true,
                sfx_version: 3,
                derived_in_ram: false,
                positions: true,
                dictionary_wait: true,
                lookup_cache_min_slots: None,
                lookup_cache_max_slots: None,
                min_lucivy: None,
            }
        );
        {
            let index_settings_json = serde_json::to_value(&index_settings).unwrap();
            assert_eq!(
                index_settings_json,
                serde_json::json!({
                    "docstore_compression": "lz4",
                    "docstore_blocksize": 16384,
                    "sfx_version": 3
                })
            );
            let index_settings_deser: IndexSettings =
                serde_json::from_value(index_settings_json).unwrap();
            assert_eq!(index_settings_deser, index_settings);
        }
        {
            index_settings.docstore_compress_dedicated_thread = false;
            let index_settings_json = serde_json::to_value(&index_settings).unwrap();
            assert_eq!(
                index_settings_json,
                serde_json::json!({
                    "docstore_compression": "lz4",
                    "docstore_blocksize": 16384,
                    "docstore_compress_dedicated_thread": false,
                    "sfx_version": 3,
                })
            );
            let index_settings_deser: IndexSettings =
                serde_json::from_value(index_settings_json).unwrap();
            assert_eq!(index_settings_deser, index_settings);
        }
    }
}
