//! Sharded index handle.
//!
//! `ShardedHandle` wraps N `LucivyHandle` instances, each in its own sub-directory.
//! Documents are routed to shards via `ShardRouter` (token-aware IDF-weighted).
//! Search dispatches to all shard actors in parallel via the global scheduler
//! and merges results via a binary heap.
//!
//! WASM compatible: uses the actor system (persistent threads or cooperative).

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ld_lucivy::collector::Collector;
use ld_lucivy::actor::envelope::{type_tag_hash, Envelope, Message};
use ld_lucivy::actor::handler::TypedHandler;
use ld_lucivy::actor::generic_actor::GenericActor;
use ld_lucivy::actor::mailbox::{mailbox, ActorRef};
use ld_lucivy::actor::scheduler::global_scheduler;
use ld_lucivy::actor::{ActorStatus, Priority};
use ld_lucivy::actor::envelope::ReplyPort;
use ld_lucivy::query::Weight;
use ld_lucivy::schema::{Field, FieldType, Schema, Term, Value};
use ld_lucivy::tokenizer::{PreTokenizedString, Token, TokenizerManager};
use ld_lucivy::indexer::PreTokenizedData;
use ld_lucivy::{DocAddress, Index, LucivyDocument};

use crate::directory::NativeDirectory;
use crate::handle::{LucivyHandle, NODE_ID_FIELD};
use crate::query::{QueryConfig, SchemaConfig};
use crate::shard_router::ShardRouter;

// ─── Storage abstraction ────────────────────────────────────────────────────

/// Abstraction for shard storage.
///
/// Each implementation creates `LucivyHandle`s with its own concrete Directory type
/// (StdFsDirectory, BlobDirectory, RamDirectory, etc.). Also handles root-level
/// file persistence (config, stats).
///
/// Implementations:
/// - `FsShardStorage` — filesystem (default)
/// - `BlobShardStorage` — ACID (mmap + DB blob) [future, in rag3weaver]
/// - `MemShardStorage` — in-memory (tests) [future]
pub trait ShardStorage: Send + Sync {
    /// Create a new LucivyHandle for a shard (index creation).
    fn create_shard_handle(
        &self,
        shard_id: usize,
        config: &SchemaConfig,
    ) -> Result<LucivyHandle, String>;

    /// Open an existing LucivyHandle for a shard.
    fn open_shard_handle(&self, shard_id: usize) -> Result<LucivyHandle, String>;

    /// Write a root-level file (e.g. _shard_config.json, _shard_stats.bin).
    fn write_root_file(&self, name: &str, data: &[u8]) -> Result<(), String>;

    /// Delete a root-level file (lucivy 4.4, a released generation's statistics). A missing file is not an error.
    fn delete_root_file(&self, _name: &str) -> Result<(), String> {
        Ok(())
    }

    /// Read a root-level file.
    fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String>;

    /// Destroy everything this storage holds for the index — shard files
    /// and root files. Called by [`ShardedHandle::drop_index`] after the
    /// handle is closed. Default: unsupported, so external implementations
    /// keep compiling; implement it to opt in.
    fn drop_storage(&self, _num_shards: usize) -> Result<(), String> {
        Err("dropping this storage backend is not supported".into())
    }

    /// Check if a root-level file exists.
    fn root_file_exists(&self, name: &str) -> bool;

    /// The index root on a local disk, when the storage has one (lucivy 4.7.0): where syncs can be deferred
    /// (`commit_visible`) and synced again at a durable point. `None`: every write of this storage is as durable as it
    /// gets, and `commit_visible` is a plain commit.
    fn local_root(&self) -> Option<std::path::PathBuf> {
        None
    }
}

/// **Test hook** (`LUCIVY_TEST_CUT_ROOT_WRITE=<root file name>`, lucivy 4.7.0): the next write of that root file is cut
/// in the middle, as by a death or a power cut while it was written (`tests/test_root_files_durable.rs`). Returns the
/// error the write gives, or `None` when the hook is not set for this file.
fn cut_root_write_in_the_middle(name: &str) -> Option<String> {
    (std::env::var("LUCIVY_TEST_CUT_ROOT_WRITE").ok().as_deref() == Some(name))
        .then(|| format!("test hook: the write of {name} cut in the middle"))
}

/// **A shard whose `meta.json` is lost or unreadable comes back to the last generation the root names** (lucivy
/// 4.7.0): a power cut may lose a `meta.json` written by a visible commit without a sync. The shard's highest kept
/// generation at or below the root's current one, whose `meta.<g>.json` was synced at its tagged commit, becomes
/// `meta.json` again. Returns the generation, or `None` when the shard keeps none.
fn restore_meta_from_a_kept_generation(base: &Path, shard_dir: &Path) -> Result<Option<u64>, String> {
    let read = |p: &Path| -> Option<serde_json::Value> { serde_json::from_slice(&std::fs::read(p).ok()?).ok() };
    let Some(own) = read(&shard_dir.join("generations.json")) else { return Ok(None) };
    let root_current = read(&base.join("_generations.json")).and_then(|v| v["current"].as_u64()).unwrap_or(u64::MAX);
    let mut kept: Vec<u64> = own["kept"].as_array().map(|a| a.iter().filter_map(|g| g.as_u64()).collect()).unwrap_or_default();
    kept.sort_unstable();
    let Some(g) = kept.into_iter().rev().find(|g| *g <= root_current && shard_dir.join(format!("meta.{g}.json")).exists()) else {
        return Ok(None);
    };
    let meta = std::fs::read(shard_dir.join(format!("meta.{g}.json"))).map_err(|e| format!("cannot read meta.{g}.json: {e}"))?;
    let tmp = shard_dir.join("meta.json.restored");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("cannot write meta.json: {e}"))?;
        f.write_all(&meta).and_then(|_| f.sync_data()).map_err(|e| format!("cannot write meta.json: {e}"))?;
    }
    std::fs::rename(&tmp, shard_dir.join("meta.json")).map_err(|e| format!("cannot restore meta.json: {e}"))?;
    #[cfg(not(windows))]
    std::fs::File::open(shard_dir).and_then(|d| d.sync_data()).map_err(|e| format!("cannot sync {}: {e}", shard_dir.display()))?;
    Ok(Some(g))
}

/// Filesystem-based shard storage (default).
pub struct FsShardStorage {
    base_path: String,
}

impl FsShardStorage {
    /// Create a new FsShardStorage, creating the base directory if needed.
    pub fn new(base_path: &str) -> Result<Self, String> {
        std::fs::create_dir_all(base_path)
            .map_err(|e| format!("cannot create base dir: {e}"))?;
        Ok(Self {
            base_path: base_path.to_string(),
        })
    }
}

impl ShardStorage for FsShardStorage {
    fn create_shard_handle(
        &self,
        shard_id: usize,
        config: &SchemaConfig,
    ) -> Result<LucivyHandle, String> {
        let shard_dir = Path::new(&self.base_path).join(format!("shard_{shard_id}"));
        std::fs::create_dir_all(&shard_dir)
            .map_err(|e| format!("cannot create shard_{shard_id} dir: {e}"))?;
        let dir = NativeDirectory::open(shard_dir.to_str().unwrap())
            .map_err(|e| format!("cannot open shard_{shard_id} dir: {e}"))?;
        LucivyHandle::create(dir, config)
    }

    fn open_shard_handle(&self, shard_id: usize) -> Result<LucivyHandle, String> {
        let shard_dir = Path::new(&self.base_path).join(format!("shard_{shard_id}"));
        let open = || -> Result<LucivyHandle, String> {
            let dir = NativeDirectory::open(shard_dir.to_str().unwrap())
                .map_err(|e| format!("cannot open shard_{shard_id} dir: {e}"))?;
            LucivyHandle::open(dir)
        };
        match open() {
            Ok(h) => Ok(h),
            Err(e) => match restore_meta_from_a_kept_generation(Path::new(&self.base_path), &shard_dir)? {
                Some(g) => {
                    eprintln!("[lucivy] shard_{shard_id}: {e}; meta.json restored from the kept generation {g}");
                    open()
                }
                None => Err(e),
            },
        }
    }

    fn local_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(&self.base_path))
    }

    fn write_root_file(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let path = Path::new(&self.base_path).join(name);
        if let Some(cut) = cut_root_write_in_the_middle(name) {
            // The death in the middle of the write: what reaches the disk is what the write had written by then — in
            // the temporary file, never in the file in place.
            let _ = std::fs::write(Path::new(&self.base_path).join(format!(".{name}.{}.tmp", std::process::id())), &data[..data.len() / 2]);
            return Err(cut);
        }
        // Whole and durable; whole only when a visible commit defers its syncs (synced at the next durable point).
        let deferred = ld_lucivy::directory::deferred_sync::defer_file(&path).map_err(|e| format!("cannot write {name}: {e}"))?;
        if deferred {
            lucistore::shard_storage::write_whole_unsynced(&path, data)
        } else {
            lucistore::shard_storage::write_durably(&path, data)
        }
        .map_err(|e| format!("cannot write {name}: {e}"))
    }

    fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String> {
        std::fs::read(Path::new(&self.base_path).join(name))
            .map_err(|e| format!("cannot read {name}: {e}"))
    }

    fn delete_root_file(&self, name: &str) -> Result<(), String> {
        match std::fs::remove_file(Path::new(&self.base_path).join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot delete {name}: {e}")),
            _ => Ok(()),
        }
    }

    fn root_file_exists(&self, name: &str) -> bool {
        Path::new(&self.base_path).join(name).exists()
    }
    fn drop_storage(&self, _num_shards: usize) -> Result<(), String> {
        std::fs::remove_dir_all(&self.base_path)
            .map_err(|e| format!("cannot remove {}: {e}", self.base_path))
    }

}

/// In-memory shard storage using RamDirectory (no filesystem).
///
/// Useful for WASM/emscripten, tests, and ephemeral indexes.
/// Root files are stored in a HashMap. Each shard gets its own RamDirectory.
///
/// Supports two workflows:
/// - **Create**: `create_shard_handle` creates a fresh RamDirectory per shard
/// - **Open**: pre-populate via `import_shard_file`, then `open_shard_handle`
pub struct RamShardStorage {
    root_files: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    shard_dirs: Mutex<std::collections::HashMap<usize, ld_lucivy::directory::RamDirectory>>,
}

impl Default for RamShardStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl RamShardStorage {
    pub fn new() -> Self {
        Self {
            root_files: Mutex::new(std::collections::HashMap::new()),
            shard_dirs: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Import a file into a shard's directory (for open/import workflows).
    /// Creates the shard directory if it doesn't exist.
    pub fn import_shard_file(&self, shard_id: usize, name: &str, data: Vec<u8>) {
        use ld_lucivy::directory::Directory;
        let mut dirs = self.shard_dirs.lock().unwrap();
        let dir = dirs.entry(shard_id)
            .or_insert_with(ld_lucivy::directory::RamDirectory::create);
        dir.atomic_write(Path::new(name), &data).unwrap();
    }
}

impl ShardStorage for RamShardStorage {
    fn create_shard_handle(
        &self,
        shard_id: usize,
        config: &SchemaConfig,
    ) -> Result<LucivyHandle, String> {
        let dir = ld_lucivy::directory::RamDirectory::create();
        let mut dirs = self.shard_dirs.lock().map_err(|_| "lock poisoned")?;
        dirs.insert(shard_id, dir.clone());
        LucivyHandle::create(dir, config)
    }

    fn open_shard_handle(&self, shard_id: usize) -> Result<LucivyHandle, String> {
        let dirs = self.shard_dirs.lock().map_err(|_| "lock poisoned")?;
        let dir = dirs.get(&shard_id)
            .ok_or_else(|| format!("shard_{shard_id} not found in RamShardStorage"))?
            .clone();
        LucivyHandle::open(dir)
    }

    fn write_root_file(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let mut files = self.root_files.lock().map_err(|_| "lock poisoned")?;
        files.insert(name.to_string(), data.to_vec());
        Ok(())
    }

    fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String> {
        let files = self.root_files.lock().map_err(|_| "lock poisoned")?;
        files.get(name).cloned()
            .ok_or_else(|| format!("root file '{name}' not found"))
    }

    fn root_file_exists(&self, name: &str) -> bool {
        self.root_files.lock()
            .map(|f| f.contains_key(name))
            .unwrap_or(false)
    }
    fn drop_storage(&self, _num_shards: usize) -> Result<(), String> {
        self.shard_dirs.lock().map_err(|_| "lock poisoned")?.clear();
        self.root_files.lock().map_err(|_| "lock poisoned")?.clear();
        Ok(())
    }

}

/// BlobStore-backed shard storage for ACID persistence.
///
/// Each shard gets a `BlobDirectory` with a unique namespace in the store.
/// Reads are served from local mmap cache (zero-copy). Writes go to both
/// cache and BlobStore (source of truth).
///
/// Usage:
/// ```ignore
/// let store = Arc::new(MemBlobStore::new());  // or CypherBlobStore, PostgresBlobStore, etc.
/// let storage = BlobShardStorage::new(store, "my_entity", Path::new("/tmp/cache"));
/// let handle = ShardedHandle::create_with_storage(Box::new(storage), &config)?;
/// ```
pub struct BlobShardStorage<S: crate::blob_store::BlobStore> {
    store: std::sync::Arc<S>,
    /// Base index name (e.g. "my_entity"). Shards get "my_entity/shard_0", etc.
    index_name: String,
    /// Local cache base directory for mmap files.
    cache_base: std::path::PathBuf,
    /// When blobs are pulled from the store (default: everything at open).
    load_mode: crate::blob_directory::BlobLoadMode,
}

impl<S: crate::blob_store::BlobStore> BlobShardStorage<S> {
    /// Create a new BlobShardStorage.
    ///
    /// - `store`: the blob store backend (shared, Arc'd)
    /// - `index_name`: base name for this index (e.g. "entity_products")
    /// - `cache_base`: local directory for mmap cache files
    pub fn new(
        store: std::sync::Arc<S>,
        index_name: impl Into<String>,
        cache_base: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            store,
            index_name: index_name.into(),
            cache_base: cache_base.into(),
            load_mode: crate::blob_directory::BlobLoadMode::Eager,
        }
    }

    /// Choose when blobs are pulled — see [`crate::blob_directory::BlobLoadMode`].
    /// Lazy defers each file to its first byte read (first query pays for what
    /// it touches); keep the default when predictable open-time loading is
    /// preferable, or when the store cannot report sizes (`blob_len`).
    pub fn with_load_mode(mut self, mode: crate::blob_directory::BlobLoadMode) -> Self {
        self.load_mode = mode;
        self
    }

    fn shard_name(&self, shard_id: usize) -> String {
        format!("{}/shard_{shard_id}", self.index_name)
    }

    /// Root-level files use index_name directly (no shard prefix).
    fn root_blob_name(&self) -> &str {
        &self.index_name
    }
}

impl<S: crate::blob_store::BlobStore> ShardStorage for BlobShardStorage<S> {
    fn create_shard_handle(
        &self,
        shard_id: usize,
        config: &SchemaConfig,
    ) -> Result<LucivyHandle, String> {
        let shard_name = self.shard_name(shard_id);
        let dir = crate::blob_directory::BlobDirectory::new_with_mode(
            self.store.clone(),
            &shard_name,
            &self.cache_base,
            self.load_mode,
        )
        .map_err(|e| format!("cannot create blob dir shard_{shard_id}: {e}"))?;
        LucivyHandle::create(dir, config)
    }

    fn open_shard_handle(&self, shard_id: usize) -> Result<LucivyHandle, String> {
        let shard_name = self.shard_name(shard_id);
        let dir = crate::blob_directory::BlobDirectory::new_with_mode(
            self.store.clone(),
            &shard_name,
            &self.cache_base,
            self.load_mode,
        )
        .map_err(|e| format!("cannot open blob dir shard_{shard_id}: {e}"))?;
        LucivyHandle::open(dir)
    }

    fn write_root_file(&self, name: &str, data: &[u8]) -> Result<(), String> {
        self.store
            .save(self.root_blob_name(), name, data)
            .map_err(|e| format!("cannot write root {name}: {e}"))
    }

    fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String> {
        self.store
            .load(self.root_blob_name(), name)
            .map_err(|e| format!("cannot read root {name}: {e}"))
    }

    fn root_file_exists(&self, name: &str) -> bool {
        self.store
            .exists(self.root_blob_name(), name)
            .unwrap_or(false)
    }
    fn drop_storage(&self, num_shards: usize) -> Result<(), String> {
        use crate::blob_directory::BLOB_PREFIX;
        // Shard blobs live under "Lucivy_{index}/shard_{i}", root files under
        // the bare index name (see write_root_file). Delete both namespaces.
        let mut names: Vec<String> = (0..num_shards)
            .map(|i| format!("{BLOB_PREFIX}{}", self.shard_name(i)))
            .collect();
        names.push(self.root_blob_name().to_string());
        for index_name in names {
            let files = self.store.list(&index_name)
                .map_err(|e| format!("cannot list {index_name}: {e}"))?;
            for f in files {
                self.store.delete(&index_name, &f)
                    .map_err(|e| format!("cannot delete {index_name}/{f}: {e}"))?;
            }
        }
        Ok(())
    }

}

/// File storing shard router state (counters, thresholds).
pub(crate) const SHARD_STATS_FILE: &str = "_shard_stats.bin";

/// Config file for the sharded index (number of shards + schema).
pub(crate) const SHARD_CONFIG_FILE: &str = "_shard_config.json";

// ─── Shard Actor Messages ───────────────────────────────────────────────────
//
// Each message type implements the Message trait (type_tag + encode/decode).
// The Arc<dyn Weight> for search is passed via Envelope.local (not serialized).

/// Search: execute a pre-compiled Weight on this shard's segments.
/// The Weight is in Envelope.local as Arc<dyn Weight>.
struct ShardSearchMsg {
    top_k: usize,
}

impl Message for ShardSearchMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ShardSearchMsg") }
    fn encode(&self) -> Vec<u8> { (self.top_k as u32).to_le_bytes().to_vec() }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 { return Err("too short".into()); }
        Ok(Self { top_k: u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize })
    }
}

/// Insert a document into this shard.
/// The LucivyDocument is in Envelope.local (not serializable yet).
struct ShardInsertMsg;

impl Message for ShardInsertMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ShardInsertMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Commit pending writes on this shard.
struct ShardCommitMsg {
    fast: bool,
}

impl Message for ShardCommitMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ShardCommitMsg") }
    fn encode(&self) -> Vec<u8> { vec![if self.fast { 1 } else { 0 }] }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self { fast: bytes.first().copied().unwrap_or(0) == 1 })
    }
}

/// Delete a document by term on this shard.
/// The Term is in Envelope.local.
struct ShardDeleteMsg;

impl Message for ShardDeleteMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ShardDeleteMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Reply with search results.
struct ShardSearchReply {
    results: Vec<(f32, DocAddress)>,
}

impl Message for ShardSearchReply {
    fn type_tag() -> u64 { type_tag_hash(b"ShardSearchReply") }
    fn encode(&self) -> Vec<u8> {
        // Encode as: [num_results: u32] [score: f32, seg_ord: u32, doc_id: u32] ...
        let mut buf = Vec::with_capacity(4 + self.results.len() * 12);
        buf.extend_from_slice(&(self.results.len() as u32).to_le_bytes());
        for (score, addr) in &self.results {
            buf.extend_from_slice(&score.to_le_bytes());
            buf.extend_from_slice(&addr.segment_ord.to_le_bytes());
            buf.extend_from_slice(&addr.doc_id.to_le_bytes());
        }
        buf
    }
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 { return Err("too short".into()); }
        let n = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let mut results = Vec::with_capacity(n);
        let mut pos = 4;
        for _ in 0..n {
            if pos + 12 > bytes.len() { return Err("truncated".into()); }
            let score = f32::from_le_bytes(bytes[pos..pos+4].try_into().unwrap());
            let seg_ord = u32::from_le_bytes(bytes[pos+4..pos+8].try_into().unwrap());
            let doc_id = u32::from_le_bytes(bytes[pos+8..pos+12].try_into().unwrap());
            results.push((score, DocAddress { segment_ord: seg_ord, doc_id }));
            pos += 12;
        }
        Ok(Self { results })
    }
}

/// Simple OK/Error reply.
struct ShardOkReply;

impl Message for ShardOkReply {
    fn type_tag() -> u64 { type_tag_hash(b"ShardOkReply") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

// ─── Pipeline Actor Messages ─────────────────────────────────────────────────
//
// Reader actors tokenize documents for routing. Router actor routes to shards.
// The pipeline: ReaderActor[pool] → RouterActor → ShardActor[target].

/// Tokenize a document for routing. (LucivyDocument, u64 node_id) in Envelope.local.
struct ReaderTokenizeMsg;

impl Message for ReaderTokenizeMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ReaderTokenizeMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Tokenize a batch of documents. Vec<(LucivyDocument, u64)> in Envelope.local.
struct ReaderBatchMsg;

impl Message for ReaderBatchMsg {
    fn type_tag() -> u64 { type_tag_hash(b"ReaderBatchMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Route a pre-tokenized document. (LucivyDocument, u64 node_id, Vec<u64> hashes) in local.
struct RouterRouteMsg;

impl Message for RouterRouteMsg {
    fn type_tag() -> u64 { type_tag_hash(b"RouterRouteMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Drain: request/reply — ensures all prior messages in the mailbox are processed.
struct PipelineDrainMsg;

impl Message for PipelineDrainMsg {
    fn type_tag() -> u64 { type_tag_hash(b"PipelineDrainMsg") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

/// Drain reply (ack).
struct PipelineDrainReply;

impl Message for PipelineDrainReply {
    fn type_tag() -> u64 { type_tag_hash(b"PipelineDrainReply") }
    fn encode(&self) -> Vec<u8> { vec![] }
    fn decode(_bytes: &[u8]) -> Result<Self, String> { Ok(Self) }
}

// ─── Pipeline Actor Creation ─────────────────────────────────────────────────

/// State needed by ReaderActors (shared, read-only).
#[allow(dead_code)]
struct ReaderContext {
    schema: Schema,
    text_fields: Vec<Field>,
    tokenizer_manager: TokenizerManager,
    router_actor: ActorRef<Envelope>,
}

/// Create a ReaderActor that tokenizes documents and forwards to RouterActor.
///
/// Produces both routing hashes AND PreTokenizedData in a single pass,
/// eliminating double tokenization in the SegmentWriter.
#[allow(dead_code)]
fn create_reader_actor(ctx: Arc<ReaderContext>) -> GenericActor {
    let mut actor = GenericActor::new("reader");

    let ctx2 = Arc::clone(&ctx);
    actor.register(TypedHandler::<ReaderTokenizeMsg, _>::new(
        move |_state, _msg, _reply, local, _ctx| {
            let (doc, node_id) = *local.unwrap().downcast::<(LucivyDocument, u64)>().unwrap();

            // Tokenize once: produce hashes + PreTokenizedData (CPU-bound work)
            let (hashes, pre_tokenized) = tokenize_for_pipeline(
                &doc, &ctx2.schema, &ctx2.text_fields, &ctx2.tokenizer_manager,
            );

            // Forward to router with pre-tokenized data
            let payload: (LucivyDocument, u64, Vec<u64>, PreTokenizedData) =
                (doc, node_id, hashes, pre_tokenized);
            let env = RouterRouteMsg.into_envelope_with_local(payload);
            let _ = ctx2.router_actor.send(env);

            ActorStatus::Continue
        },
    ));

    // Batch handler: tokenize all docs in one message, forward each to router.
    let ctx3 = Arc::clone(&ctx);
    actor.register(TypedHandler::<ReaderBatchMsg, _>::new(
        move |_state, _msg, _reply, local, _ctx| {
            let batch = *local.unwrap().downcast::<Vec<(LucivyDocument, u64)>>().unwrap();

            for (doc, node_id) in batch {
                let (hashes, pre_tokenized) = tokenize_for_pipeline(
                    &doc, &ctx3.schema, &ctx3.text_fields, &ctx3.tokenizer_manager,
                );
                let payload: (LucivyDocument, u64, Vec<u64>, PreTokenizedData) =
                    (doc, node_id, hashes, pre_tokenized);
                let env = RouterRouteMsg.into_envelope_with_local(payload);
                let _ = ctx3.router_actor.send(env);
            }

            ActorStatus::Continue
        },
    ));

    // Drain handler: ack when all prior messages are processed (FIFO guarantee).
    actor.register(TypedHandler::<PipelineDrainMsg, _>::new(
        |_state, _msg, reply, _local, _ctx| {
            if let Some(reply) = reply {
                reply.send(PipelineDrainReply);
            }
            ActorStatus::Continue
        },
    ));

    actor
}

/// Create the RouterActor that routes tokenized documents to shard actors.
#[allow(dead_code)]
fn create_router_actor(
    router: Arc<Mutex<ShardRouter>>,
    shard_actors: Vec<ActorRef<Envelope>>,
) -> GenericActor {
    let mut actor = GenericActor::new("router");

    let router2 = Arc::clone(&router);
    let shard_actors2 = shard_actors.clone();
    actor.register(TypedHandler::<RouterRouteMsg, _>::new(
        move |_state, _msg, _reply, local, _ctx| {
            let (doc, node_id, hashes, pre_tokenized) = *local.unwrap()
                .downcast::<(LucivyDocument, u64, Vec<u64>, PreTokenizedData)>().unwrap();

            let shard_id = {
                let mut r = router2.lock().unwrap();
                let sid = r.route(&hashes);
                r.record_node_id(node_id, sid);
                sid
            };

            // Send (doc, pre_tokenized) to shard actor.
            let pre_tok = if pre_tokenized.is_empty() { None } else { Some(pre_tokenized) };
            let payload: (LucivyDocument, Option<PreTokenizedData>) = (doc, pre_tok);
            let env = ShardInsertMsg.into_envelope_with_local(payload);
            let _ = shard_actors2[shard_id].send(env);

            ActorStatus::Continue
        },
    ));

    // Drain handler
    let _router3 = Arc::clone(&router);
    let _shard_actors3 = shard_actors;
    actor.register(TypedHandler::<PipelineDrainMsg, _>::new(
        move |_state, _msg, reply, _local, _ctx| {
            if let Some(reply) = reply {
                reply.send(PipelineDrainReply);
            }
            ActorStatus::Continue
        },
    ));

    actor
}

/// Tokenize text fields once: produce routing hashes AND PreTokenizedData.
///
/// The document is NOT modified. The PreTokenizedData is passed alongside
/// the document through the pipeline to the SegmentWriter, which uses it
/// instead of re-tokenizing (eliminates double tokenization).
/// Tokenize text fields for routing hashes only (no PreTokenizedData).
/// Used by the single-shard direct path to avoid pipeline overhead.
fn extract_token_hashes_from(
    doc: &LucivyDocument,
    schema: &Schema,
    text_fields: &[Field],
    tokenizer_manager: &TokenizerManager,
) -> Vec<u64> {
    let mut hashes = Vec::new();
    for (field, value) in doc.field_values() {
        if !text_fields.contains(&field) {
            continue;
        }
        if let Some(text) = value.as_value().as_str() {
            let tokenizer_name = match schema.get_field_entry(field).field_type() {
                FieldType::Str(opts) => opts
                    .get_indexing_options()
                    .map(|o| o.tokenizer())
                    .unwrap_or("default"),
                _ => "default",
            };
            if let Some(mut tokenizer) = tokenizer_manager.get(tokenizer_name) {
                let mut stream = tokenizer.token_stream(text);
                while let Some(token) = stream.next() {
                    hashes.push(ShardRouter::hash_token(&token.text));
                }
            }
        }
    }
    hashes
}

fn tokenize_for_pipeline(
    doc: &LucivyDocument,
    schema: &Schema,
    text_fields: &[Field],
    tokenizer_manager: &TokenizerManager,
) -> (Vec<u64>, PreTokenizedData) {
    let mut hashes = Vec::new();
    // Group pre-tokenized data per field (supports multi-value fields).
    let mut field_map: std::collections::HashMap<Field, Vec<PreTokenizedString>> =
        std::collections::HashMap::new();

    for (field, value) in doc.field_values() {
        if !text_fields.contains(&field) {
            continue;
        }
        if let Some(text) = value.as_value().as_str() {
            let tokenizer_name = match schema.get_field_entry(field).field_type() {
                FieldType::Str(opts) => opts
                    .get_indexing_options()
                    .map(|o| o.tokenizer())
                    .unwrap_or("default"),
                _ => "default",
            };
            if let Some(mut tokenizer) = tokenizer_manager.get(tokenizer_name) {
                let mut tokens = Vec::new();
                let mut stream = tokenizer.token_stream(text);
                while stream.advance() {
                    let token = stream.token_mut();
                    hashes.push(ShardRouter::hash_token(&token.text));
                    tokens.push(Token {
                        offset_from: token.offset_from,
                        offset_to: token.offset_to,
                        position: token.position,
                        text: std::mem::take(&mut token.text), // move, not clone
                        position_length: token.position_length,
                    });
                }
                drop(stream);

                field_map.entry(field).or_default().push(PreTokenizedString {
                    text: text.to_string(),
                    tokens,
                });
            }
        }
    }
    let pre_tokenized: PreTokenizedData = field_map.into_iter().collect();
    (hashes, pre_tokenized)
}

// ─── Shard Actor Creation ───────────────────────────────────────────────────

/// Build an AliveBitSet that only marks docs whose _node_id is in allowed_ids.
pub(crate) fn build_node_filter_bitset(
    seg_reader: &ld_lucivy::SegmentReader,
    allowed_ids: &HashSet<u64>,
) -> Result<ld_lucivy::fastfield::AliveBitSet, String> {
    let node_id_column = seg_reader.fast_fields().u64(NODE_ID_FIELD)
        .map_err(|e| format!("fast field {NODE_ID_FIELD}: {e}"))?;
    let max_doc = seg_reader.max_doc();
    let mut bitset = ld_lucivy::BitSet::with_max_value(max_doc);
    for doc in 0..max_doc {
        let val = node_id_column.first(doc).unwrap_or(u64::MAX);
        if allowed_ids.contains(&val) {
            bitset.insert(doc);
        }
    }
    Ok(ld_lucivy::fastfield::AliveBitSet::from_bitset(&bitset))
}

/// A clone of `seg_reader` restricted to `allowed_ids`: the alive bitset for
/// the collector (intersected with the deletions, as before) and the same
/// bitset as the document filter the v3 prescans hand to the resolvers — so
/// a filtered search resolves and verifies the allowed documents only.
pub(crate) fn filtered_segment_reader(
    seg_reader: &ld_lucivy::SegmentReader,
    allowed_ids: &HashSet<u64>,
) -> Result<ld_lucivy::SegmentReader, String> {
    let bitset = build_node_filter_bitset(seg_reader, allowed_ids)?;
    let mut reader = seg_reader.clone();
    reader.set_alive_bitset(bitset);
    if let Some(alive) = reader.alive_bitset().cloned() {
        reader.set_doc_filter(alive);
    }
    Ok(reader)
}

/// Execute a pre-compiled Weight on a single shard's segments.
///
/// If `filter` is provided, injects an AliveBitSet pre-filter per segment
/// so that only docs with matching _node_id are visited by the scorer.
///
/// Returns the view it searched with the hits: a `DocAddress` is a segment
/// number in that view's list, and is read in it only (ticket of 24 December
/// 2026, `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`).
///
/// `view` is the shard's view the weight was prepared in (the search's view,
/// `ShardedHandle::search_views`), never the reader's view of the moment: the
/// weight's prescan cache is kept per segment, and a merge between the
/// preparation and the run replaced prepared segments by one it did not know
/// (25 December 2026, same ticket, the section on the preparation).
fn execute_weight_on_shard(
    shard_id: usize,
    weight: &dyn Weight,
    top_k: usize,
    filter: Option<Arc<HashSet<u64>>>,
    view: ld_lucivy::Searcher,
) -> Result<(ld_lucivy::Searcher, Vec<(f32, DocAddress)>), String> {
    let t0 = std::time::Instant::now();
    let searcher = view;
    let collector = ld_lucivy::collector::TopDocs::with_limit(top_k).order_by_score();

    let segment_readers = searcher.segment_readers();
    let mut fruits = Vec::with_capacity(segment_readers.len());
    if std::env::var("LUCIVY_VERBOSE").is_ok() {
        eprintln!("[search] shard_{shard_id}: searcher ({} segments) in {:.1}ms",
            segment_readers.len(), t0.elapsed().as_secs_f64() * 1e3);
    }

    for (seg_ord, seg_reader) in segment_readers.iter().enumerate() {
        if let Some(ref allowed_ids) = filter {
            // Pre-filter: inject alive bitset so scorer skips non-matching docs.
            let filtered_reader = filtered_segment_reader(seg_reader, allowed_ids)?;
            let fruit = collector
                .collect_segment(weight, seg_ord as u32, &filtered_reader)
                .map_err(|e| format!("collect shard_{shard_id} seg_{seg_ord}: {e}"))?;
            fruits.push(fruit);
        } else {
            let fruit = collector
                .collect_segment(weight, seg_ord as u32, seg_reader)
                .map_err(|e| format!("collect shard_{shard_id} seg_{seg_ord}: {e}"))?;
            fruits.push(fruit);
        }
    }

    if std::env::var("LUCIVY_VERBOSE").is_ok() {
        eprintln!("[search] shard_{shard_id}: collected {} segments in {:.1}ms",
            segment_readers.len(), t0.elapsed().as_secs_f64() * 1e3);
    }
    let hits = collector
        .merge_fruits(fruits)
        .map_err(|e| format!("merge shard_{shard_id}: {e}"))?;
    Ok((searcher, hits))
}

// ---------------------------------------------------------------------------
// ShardActor — typed actor replacing GenericActor<Envelope>
// ---------------------------------------------------------------------------

/// Message type for shard actors. Exhaustive enum — no Envelope overhead.
pub(crate) enum ShardMsg {
    Search {
        weight: Arc<dyn Weight>,
        top_k: usize,
        filter: Option<Arc<HashSet<u64>>>,
        /// The shard's view the weight was prepared in: the weight runs there.
        view: ld_lucivy::Searcher,
        /// The hits with the view they were found in.
        reply: luciole::Reply<Result<(ld_lucivy::Searcher, Vec<(f32, DocAddress)>), String>>,
    },
    Insert {
        doc: LucivyDocument,
        pre_tokenized: Option<PreTokenizedData>,
    },
    Commit {
        fast: bool,
        reply: luciole::Reply<Result<(), String>>,
    },
    Delete {
        term: Term,
    },
    Drain(luciole::DrainMsg),

    // ── Internal messages (pipe_to callbacks deliver these) ──────────

    /// All indexer workers have processed pending DocsMsg (drain complete).
    IndexersDrained {
        fast: bool,
        reply: luciole::Reply<Result<(), String>>,
    },
    /// All indexer workers have flushed — results collected by collect_replies_to.
    FlushDone {
        results: Vec<Result<Vec<u8>, Vec<u8>>>,
        fast: bool,
        reply: luciole::Reply<Result<(), String>>,
    },
    /// Finalize + commit completed on a task thread.
    CommitDone {
        result: Result<(), String>,
        reply: luciole::Reply<Result<(), String>>,
    },
    Shutdown(luciole::ShutdownMsg),
}

impl From<luciole::ShutdownMsg> for ShardMsg {
    fn from(m: luciole::ShutdownMsg) -> Self { ShardMsg::Shutdown(m) }
}

impl From<luciole::DrainMsg> for ShardMsg {
    fn from(d: luciole::DrainMsg) -> Self { ShardMsg::Drain(d) }
}

struct ShardActor {
    shard_id: usize,
    handle: Arc<LucivyHandle>,
    self_ref: Option<luciole::ActorRef<ShardMsg>>,
    /// **A commit is in flight** (from `Commit` to `CommitDone`). Its
    /// finalization task holds the writer lock during `prepared.commit()`,
    /// which waits cooperatively — and the wait may run, on the same thread, a
    /// message or task of this shard that asks for that lock again: the thread
    /// waits on itself and the shard freezes (under searches that send their
    /// fast `Commit` during a reindex; seen by rag3db on 19 October 2026). Two
    /// paths led there: an `Insert`, `Delete` or `Commit` handled during the
    /// finalization, and the finalization of a second, interleaved commit. So
    /// one commit at most is in flight per shard, and the writes and commits
    /// that follow wait for its `CommitDone`.
    commit_in_flight: bool,
    /// Messages deferred while a commit is in flight, handled when it ends,
    /// in arrival order and ahead of anything that arrives after.
    deferred: std::collections::VecDeque<ShardMsg>,
    /// **Writes this shard could not apply** since the last commit: no writer
    /// (dropped by `LucivyHandle::close`), or the document refused by the
    /// writer. An `Insert` or a `Delete` has no reply, so the next `Commit`
    /// reports them as an error instead of an `Ok` that let the caller believe
    /// the write was done (rag3db, 19 October 2026).
    lost: Vec<String>,
    /// The report of `lost` taken by the commit in flight: that commit still
    /// makes the writes that did apply durable, then answers with this error.
    lost_report: Option<String>,
}

impl ShardActor {
    /// Takes the lost writes as one message (the count and the first three).
    fn take_lost_report(&mut self) -> Option<String> {
        if self.lost.is_empty() {
            return None;
        }
        let n = self.lost.len();
        let first: Vec<String> = self.lost.drain(..).take(3).collect();
        Some(format!("{n} write(s) not applied since the last commit: {}", first.join("; ")))
    }

    /// The answer of a commit: its own result, turned into an error when
    /// writes were lost before it — after the commit, so the writes that did
    /// apply are durable either way.
    fn commit_result(result: Result<(), String>, lost: Option<String>) -> Result<(), String> {
        match (result, lost) {
            (r, None) => r,
            (Ok(()), Some(l)) => Err(l),
            (Err(e), Some(l)) => Err(format!("{e}; {l}")),
        }
    }

    /// The commit in flight is over (returned, or stopped on an error): the
    /// deferred messages are handled now, in their order, before any message
    /// still in the mailbox. Sent back to the mailbox (4.3.1 drafts), they
    /// went behind what arrived during the commit: an `Insert` of the new
    /// version of a document ran before the deferred `Delete` of the old one,
    /// which then removed it (`test_updates_during_commits_keep_their_order`,
    /// 1 run in 80 under load). A deferred `Commit` starts a new commit in
    /// flight: what follows it stays deferred, still ahead of later arrivals.
    fn finish_commit(&mut self, ctx: &luciole::ActorContext) {
        self.commit_in_flight = false;
        while !self.commit_in_flight {
            let Some(m) = self.deferred.pop_front() else { break };
            if let ActorStatus::Stop = luciole::Actor::handle(self, m, ctx) {
                break;
            }
        }
    }
}

impl luciole::Actor for ShardActor {
    type Msg = ShardMsg;

    fn name(&self) -> &'static str { "shard" }

    fn priority(&self) -> Priority { Priority::Medium }

    fn on_start(&mut self, self_ref: luciole::ActorRef<ShardMsg>) {
        self.self_ref = Some(self_ref);
    }

    fn handle(&mut self, msg: ShardMsg, ctx: &luciole::ActorContext) -> ActorStatus {
        // Every message that takes the writer lock waits for the end of the
        // commit in flight (see `commit_in_flight`) instead of blocking on it.
        // So does a drain: its acknowledgement promises that the writes sent
        // before it are applied, and acknowledged during the commit it let the
        // caller's next `Commit` run before the deferred inserts.
        if self.commit_in_flight
            && matches!(
                msg,
                ShardMsg::Insert { .. } | ShardMsg::Delete { .. } | ShardMsg::Commit { .. } | ShardMsg::Drain(_)
            )
        {
            self.deferred.push_back(msg);
            return ActorStatus::Continue;
        }
        match msg {
            ShardMsg::Search { weight, top_k, filter, view, reply } => {
                ctx.set_activity(format!("search shard_{}", self.shard_id));
                // A search that panics answers an error and the actor lives
                // on: a panic here killed the shard actor, its mailbox and its
                // deferred writes with it (the BM25 idf assertion under
                // concurrent commits, 25 October 2026). A read must never be
                // able to take down the writer of a shard.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute_weight_on_shard(self.shard_id, weight.as_ref(), top_k, filter, view)
                }))
                .unwrap_or_else(|panic| {
                    let what = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    Err(format!("search shard_{} panicked: {what}", self.shard_id))
                });
                reply.send(result);
            }
            ShardMsg::Insert { doc, pre_tokenized } => {
                let handle = Arc::clone(&self.handle);
                if let Err(e) = handle.ensure_writer() {
                    self.lost.push(format!("shard_{}: the writer could not be made ({e})", self.shard_id));
                }
                let mut guard = handle.writer.lock().unwrap();
                match guard.as_mut() {
                    Some(writer) => {
                        let added = if let Some(pt) = pre_tokenized {
                            writer.add_document_pre_tokenized(doc, pt)
                        } else {
                            writer.add_document(doc)
                        };
                        if let Err(e) = added {
                            self.lost.push(format!("shard_{}: a document refused by the writer ({e})", self.shard_id));
                        }
                        handle.mark_written();
                    }
                    None => self.lost.push(format!("shard_{}: a document dropped, the shard has no writer", self.shard_id)),
                }
            }
            ShardMsg::Commit { fast, reply } => {
                // Writes lost since the last commit are reported by this
                // commit, as an error once it is done: a "successful" commit
                // would have hidden them, and refusing to commit would leave
                // the writes that did apply uncommitted in this shard while
                // the other shards commit theirs.
                let lost = self.take_lost_report();
                ctx.set_activity(format!("commit_drain shard_{}", self.shard_id));
                // Step 1: Drain indexers — all pending DocsMsg processed first.
                // FIFO guarantee: DrainMsg is behind all DocsMsg in the queue.
                // When all indexers ACK, we know no documents are still being indexed.
                // A lazy writer is made by the commit too: a tagged commit names a generation in every shard it
                // commits, written or not (lucivy 4.6.1).
                if let Err(e) = self.handle.ensure_writer() {
                    reply.send(Self::commit_result(Err(format!("shard_{}: the writer could not be made: {e}", self.shard_id)), lost));
                    return ActorStatus::Continue;
                }
                let drain_rxs = {
                    let mut guard = self.handle.writer.lock().unwrap();
                    match guard.as_mut() {
                        Some(writer) => {
                            match writer.drain_workers() {
                                Ok(rxs) => rxs,
                                Err(e) => {
                                    reply.send(Self::commit_result(Err(format!("drain shard_{}: {e}", self.shard_id)), lost));
                                    return ActorStatus::Continue;
                                }
                            }
                        }
                        None => {
                            reply.send(Self::commit_result(Ok(()), lost));
                            return ActorStatus::Continue;
                        }
                    }
                };

                self.lost_report = lost;
                self.commit_in_flight = true;
                if drain_rxs.is_empty() {
                    let _ = self.self_ref.as_ref().unwrap().send(ShardMsg::IndexersDrained {
                        fast, reply,
                    });
                    return ActorStatus::Continue;
                }

                luciole::collect_replies_to(
                    drain_rxs,
                    self.self_ref.as_ref().unwrap(),
                    &format!("shard_{}_drain", self.shard_id),
                    move |_| ShardMsg::IndexersDrained { fast, reply },
                );
            }
            ShardMsg::IndexersDrained { fast, reply } => {
                ctx.set_activity(format!("commit_flush shard_{}", self.shard_id));
                // Step 2: All DocsMsg processed. Now flush indexers.
                // The guard is dropped at the end of this block, before the
                // reply and `finish_commit`.
                let flushed = {
                    let mut guard = self.handle.writer.lock().unwrap();
                    match guard.as_mut() {
                        Some(writer) => writer
                            .flush_workers()
                            .map(Some)
                            .map_err(|e| format!("flush shard_{}: {e}", self.shard_id)),
                        None => Ok(None),
                    }
                };
                let flush_rxs = match flushed {
                    Ok(Some(rxs)) => rxs,
                    Ok(None) => {
                        reply.send(Self::commit_result(Ok(()), self.lost_report.take()));
                        self.finish_commit(ctx);
                        return ActorStatus::Continue;
                    }
                    Err(e) => {
                        reply.send(Self::commit_result(Err(e), self.lost_report.take()));
                        self.finish_commit(ctx);
                        return ActorStatus::Continue;
                    }
                };

                if flush_rxs.is_empty() {
                    let _ = self.self_ref.as_ref().unwrap().send(ShardMsg::FlushDone {
                        results: vec![], fast, reply,
                    });
                    return ActorStatus::Continue;
                }

                luciole::collect_replies_to(
                    flush_rxs,
                    self.self_ref.as_ref().unwrap(),
                    &format!("shard_{}_flush", self.shard_id),
                    move |results| ShardMsg::FlushDone { results, fast, reply },
                );
            }
            ShardMsg::FlushDone { results, fast, reply } => {
                ctx.set_activity(format!("commit_finalize shard_{}", self.shard_id));
                // Step 3: Finalize + commit on a task thread (heavy work:
                // finalize_flush_and_prepare, execute_dag, reader reload).
                let handle = Arc::clone(&self.handle);
                let shard_id = self.shard_id;
                let scheduler = global_scheduler();

                scheduler.task_pipe_to(
                    Priority::High,
                    move || -> Result<(), String> {
                        let mut guard = handle.writer.lock()
                            .map_err(|_| "lock poisoned".to_string())?;
                        if let Some(ref mut writer) = *guard {
                            let mut prepared = writer.finalize_flush_and_prepare(results)
                                .map_err(|e| format!("finalize shard_{shard_id}: {e}"))?;
                            if let Some(payload) = handle.next_payload.lock().map_err(|_| "payload lock poisoned")?.take() {
                                prepared.set_payload(&payload);
                            }
                            if fast {
                                prepared.commit_fast()
                                    .map_err(|e| format!("commit_fast shard_{shard_id}: {e}"))?;
                            } else {
                                prepared.commit()
                                    .map_err(|e| format!("commit shard_{shard_id}: {e}"))?;
                            }
                        }
                        handle.mark_committed();
                        handle.reader.reload()
                            .map_err(|e| format!("reload shard_{shard_id}: {e}"))?;
                        Ok(())
                    },
                    self.self_ref.as_ref().unwrap(),
                    &format!("shard_{}_commit", self.shard_id),
                    move |result| ShardMsg::CommitDone { result, reply },
                );
            }
            ShardMsg::CommitDone { result, reply } => {
                ctx.set_activity(format!("commit_done shard_{}", self.shard_id));
                // Step 4: Forward result to the original caller.
                reply.send(Self::commit_result(result, self.lost_report.take()));
                // The finalization has released the lock.
                self.finish_commit(ctx);
            }
            ShardMsg::Delete { term } => {
                let handle = Arc::clone(&self.handle);
                if let Err(e) = handle.ensure_writer() {
                    self.lost.push(format!("shard_{}: the writer could not be made ({e})", self.shard_id));
                }
                let mut guard = handle.writer.lock().unwrap();
                match guard.as_mut() {
                    Some(writer) => {
                        writer.delete_term(term);
                        handle.mark_written();
                    }
                    None => self.lost.push(format!("shard_{}: a delete skipped, the shard has no writer", self.shard_id)),
                }
            }
            ShardMsg::Drain(d) => {
                d.ack();
            }
            ShardMsg::Shutdown(m) => {
                // Nothing deferred is dropped silently: a deferred commit is
                // answered with an error, a deferred drain acknowledged.
                for d in self.deferred.drain(..) {
                    match d {
                        ShardMsg::Commit { reply, .. } => {
                            reply.send(Err(format!("shard_{} shut down with this commit deferred", self.shard_id)))
                        }
                        ShardMsg::Drain(d) => d.ack(),
                        _ => {}
                    }
                }
                m.ack();
                return ActorStatus::Stop;
            }
        }
        ActorStatus::Continue
    }
}

/// Spawn typed shard actors, return a Pool.
fn spawn_shard_pool(shards: &[Arc<LucivyHandle>]) -> luciole::Pool<ShardMsg> {
    let shards_clone: Vec<Arc<LucivyHandle>> = shards.to_vec();
    luciole::Pool::spawn(shards.len(), 0, |i| { // 0 = unbounded
        ShardActor {
            shard_id: i,
            handle: shards_clone[i].clone(),
            self_ref: None, // set by on_start
            commit_in_flight: false,
            deferred: std::collections::VecDeque::new(),
            lost: Vec::new(),
            lost_report: None,
        }
    })
}

// ---------------------------------------------------------------------------
// RouterActor — typed
// ---------------------------------------------------------------------------

pub(crate) enum RouterMsg {
    Route {
        doc: LucivyDocument,
        node_id: u64,
        hashes: Vec<u64>,
        pre_tokenized: PreTokenizedData,
    },
    Drain(luciole::DrainMsg),
    Shutdown(luciole::ShutdownMsg),
}

impl From<luciole::ShutdownMsg> for RouterMsg {
    fn from(m: luciole::ShutdownMsg) -> Self { RouterMsg::Shutdown(m) }
}

impl From<luciole::DrainMsg> for RouterMsg {
    fn from(d: luciole::DrainMsg) -> Self { RouterMsg::Drain(d) }
}

struct RouterActor {
    router: Arc<Mutex<ShardRouter>>,
    shard_pool: luciole::Pool<ShardMsg>,
}

impl luciole::Actor for RouterActor {
    type Msg = RouterMsg;
    fn name(&self) -> &'static str { "router" }
    fn priority(&self) -> Priority { Priority::Medium }

    fn handle(&mut self, msg: RouterMsg, _ctx: &luciole::ActorContext) -> ActorStatus {
        match msg {
            RouterMsg::Route { doc, node_id, hashes, pre_tokenized } => {
                let shard_id = {
                    let mut r = self.router.lock().unwrap();
                    let sid = r.route(&hashes);
                    r.record_node_id(node_id, sid);
                    sid
                };
                let pre_tok = if pre_tokenized.is_empty() { None } else { Some(pre_tokenized) };
                let _ = self.shard_pool.send_to(shard_id, ShardMsg::Insert {
                    doc,
                    pre_tokenized: pre_tok,
                });
            }
            RouterMsg::Drain(d) => {
                d.ack();
            }
            RouterMsg::Shutdown(m) => {
                m.ack();
                return ActorStatus::Stop;
            }
        }
        ActorStatus::Continue
    }
}

fn spawn_router(
    router: Arc<Mutex<ShardRouter>>,
    shard_pool: luciole::Pool<ShardMsg>,
) -> luciole::ActorRef<RouterMsg> {
    let scheduler = global_scheduler();
    let actor = RouterActor { router, shard_pool };
    let (mb, mut ar) = luciole::mailbox::<RouterMsg>(0); // 0 = unbounded
    scheduler.spawn(actor, mb, &mut ar, 0);
    ar
}

// ---------------------------------------------------------------------------
// ReaderActor — typed
// ---------------------------------------------------------------------------

pub(crate) enum ReaderMsg {
    Tokenize { doc: LucivyDocument, node_id: u64 },
    Batch { docs: Vec<(LucivyDocument, u64)> },
    Drain(luciole::DrainMsg),
    Shutdown(luciole::ShutdownMsg),
}

impl From<luciole::ShutdownMsg> for ReaderMsg {
    fn from(m: luciole::ShutdownMsg) -> Self { ReaderMsg::Shutdown(m) }
}

impl From<luciole::DrainMsg> for ReaderMsg {
    fn from(d: luciole::DrainMsg) -> Self { ReaderMsg::Drain(d) }
}

struct ReaderActor {
    schema: Schema,
    text_fields: Vec<Field>,
    tokenizer_manager: TokenizerManager,
    router_ref: luciole::ActorRef<RouterMsg>,
}

impl luciole::Actor for ReaderActor {
    type Msg = ReaderMsg;
    fn name(&self) -> &'static str { "reader" }
    fn priority(&self) -> Priority { Priority::Medium }

    fn handle(&mut self, msg: ReaderMsg, _ctx: &luciole::ActorContext) -> ActorStatus {
        match msg {
            ReaderMsg::Tokenize { doc, node_id } => {
                let (hashes, pre_tokenized) = tokenize_for_pipeline(
                    &doc, &self.schema, &self.text_fields, &self.tokenizer_manager,
                );
                let _ = self.router_ref.send(RouterMsg::Route {
                    doc, node_id, hashes, pre_tokenized,
                });
            }
            ReaderMsg::Batch { docs } => {
                for (doc, node_id) in docs {
                    let (hashes, pre_tokenized) = tokenize_for_pipeline(
                        &doc, &self.schema, &self.text_fields, &self.tokenizer_manager,
                    );
                    let _ = self.router_ref.send(RouterMsg::Route {
                        doc, node_id, hashes, pre_tokenized,
                    });
                }
            }
            ReaderMsg::Drain(d) => {
                d.ack();
            }
            ReaderMsg::Shutdown(m) => {
                m.ack();
                return ActorStatus::Stop;
            }
        }
        ActorStatus::Continue
    }
}

fn spawn_reader_pool(
    schema: &Schema,
    text_fields: &[Field],
    tokenizer_manager: &TokenizerManager,
    router_ref: luciole::ActorRef<RouterMsg>,
    num_readers: usize,
) -> luciole::Pool<ReaderMsg> {
    let schema = schema.clone();
    let text_fields = text_fields.to_vec();
    let tm = tokenizer_manager.clone();
    let rr = router_ref;
    luciole::Pool::spawn(num_readers, 0, |_| { // 0 = unbounded
        ReaderActor {
            schema: schema.clone(),
            text_fields: text_fields.clone(),
            tokenizer_manager: tm.clone(),
            router_ref: rr.clone(),
        }
    })
}

// Legacy GenericActor creation kept for reference/removal later.
#[allow(dead_code)]
/// Pending commit state — stored in ActorState during Suspend.
struct PendingShardCommit {
    rx: Option<luciole::ReplyReceiver<Result<(), String>>>,
    reply: Option<ReplyPort>,
}

/// Create a GenericActor for a shard with all roles: search, insert, commit, delete.
fn create_shard_actor(shard_id: usize, handle: Arc<LucivyHandle>) -> GenericActor {
    // Leak the name — one per shard, lives forever.
    let name: &'static str = Box::leak(format!("shard-{shard_id}").into_boxed_str());
    let mut actor = GenericActor::new(name)
        .with_poll_idle_fn(|state| {
            // Drain completed commit task and send deferred reply.
            if let Some(pending) = state.get_mut::<PendingShardCommit>() {
                if let Some(ref rx) = pending.rx {
                    if let Some(result) = rx.take_value() {
                        pending.rx = None;
                        if let Some(reply) = pending.reply.take() {
                            match result {
                                Ok(()) => reply.send(ShardOkReply),
                                Err(e) => reply.send_err(ld_lucivy::LucivyError::SystemError(e)),
                            }
                        }
                        return std::task::Poll::Ready(());
                    }
                }
            }
            std::task::Poll::Pending
        });

    // State: the shard's handle + insert buffer
    actor.state_mut().insert::<Arc<LucivyHandle>>(handle);
    actor.state_mut().insert::<usize>(shard_id);
    actor.state_mut().insert::<Vec<LucivyDocument>>(Vec::new());

    // Search handler: Weight comes via envelope.local
    actor.register(TypedHandler::<ShardSearchMsg, _>::with_priority(
        |state, msg, reply, local, _ctx| {
            let handle = state.get::<Arc<LucivyHandle>>().unwrap();
            let shard_id = *state.get::<usize>().unwrap();

            let weight = local
                .and_then(|l| l.downcast::<Arc<dyn Weight>>().ok())
                .map(|w| *w);

            let result = match weight {
                // Encoded as bytes, the reply cannot carry the view: this actor is no longer spawned.
                Some(w) => execute_weight_on_shard(shard_id, w.as_ref(), msg.top_k, None, handle.reader.searcher())
                    .map(|(_, hits)| hits),
                None => Err("search: no Weight in envelope.local".into()),
            };

            if let Some(reply) = reply {
                match result {
                    Ok(hits) => reply.send(ShardSearchReply { results: hits }),
                    Err(e) => reply.send_err(ld_lucivy::LucivyError::SystemError(e)),
                }
            }
            ActorStatus::Continue
        },
        Priority::Critical,
    ));

    // Insert handler: (LucivyDocument, Option<PreTokenizedData>) in envelope.local
    actor.register(TypedHandler::<ShardInsertMsg, _>::new(
        |state, _msg, reply, local, _ctx| {
            let handle = state.get::<Arc<LucivyHandle>>().unwrap();
            let shard_id = *state.get::<usize>().unwrap();

            // Try (doc, pre_tokenized) tuple first (pipeline path),
            // then plain LucivyDocument (direct path / backward compat).
            let (doc, pre_tok) = if let Some(tuple) = local
                .and_then(|l| l.downcast::<(LucivyDocument, Option<PreTokenizedData>)>().ok())
            {
                (Some(tuple.0), tuple.1)
            } else {
                (None, None)
            };

            let _ = handle.ensure_writer();
            let result = match doc {
                Some(doc) => {
                    let mut guard = handle.writer.lock().unwrap();
                    match guard.as_mut() {
                        Some(writer) => {
                            let res = if let Some(pt) = pre_tok {
                                writer.add_document_pre_tokenized(doc, pt)
                            } else {
                                writer.add_document(doc)
                            };
                            res.map(|_| { handle.mark_written(); })
                                .map_err(|e| format!("insert shard_{shard_id}: {e}"))
                        }
                        None => Err(format!("shard_{shard_id} is closed")),
                    }
                }
                None => Err("insert: no LucivyDocument in envelope.local".into()),
            };

            if let Some(reply) = reply {
                match result {
                    Ok(()) => reply.send(ShardOkReply),
                    Err(e) => reply.send_err(ld_lucivy::LucivyError::SystemError(e)),
                }
            }
            ActorStatus::Continue
        },
    ));

    // Commit handler — runs writer.commit() on a pool task thread to avoid
    // cooperative wait inside this handler. The shard actor Suspends until
    // the task completes, then sends the reply from poll_idle.
    actor.register(TypedHandler::<ShardCommitMsg, _>::new(
        |state, msg, reply, _local, ctx| {
            let handle = state.get::<Arc<LucivyHandle>>().unwrap().clone();
            let shard_id = *state.get::<usize>().unwrap();
            let fast = msg.fast;

            // Submit the heavy commit work to a pool task thread.
            // writer.commit() internally does cooperative wait (flush_indexer,
            // segment_updater) — running it on a task thread keeps those waits
            // outside any actor handler.
            let scheduler = global_scheduler();
            let rx = scheduler.submit_task(Priority::Critical, move || -> Result<(), String> {
                handle.ensure_writer()?;
                let mut guard = handle.writer.lock().map_err(|_| "lock poisoned")?;
                if let Some(ref mut writer) = *guard {
                    if fast {
                        writer.commit_fast().map_err(|e| format!("commit_fast shard_{shard_id}: {e}"))?;
                    } else {
                        writer.commit().map_err(|e| format!("commit shard_{shard_id}: {e}"))?;
                    }
                }
                handle.mark_committed();
                handle.reader.reload().map_err(|e| format!("reload shard_{shard_id}: {e}"))?;
                Ok(())
            });

            // Suspend until the task completes.
            rx.set_resume(ctx.resume_handle());
            state.insert::<PendingShardCommit>(PendingShardCommit { rx: Some(rx), reply });
            ActorStatus::Suspend
        },
    ));

    // Delete handler: Term comes via envelope.local
    actor.register(TypedHandler::<ShardDeleteMsg, _>::new(
        |state, _msg, reply, local, _ctx| {
            let handle = state.get::<Arc<LucivyHandle>>().unwrap();
            let shard_id = *state.get::<usize>().unwrap();

            let term = local.and_then(|l| l.downcast::<Term>().ok()).map(|t| *t);

            let _ = handle.ensure_writer();
            let result = match term {
                Some(term) => {
                    let mut guard = handle.writer.lock().unwrap();
                    match guard.as_mut() {
                        Some(writer) => {
                            writer.delete_term(term);
                            handle.mark_written();
                            Ok(())
                        }
                        None => Err(format!("shard_{shard_id} is closed")),
                    }
                }
                None => Err("delete: no Term in envelope.local".into()),
            };

            if let Some(reply) = reply {
                match result {
                    Ok(()) => reply.send(ShardOkReply),
                    Err(e) => reply.send_err(ld_lucivy::LucivyError::SystemError(e)),
                }
            }
            ActorStatus::Continue
        },
    ));

    actor
}

/// Memory budget for one batch of shards in a search: `LUCIVY_SHARD_BATCH_BYTES`,
/// default 1 GB on wasm32 (no mmap, files read whole), unlimited elsewhere.
fn shard_batch_budget() -> usize {
    static BUDGET: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| {
        std::env::var("LUCIVY_SHARD_BATCH_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(if cfg!(target_arch = "wasm32") { 1 << 30 } else { usize::MAX })
    })
}

/// Largest index this build will hold whole in memory: `LUCIVY_RAM_INDEX_MAX`,
/// default 3 GB on wasm32, unlimited elsewhere.
///
/// WebAssembly addresses at most 4 GB (measured cap: 4 068 MB), and the index
/// is not the only tenant — the query's working set, the document store and
/// the runtime share the address space. The default was 2 GB, sized for a
/// page that also indexes (writer heap, merge buffers); measured on 25 August,
/// a page that has just indexed cannot serve at all — its first search fails
/// on a 10 MB allocation — while a page that only serves held a 2 600 MB
/// index over three panel passes. Serving is the case this limit is for.
fn ram_index_max() -> u64 {
    static MAX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LUCIVY_RAM_INDEX_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(if cfg!(target_arch = "wasm32") { 3 << 30 } else { u64::MAX })
    })
}

/// How an index is served: held whole, or streamed a batch of shards at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Residency {
    /// The index fits: one batch, nothing evicted, queries touch RAM only.
    /// This is what every native search does and what the browser did before
    /// bounded caching — the difference is that it is now a measured decision
    /// rather than an assumption that held until it did not.
    InMemory { index_bytes: u64 },
    /// The index does not fit: shards go through a memory budget, each batch
    /// read and released. Correct, and bound by storage reads, not by the CPU.
    Streaming { index_bytes: u64, batch_bytes: usize },
}

impl Residency {
    pub fn index_bytes(&self) -> u64 {
        match self {
            Residency::InMemory { index_bytes } | Residency::Streaming { index_bytes, .. } => *index_bytes,
        }
    }
    pub fn is_in_memory(&self) -> bool {
        matches!(self, Residency::InMemory { .. })
    }
}

/// Test door at the start of every resolution of search results (`node_ids_of`, `fetch_docs`, `search_with_docs`
/// between its search and its reads): a witness reloads the reader there, so that a result is read after the view it
/// was found in changed (ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`). Nothing outside a
/// build with the test doors.
#[inline]
fn door_before_resolving_results() {
    #[cfg(feature = "failpoints")]
    fail::fail_point!("ShardedHandle::before_resolving_results");
}

// ─── Search Result ──────────────────────────────────────────────────────────

/// Hit lists at least this long have their documents read in parallel by
/// `ShardedHandle::fetch_docs`; a top-10 stays a sequential loop.
pub const PARALLEL_FETCH_MIN_HITS: usize = 64;

/// A search result from a sharded search: score, shard index, document address,
/// and the view it was found in.
///
/// `doc_address` is a segment number and a document number **in the list of
/// segments of `view`**: in another view (after a commit, a merge, or another
/// search reloaded the reader) the same number is past the list or names
/// another segment. Read a result through [`ShardedHandle::view_of`] /
/// [`ShardedHandle::segment_id_of`], as `node_ids_of`, `fetch_docs` and
/// `search_with_docs` do (24 December 2026: they read it in the view of the
/// moment, and panicked or returned another document).
#[derive(Debug, Clone)]
pub struct ShardedSearchResult {
    pub score: f32,
    pub shard_id: usize,
    pub doc_address: DocAddress,
    /// The shard's `Searcher` the search ran on, shared (an `Arc`) by every
    /// result of that shard in one search. It keeps that view's segments
    /// open while the result lives. `None` for a result built by a caller:
    /// it is then read in the shard's view of the moment, as before.
    pub view: Option<ld_lucivy::Searcher>,
}

/// A search result with the document and highlights already resolved.
/// Returned by `search_with_docs()` — ready to serialize/display.
#[derive(Debug)]
pub struct SearchHit {
    pub score: f32,
    pub shard_id: usize,
    pub doc: ld_lucivy::LucivyDocument,
    pub highlights: std::collections::HashMap<String, Vec<[usize; 2]>>,
}

/// Wrapper for BinaryHeap ordering (min-heap by score for top-K).
pub(crate) struct ScoredEntry {
    pub score: f32,
    pub shard_id: usize,
    pub doc_address: DocAddress,
    /// Carried to the result, never compared.
    pub view: Option<ld_lucivy::Searcher>,
}

impl ScoredEntry {
    fn position(&self) -> (usize, u32, u32) {
        (self.shard_id, self.doc_address.segment_ord, self.doc_address.doc_id)
    }
}

impl PartialEq for ScoredEntry {
    fn eq(&self, other: &Self) -> bool {
        self.score == other.score && self.position() == other.position()
    }
}

impl Eq for ScoredEntry {}

impl PartialOrd for ScoredEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScoredEntry {
    /// Reversed on score (min-heap: the lowest score is evicted first) and
    /// deterministic on ties: equal scores order by (shard, segment, doc)
    /// ascending, so a merged ranking is reproducible and a search that
    /// visits fewer shards returns a subsequence of the full one.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .score
            .partial_cmp(&self.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| self.position().cmp(&other.position()))
    }
}

// ─── ShardedHandle ──────────────────────────────────────────────────────────

/// Sharded index: N `LucivyHandle` instances with token-aware routing.
///
/// Search is dispatched to N persistent `ShardSearchActor` instances via the
/// global scheduler. In multi-threaded mode, all shards are searched in parallel.
/// In WASM single-threaded mode, the scheduler processes them cooperatively.
pub struct ShardedHandle {
    pub(crate) shards: Vec<Arc<LucivyHandle>>,
    /// Pool of typed shard actors (key-routed by shard_id).
    shard_pool: luciole::Pool<ShardMsg>,
    pub(crate) router: Arc<Mutex<ShardRouter>>,
    /// Storage backend for root files and shard directories.
    pub(crate) storage: Box<dyn ShardStorage>,
    /// Schema (same across all shards).
    pub schema: Schema,
    /// Field map (same across all shards).
    pub field_map: Vec<(String, Field)>,
    /// Original config.
    pub config: SchemaConfig,
    /// True if deletes happened since last resync.
    pub(crate) has_deletes: AtomicBool,
    /// Set by `close()`: the actor pools are stopped, every entry point
    /// answers with an error instead of queueing on a dead actor.
    closed: AtomicBool,
    /// Text field IDs (for tokenization at add_document).
    text_fields: Vec<Field>,
    /// On-disk bytes per shard, keyed by its segment list (see `shard_bytes`).
    shard_bytes_cache: Mutex<std::collections::HashMap<usize, (Vec<(String, u32)>, u64, usize, usize)>>,
    /// A served snapshot (`open_snapshot`): nothing may be written, and
    /// `close()` has nothing to commit or persist — it only stops the actors.
    pub(crate) read_only: bool,
    /// Whether the last search hit the per-segment match cap on any segment
    /// (`LUCIVY_MAX_MATCHES_PER_SEGMENT`): its answer was incomplete there.
    /// One flag per handle: a concurrent search on the same handle can
    /// overwrite it. See `last_search_truncated`.
    last_search_truncated: AtomicBool,
    /// Pipeline: reader pool (typed, round-robin).
    reader_pool: luciole::Pool<ReaderMsg>,
    /// Pipeline: single router actor (typed).
    router_ref: luciole::ActorRef<RouterMsg>,
    /// Streaming pipeline topology for structured drain.
    pipeline: Arc<luciole::StreamDag>,
}

/// Spawn N GenericActors (one per shard) in the global scheduler.
#[allow(dead_code)]
fn spawn_shard_actors(
    shards: &[Arc<LucivyHandle>],
) -> Vec<ActorRef<Envelope>> {
    let scheduler = global_scheduler();
    let mut actors = Vec::with_capacity(shards.len());

    for (shard_id, handle) in shards.iter().enumerate() {
        let actor = create_shard_actor(shard_id, Arc::clone(handle));
        let (mb, mut actor_ref) = mailbox::<Envelope>(64);
        scheduler.spawn(actor, mb, &mut actor_ref, 64);
        actors.push(actor_ref);
    }

    actors
}

/// Spawn pipeline actors: N ReaderActors + 1 RouterActor.
///
/// ReaderActors tokenize+hash in parallel, RouterActor routes sequentially.
#[allow(dead_code)]
fn spawn_pipeline_actors(
    schema: &Schema,
    text_fields: &[Field],
    index: &Index,
    router: &Arc<Mutex<ShardRouter>>,
    shard_actors: &[ActorRef<Envelope>],
    num_readers: usize,
) -> (Vec<ActorRef<Envelope>>, ActorRef<Envelope>) {
    let scheduler = global_scheduler();

    // Spawn router actor first (readers need its ActorRef).
    let router_generic = create_router_actor(
        Arc::clone(router),
        shard_actors.to_vec(),
    );
    let (router_mb, mut router_ref) = mailbox::<Envelope>(256);
    scheduler.spawn(router_generic, router_mb, &mut router_ref, 256);

    // Build shared reader context.
    let ctx = Arc::new(ReaderContext {
        schema: schema.clone(),
        text_fields: text_fields.to_vec(),
        tokenizer_manager: index.tokenizers().clone(),
        router_actor: router_ref.clone(),
    });

    // Spawn reader actors.
    let mut reader_refs = Vec::with_capacity(num_readers);
    for _ in 0..num_readers {
        let reader = create_reader_actor(Arc::clone(&ctx));
        let (mb, mut r) = mailbox::<Envelope>(128);
        scheduler.spawn(reader, mb, &mut r, 128);
        reader_refs.push(r);
    }

    (reader_refs, router_ref)
}

/// Build the ingestion pipeline topology: readers → router → shards.
fn build_pipeline(
    reader_pool: &luciole::Pool<ReaderMsg>,
    router_ref: &luciole::ActorRef<RouterMsg>,
    shard_pool: &luciole::Pool<ShardMsg>,
    num_readers: usize,
    num_shards: usize,
) -> Arc<luciole::StreamDag> {
    let mut pipeline = luciole::StreamDag::new("ingestion");
    pipeline.add_stage("readers", reader_pool.clone(), num_readers);
    pipeline.add_stage("router", router_ref.clone(), 1);
    pipeline.add_stage("shards", shard_pool.clone(), num_shards);
    pipeline.connect("readers", "router");
    pipeline.connect("router", "shards");
    Arc::new(pipeline)
}

/// Extract text field IDs from the schema (for automatic tokenization at add_document).
fn find_text_fields(schema: &Schema) -> Vec<Field> {
    schema
        .fields()
        .filter_map(|(field, entry)| {
            if entry.name() == NODE_ID_FIELD {
                return None;
            }
            match entry.field_type() {
                FieldType::Str(opts) if opts.get_indexing_options().is_some() => Some(field),
                _ => None,
            }
        })
        .collect()
}

impl ShardedHandle {
    /// Create a new sharded index on the filesystem.
    pub fn create(base_path: &str, config: &SchemaConfig) -> Result<Self, String> {
        let storage = FsShardStorage::new(base_path)?;
        Self::create_with_storage(Box::new(storage), config)
    }

    /// Open an existing sharded index from the filesystem.
    pub fn open(base_path: &str) -> Result<Self, String> {
        let storage = FsShardStorage::new(base_path)?;
        Self::open_with_storage(Box::new(storage))
    }

    /// Serve a LUCE snapshot held in memory, without extracting it.
    ///
    /// `import_from_snapshot` writes every file out, so the blob and the files
    /// exist at once — 4.6 GB to open a 2.3 GB index, against the 4 GB
    /// WebAssembly can address. Here the blob is the index: readers get slices
    /// of it, so the memory cost is the blob's own length, known before it is
    /// read. Read-only, by construction: a snapshot cannot be indexed into.
    pub fn open_snapshot(blob: ld_lucivy::directory::OwnedBytes) -> Result<Self, String> {
        let storage = crate::snapshot_directory::SnapshotShardStorage::open(blob)?;
        let mut handle = Self::open_with_storage(Box::new(storage))?;
        handle.read_only = true;
        Ok(handle)
    }

    /// Whether this handle serves a snapshot: writes are refused up front
    /// (`add_document`, `commit`, `compact`, `delete_by_node_id`) instead of
    /// being buffered and failing at the next commit.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Whether the last search on this handle was truncated on at least one
    /// segment by `LUCIVY_MAX_MATCHES_PER_SEGMENT` (4 M native, 20 k wasm;
    /// `0` disables it): a one-letter query over a large corpus, typically.
    /// The hits returned are real; some documents were never looked at.
    pub fn last_search_truncated(&self) -> bool {
        self.last_search_truncated.load(Ordering::Relaxed)
    }

    fn ensure_writable(&self) -> Result<(), String> {
        if self.read_only {
            return Err("this index serves a snapshot and is read-only: create or open a writable \
                        index to add, delete or commit".into());
        }
        Ok(())
    }

    /// Create a new sharded index with a custom storage backend.
    ///
    /// Use this for BlobStore-backed indexes, in-memory indexes, etc.
    pub fn create_with_storage(
        storage: Box<dyn ShardStorage>,
        config: &SchemaConfig,
    ) -> Result<Self, String> {
        let num_shards = config.shards.unwrap_or(1);
        if num_shards == 0 {
            return Err("shards must be >= 1".into());
        }

        // Save shard config at root level.
        let config_json = serde_json::to_string(config)
            .map_err(|e| format!("cannot serialize shard config: {e}"))?;
        storage.write_root_file(SHARD_CONFIG_FILE, config_json.as_bytes())?;

        // Create each shard handle.
        let mut shards = Vec::with_capacity(num_shards);
        for i in 0..num_shards {
            let handle = storage.create_shard_handle(i, config)?;
            shards.push(Arc::new(handle));
        }

        let schema = shards[0].schema.clone();
        let field_map = shards[0].field_map.clone();
        let text_fields = find_text_fields(&schema);
        let df_threshold = config.df_threshold.unwrap_or(5000);
        let balance_weight = config.balance_weight.unwrap_or(0.2);
        let router = Arc::new(Mutex::new(
            ShardRouter::with_options(num_shards, df_threshold, balance_weight),
        ));
        let shard_pool = spawn_shard_pool(&shards);

        // Pipeline: N readers → 1 router → shard pool
        let num_readers = num_shards.max(2);
        let router_ref = spawn_router(Arc::clone(&router), shard_pool.clone());
        let reader_pool = spawn_reader_pool(
            &schema, &text_fields,
            shards[0].index.tokenizers(),
            router_ref.clone(),
            num_readers,
        );

        let pipeline = build_pipeline(&reader_pool, &router_ref, &shard_pool, num_readers, num_shards);

        Ok(Self {
            shards,
            shard_pool,
            router,
            storage,
            schema,
            field_map,
            config: config.clone(),
            has_deletes: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            text_fields,
            shard_bytes_cache: Mutex::new(std::collections::HashMap::new()),
            read_only: false,
            last_search_truncated: AtomicBool::new(false),
            reader_pool,
            router_ref,
            pipeline,
        })
    }

    /// Open an existing sharded index with a custom storage backend.
    pub fn open_with_storage(storage: Box<dyn ShardStorage>) -> Result<Self, String> {
        // **A process died with deferred writes not synced** (lucivy 4.7.0): the marker says so; everything under the
        // root is synced before this writer builds anything on it, so that its next durable point names synced files.
        if let Some(root) = storage.local_root() {
            if root.join(ld_lucivy::directory::deferred_sync::UNSYNCED_MARKER).exists() {
                let n = ld_lucivy::directory::deferred_sync::sync_everything_under(&root)
                    .map_err(|e| format!("cannot sync the writes a dead process deferred: {e}"))?;
                eprintln!("[lucivy] {}: a process died with writes not synced; {n} files synced at the opening", root.display());
            }
        }
        // Read shard config.
        let config_data = storage.read_root_file(SHARD_CONFIG_FILE)?;
        // Stored config: tolerate keys written by other versions of the struct.
        let config = SchemaConfig::from_stored_json(&config_data)
            .map_err(|e| format!("cannot parse shard config: {e}"))?;

        let num_shards = config.shards.unwrap_or(1);

        // Read shard router state if available.
        let router_inner = if storage.root_file_exists(SHARD_STATS_FILE) {
            let stats_data = storage.read_root_file(SHARD_STATS_FILE)?;
            ShardRouter::from_bytes(&stats_data)?
        } else {
            let df_threshold = config.df_threshold.unwrap_or(5000);
            let balance_weight = config.balance_weight.unwrap_or(0.2);
            ShardRouter::with_options(num_shards, df_threshold, balance_weight)
        };
        let router = Arc::new(Mutex::new(router_inner));

        // Open each shard handle.
        let mut shards = Vec::with_capacity(num_shards);
        for i in 0..num_shards {
            let handle = storage.open_shard_handle(i)?;
            shards.push(Arc::new(handle));
        }

        let schema = shards[0].schema.clone();
        let field_map = shards[0].field_map.clone();
        let text_fields = find_text_fields(&schema);
        let shard_pool = spawn_shard_pool(&shards);

        let num_readers = num_shards.max(2);
        let router_ref = spawn_router(Arc::clone(&router), shard_pool.clone());
        let reader_pool = spawn_reader_pool(
            &schema, &text_fields,
            shards[0].index.tokenizers(),
            router_ref.clone(),
            num_readers,
        );

        let pipeline = build_pipeline(&reader_pool, &router_ref, &shard_pool, num_readers, num_shards);

        Ok(Self {
            shards,
            shard_pool,
            router,
            storage,
            schema,
            field_map,
            config,
            has_deletes: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            text_fields,
            shard_bytes_cache: Mutex::new(std::collections::HashMap::new()),
            read_only: false,
            last_search_truncated: AtomicBool::new(false),
            reader_pool,
            router_ref,
            pipeline,
        })
    }

    /// Add a document via the ingestion pipeline (non-blocking).
    ///
    /// For multi-shard: sends to ReaderActor (round-robin) for parallel tokenization,
    /// then RouterActor routes to the right shard.
    /// For single-shard: direct path (tokenize + send to shard, no pipeline overhead).
    /// Make sure the document carries `node_id` in its `_node_id` field.
    ///
    /// The id given to `add_document` feeds the router; the field is what
    /// search results, `search_filtered` and `delete_by_node_id` read back.
    /// Forgetting the field used to "work" — until hits resolved to id 0 and
    /// filters matched nothing — so it is stamped here, and a document that
    /// already carries a DIFFERENT id is refused as a caller bug.
    fn stamp_node_id(&self, doc: &mut LucivyDocument, node_id: u64) -> Result<(), String> {
        use ld_lucivy::schema::document::Value;
        let Some(nid_f) = self.field(NODE_ID_FIELD) else {
            return Err(format!("schema has no {NODE_ID_FIELD} field"));
        };
        if let Some((_, v)) = doc.field_values().find(|(f, _)| *f == nid_f) {
            return match v.as_value().as_u64() {
                Some(e) if e == node_id => Ok(()),
                other => Err(format!(
                    "document carries {NODE_ID_FIELD}={other:?} but add_document was called                      with node_id={node_id}; pass the same id, or leave the field out —                      it is stamped automatically")),
            };
        }
        doc.add_u64(nid_f, node_id);
        Ok(())
    }

    /// Build a document from named fields and add it — no `Field` lookups,
    /// no `_node_id` to remember. `fields` must be a JSON object; values are
    /// checked against the schema (`text` wants a string, `u64` a number…)
    /// and an unknown name says which fields exist instead of guessing.
    ///
    /// ```ignore
    /// handle.add_document_json(42, &serde_json::json!({
    ///     "title": "spin_lock", "content": "…", "stars": 5
    /// }))?;
    /// ```
    /// The index is uncommitted from the moment a change is accepted, not from
    /// the moment a shard actor gets to it: the actor marks its own shard when
    /// it writes, but an export right after `add` could slip in between and
    /// see nothing pending. Every shard is marked (the router decides later
    /// which one takes the document); `commit` clears them all.
    fn mark_uncommitted(&self) {
        for shard in &self.shards {
            shard.mark_uncommitted();
        }
    }

    pub fn add_document_json(&self, node_id: u64, fields: &serde_json::Value) -> Result<(), String> {
        let obj = fields.as_object()
            .ok_or_else(|| format!("fields must be a JSON object, got: {fields}"))?;
        let mut doc = LucivyDocument::new();
        for (name, value) in obj {
            self.add_field_value(&mut doc, name, value)?;
        }
        self.add_document(doc, node_id)
    }

    /// One named field into `doc`, typed by the schema.
    fn add_field_value(
        &self,
        doc: &mut LucivyDocument,
        field_name: &str,
        value: &serde_json::Value,
    ) -> Result<(), String> {
        use ld_lucivy::schema::FieldType;
        let field = self.field(field_name).ok_or_else(|| {
            let known: Vec<&str> = self.field_map.iter()
                .map(|(n, _)| n.as_str())
                .filter(|n| *n != NODE_ID_FIELD)
                .collect();
            format!("unknown field {field_name:?} — schema fields: {known:?}")
        })?;
        match self.schema.get_field_entry(field).field_type() {
            FieldType::Str(_) => {
                let text = value.as_str()
                    .ok_or_else(|| format!("field {field_name:?} is text, got: {value}"))?;
                doc.add_text(field, text);
            }
            FieldType::U64(_) => {
                let v = value.as_u64()
                    .ok_or_else(|| format!("field {field_name:?} is u64, got: {value}"))?;
                doc.add_u64(field, v);
            }
            FieldType::I64(_) => {
                let v = value.as_i64()
                    .ok_or_else(|| format!("field {field_name:?} is i64, got: {value}"))?;
                doc.add_i64(field, v);
            }
            FieldType::F64(_) => {
                let v = value.as_f64()
                    .ok_or_else(|| format!("field {field_name:?} is f64, got: {value}"))?;
                doc.add_f64(field, v);
            }
            other => return Err(format!("field {field_name:?}: unsupported type {other:?}")),
        }
        Ok(())
    }

    pub fn add_document(&self, mut doc: LucivyDocument, node_id: u64) -> Result<(), String> {
        self.ensure_open()?;
        self.ensure_writable()?;
        self.mark_uncommitted();
        // Back-pressure on the caller's thread: no more documents queued than
        // the indexers can absorb without starting builds the address space
        // cannot hold (see the engine's `wait_docs_capacity`). The pipeline
        // behind this call is all actors, which must not block.
        ld_lucivy::indexer::wait_docs_capacity(1);
        self.stamp_node_id(&mut doc, node_id)?;
        if self.shards.len() == 1 {
            // Direct path: no pipeline overhead for single shard.
            let hashes = extract_token_hashes_from(
                &doc, &self.schema, &self.text_fields, self.shards[0].index.tokenizers(),
            );
            self.route_and_send(doc, node_id, &hashes)?;
            return Ok(());
        }
        self.reader_pool
            .send(ReaderMsg::Tokenize { doc, node_id })
            .map_err(|_| "reader actor channel closed".to_string())
    }

    /// Add a batch of documents via the ingestion pipeline.
    ///
    /// Splits the batch into N sub-batches (one per ReaderActor) for parallel
    /// tokenization. Each sub-batch is a single message — much less overhead
    /// than N individual add_document calls.
    pub fn add_documents(&self, docs: Vec<(LucivyDocument, u64)>) -> Result<(), String> {
        self.ensure_writable()?;
        ld_lucivy::indexer::wait_docs_capacity(docs.len());
        let mut docs = docs;
        for (doc, node_id) in &mut docs {
            self.stamp_node_id(doc, *node_id)?;
        }
        let n = self.reader_pool.len();
        let mut batches: Vec<Vec<(LucivyDocument, u64)>> = (0..n).map(|_| Vec::new()).collect();
        for (i, doc) in docs.into_iter().enumerate() {
            batches[i % n].push(doc);
        }
        for (i, batch) in batches.into_iter().enumerate() {
            if batch.is_empty() { continue; }
            self.reader_pool.worker(i)
                .send(ReaderMsg::Batch { docs: batch })
                .map_err(|_| "reader actor channel closed".to_string())?;
        }
        Ok(())
    }

    /// Add a document with pre-computed token hashes (bypasses reader actors).
    pub fn add_document_with_hashes(
        &self,
        mut doc: LucivyDocument,
        node_id: u64,
        token_hashes: &[u64],
    ) -> Result<usize, String> {
        self.ensure_writable()?;
        ld_lucivy::indexer::wait_docs_capacity(1);
        self.stamp_node_id(&mut doc, node_id)?;
        self.route_and_send(doc, node_id, token_hashes)
    }

    /// Route a document to a shard and send it to the shard actor (direct path).
    fn route_and_send(
        &self,
        doc: LucivyDocument,
        node_id: u64,
        token_hashes: &[u64],
    ) -> Result<usize, String> {
        let shard_id = {
            let mut router = self.router.lock().map_err(|_| "router lock poisoned")?;
            let sid = router.route(token_hashes);
            router.record_node_id(node_id, sid);
            sid
        };

        self.shard_pool.send_to(shard_id, ShardMsg::Insert {
            doc,
            pre_tokenized: None,
        }).map_err(|_| format!("shard_{shard_id} actor channel closed"))?;

        Ok(shard_id)
    }

    /// Drain all pipeline actors: wait for readers then router to finish pending work.
    fn ensure_open(&self) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            Err("handle is closed".to_string())
        } else {
            Ok(())
        }
    }

    pub(crate) fn drain_pipeline(&self) {
        self.reader_pool.drain("drain_readers");
        self.router_ref.request(
            |r| RouterMsg::Drain(luciole::DrainMsg(r)),
            "drain_router",
        ).ok();
        self.shard_pool.drain("drain_shards");
    }

    /// Search all shards in parallel and merge top-K results.
    ///
    /// Scatter-gather: builds the query Weight ONCE with global BM25 stats
    /// (aggregated across all shards), then dispatches the pre-compiled Weight
    /// to each shard actor. Each actor just scores its local segments.
    ///
    /// Returns results sorted by descending score.
    pub fn search(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
    ) -> Result<Vec<ShardedSearchResult>, String> {
        self.search_internal(query_config, top_k, highlight_sink, None, None)
    }

    /// Shard dictionary: wait for the background fold of the last commit's
    /// texts on every shard, and reload the readers whose dictionary it
    /// swapped, so that a search walks the settled generations and never the
    /// pending pairs — its cost never depends on when it runs. Off with
    /// `dictionary_wait: false` in the schema config or `LUCIVY_DICT_WAIT=0`.
    pub fn wait_dictionary_folds(&self) {
        for shard in &self.shards {
            shard.wait_dictionary_fold();
        }
    }

    /// `wait_dictionary_folds`, each wait bounded (`LucivyHandle::try_wait_dictionary_fold`): the first shard whose
    /// fold still runs past the bound is an error, naming the shard.
    pub fn try_wait_dictionary_folds(&self) -> Result<(), String> {
        for (i, shard) in self.shards.iter().enumerate() {
            shard.try_wait_dictionary_fold().map_err(|e| format!("shard_{i}: {e}"))?;
        }
        Ok(())
    }

    /// Honest warnings for a query across all shards — see
    /// `LucivyHandle::query_warnings`. Pure, runs nothing.
    pub fn query_warnings(&self, query_config: &QueryConfig) -> Vec<String> {
        let mut w = crate::warnings::query_warnings(query_config);
        let versions: Vec<Option<u8>> = self.shards.iter().flat_map(|s| s.sfx_versions()).collect();
        w.extend(crate::warnings::index_warnings(&versions));
        w
    }

    /// Search with node_id filter (only return docs whose _node_id is in allowed_ids).
    pub fn search_filtered(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
        allowed_ids: HashSet<u64>,
    ) -> Result<Vec<ShardedSearchResult>, String> {
        self.search_internal(query_config, top_k, highlight_sink, Some(Arc::new(allowed_ids)), None)
    }

    /// One search, plus the highlight repair pass when the sink overflowed.
    ///
    /// Scorers record the spans of every document they verify, not only of
    /// the top-k returned — a one-letter query over a large corpus produces
    /// tens of millions of spans, which is what took a 4 GB WebAssembly heap
    /// down. The sink is capped (`LUCIVY_HIGHLIGHT_SPAN_CAP`); when it reports
    /// an overflow the search runs again restricted to the ids it just
    /// returned, into the emptied sink. Scores and ordering are those of the
    /// first pass; the second one only fills the highlights, and the filter
    /// makes it verify — and record — those documents alone.
    fn search_internal(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
        filter: Option<Arc<HashSet<u64>>>,
        global_stats: Option<Arc<crate::bm25_global::ExportableStats>>,
    ) -> Result<Vec<ShardedSearchResult>, String> {
        self.try_wait_dictionary_folds()?;
        // One view per shard for the whole search, its repair pass included: prepared and run in the same segments.
        let views = self.search_views()?;
        let results = self.search_once(query_config, top_k, highlight_sink.clone(), filter.clone(), global_stats.clone(), &views)?;
        let Some(sink) = highlight_sink else { return Ok(results) };
        if !sink.overflowed() || results.is_empty() {
            return Ok(results);
        }
        // With a caller-supplied filter the second pass would be the same
        // search: the cap is smaller than the top-k's own spans. Leave the
        // partial highlights rather than loop.
        if filter.is_some() {
            if std::env::var("LUCIVY_VERBOSE").is_ok() {
                eprintln!("[search] highlight sink overflowed on a filtered search; highlights incomplete");
            }
            return Ok(results);
        }
        let mut ids: HashSet<u64> = HashSet::with_capacity(results.len());
        for r in &results {
            // In the view of the first pass, where these addresses were found.
            let view = self.view_of(r)?;
            let seg_reader = Self::segment_in_view(&view, r)?;
            let column = seg_reader.fast_fields().u64(NODE_ID_FIELD)
                .map_err(|e| format!("node_id fast field: {e}"))?;
            if let Some(id) = column.first(r.doc_address.doc_id) {
                ids.insert(id);
            }
        }
        if std::env::var("LUCIVY_VERBOSE").is_ok() {
            eprintln!("[search] highlight sink overflowed ({} spans); repairing for {} documents",
                sink.span_count(), ids.len());
        }
        sink.clear();
        // The same views as the first pass: its highlights are filed under the segments its results cite.
        let _ = self.search_once(query_config, top_k, Some(sink), Some(Arc::new(ids)), global_stats, &views)?;
        Ok(results)
    }

    /// The views of a search, one per shard, taken once at its start: the pipeline drained and the uncommitted
    /// shards committed first (what the search DAG's `drain` and `flush` nodes do, which then find nothing left),
    /// so that the views hold every document added before the search. The prescan, the statistics, the weight and
    /// its run on every shard read these, and the results keep them (25 December 2026, ticket
    /// `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne`, the section on the preparation).
    fn search_views(&self) -> Result<Vec<ld_lucivy::Searcher>, String> {
        self.ensure_open()?;
        self.pipeline.drain();
        for i in 0..self.shard_pool.len() {
            if self.shards[i].has_uncommitted() {
                // A refused commit is the search's error (28 December 2026): run on the view of before, it would miss
                // the documents added before it, and say nothing.
                match self.shard_pool.worker(i).request(
                    |r| ShardMsg::Commit { fast: false, reply: r },
                    "flush_shard",
                ) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) | Err(e) => {
                        return Err(format!("shard_{i}: the writes added before the search could not be committed: {e}"))
                    }
                }
            }
        }
        Ok(self.shards.iter().map(|s| s.reader.searcher()).collect())
    }

    /// Record the `truncated` metric the DAG's build_weight node emits.
    fn note_truncated(&self, result: &luciole::DagResult) {
        let hit = result.get("build_weight")
            .map(|r| r.metrics.iter().any(|(k, v)| k == "truncated" && *v > 0.0))
            .unwrap_or(false);
        if hit {
            self.last_search_truncated.store(true, Ordering::Relaxed);
        }
    }

    fn search_once(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
        filter: Option<Arc<HashSet<u64>>>,
        global_stats: Option<Arc<crate::bm25_global::ExportableStats>>,
        views: &[ld_lucivy::Searcher],
    ) -> Result<Vec<ShardedSearchResult>, String> {
        use crate::search_dag::{DagOpts, ShardFilter};
        self.ensure_open()?;
        self.last_search_truncated.store(false, Ordering::Relaxed);
        // A pre-filtered search goes only to the shards holding the allowed
        // ids, each with its own share — the router knows where every id
        // was inserted. An id it never saw sends the whole set everywhere.
        let shard_filter = match filter {
            None => ShardFilter::None,
            Some(set) if set.is_empty() => return Ok(Vec::new()),
            Some(set) => {
                let router = self.router.lock().map_err(|_| "router lock poisoned")?;
                let mut groups: Vec<HashSet<u64>> = vec![HashSet::new(); self.shards.len()];
                let mut all_known = true;
                for &id in set.iter() {
                    match router.shard_for_node_id(id) {
                        Some(sid) if sid < groups.len() => {
                            groups[sid].insert(id);
                        }
                        _ => {
                            all_known = false;
                            break;
                        }
                    }
                }
                drop(router);
                if all_known {
                    if groups.iter().all(HashSet::is_empty) {
                        return Ok(Vec::new());
                    }
                    ShardFilter::PerShard(
                        groups
                            .into_iter()
                            .map(|g| (!g.is_empty()).then(|| Arc::new(g)))
                            .collect(),
                    )
                } else {
                    ShardFilter::All(set)
                }
            }
        };
        // ── Streaming the shards through a memory budget ───────────────
        //
        // Without mmap (WASM: files are read whole into a bounded cache), a
        // query over every shard materialises more than the cache holds and
        // evicts what it just read. Instead the shards go through in
        // batches sized by `LUCIVY_SHARD_BATCH_BYTES`: a batch is read once,
        // searched in parallel with everything in RAM, merged into the
        // running top-k, then released before the next one. Scores are
        // identical whatever the batching: the BM25 statistics come from
        // every shard (`AggregatedBm25StatsOwned` over all searchers) and the
        // ordering is the deterministic one of `ScoredEntry`. Native keeps
        // the default budget of "everything": one batch, the exact path
        // below, no eviction calls.
        // An index that fits in memory is served the way it was before
        // bounded caching existed: one batch, nothing evicted, everything
        // resident after the first touch. Batching is the answer to an index
        // that does not fit, not a tax on every index.
        let budget = match self.residency() {
            Residency::InMemory { .. } => usize::MAX,
            Residency::Streaming { batch_bytes, .. } => batch_bytes,
        };
        let batches = if budget == usize::MAX || self.shards.len() <= 1 {
            Vec::new()
        } else {
            let active: Vec<usize> = match &shard_filter {
                ShardFilter::None | ShardFilter::All(_) => (0..self.shards.len()).collect(),
                ShardFilter::PerShard(per) => per.iter().enumerate()
                    .filter_map(|(i, f)| f.as_ref().map(|_| i)).collect(),
                ShardFilter::Subset(ids) => ids.clone(),
            };
            self.batches_by_bytes(&active, budget)
        };
        if batches.len() <= 1 {
            let mut dag = crate::search_dag::build_search_dag(
                &self.shards,
                &self.shard_pool,
                &self.pipeline,
                &self.schema,
                query_config,
                top_k,
                highlight_sink,
                shard_filter,
                DagOpts { prescanned: false, global_stats, views: views.to_vec() },
            )?;

            let mut result = luciole::execute_dag(&mut dag, None)
                .map_err(|e| format!("search DAG: {e}"))?;
            self.note_truncated(&result);

            return result.take_output::<Vec<ShardedSearchResult>>("output", "results")
                .ok_or_else(|| "search DAG: no results from output node".to_string());
        }

        let verbose = std::env::var("LUCIVY_VERBOSE").is_ok();
        // Pass 1 — prescan, batch by batch: the query reads the sidecars of
        // the batch's segments and keeps their doc lists; the files are then
        // released. The weight compiled afterwards sees every shard, so
        // the scores are the ones of a one-batch search.
        let mut query = crate::query::build_query(
            query_config, &self.schema, &self.shards[0].index, highlight_sink.clone(),
        )?;
        for (b, batch) in batches.iter().enumerate() {
            let t = std::time::Instant::now();
            // The batch's v3 segments, restricted to the shard's allowed ids
            // when the search is filtered (same readers pass 2 will search).
            let mut owned: Vec<ld_lucivy::SegmentReader> = Vec::new();
            for &i in batch.iter() {
                let allowed: Option<Arc<HashSet<u64>>> = match &shard_filter {
                    ShardFilter::All(set) => Some(Arc::clone(set)),
                    ShardFilter::PerShard(per) => per.get(i).cloned().flatten(),
                    _ => None,
                };
                // The search's view of the shard, the one pass 2 runs the weight in.
                for seg in views[i].segment_readers() {
                    let Some(field) = seg.sfx_fields().next() else { continue };
                    if seg.sfx_file(field)
                        .and_then(ld_lucivy::suffix_fst::section_file::detect_sfx_version_of)
                        != Some(3) { continue; }
                    owned.push(match &allowed {
                        Some(ids) => crate::sharded_handle::filtered_segment_reader(seg, ids)?,
                        None => seg.clone(),
                    });
                }
            }
            let refs: Vec<&ld_lucivy::SegmentReader> = owned.iter().collect();
            query.prescan_segments_more(&refs).map_err(|e| format!("prescan batch {b}: {e}"))?;
            let names: std::collections::HashSet<std::ffi::OsString> = batch.iter()
                .flat_map(|&i| self.shard_file_names(i))
                .collect();
            let evicted = crate::directory::evict_cached_files_named(&names);
            if verbose {
                eprintln!("[search] prescan batch {}/{}: shards {:?}, {} segments, {evicted} files released in {:.0}ms",
                    b + 1, batches.len(), batch, refs.len(), t.elapsed().as_secs_f64() * 1e3);
            }
        }
        // Pass 2 — search, batch by batch, with the fully prescanned query.
        let mut heap: std::collections::BinaryHeap<ScoredEntry> =
            std::collections::BinaryHeap::with_capacity(top_k + 1);
        for (b, batch) in batches.iter().enumerate() {
            let batch_filter = match &shard_filter {
                ShardFilter::None => ShardFilter::Subset(batch.clone()),
                ShardFilter::All(set) => ShardFilter::PerShard(
                    (0..self.shards.len())
                        .map(|i| batch.contains(&i).then(|| Arc::clone(set)))
                        .collect(),
                ),
                ShardFilter::PerShard(per) => ShardFilter::PerShard(
                    per.iter().enumerate()
                        .map(|(i, f)| if batch.contains(&i) { f.clone() } else { None })
                        .collect(),
                ),
                ShardFilter::Subset(_) => ShardFilter::Subset(batch.clone()),
            };
            let t = std::time::Instant::now();
            let mut dag = crate::search_dag::build_search_dag_with_query(
                &self.shards,
                &self.shard_pool,
                &self.pipeline,
                top_k,
                batch_filter,
                query.box_clone(),
                DagOpts { prescanned: true, global_stats: global_stats.clone(), views: views.to_vec() },
            )?;
            let mut result = luciole::execute_dag(&mut dag, None)
                .map_err(|e| format!("search DAG (batch {b}): {e}"))?;
            self.note_truncated(&result);
            let partial = result.take_output::<Vec<ShardedSearchResult>>("output", "results")
                .ok_or_else(|| "search DAG: no results from output node".to_string())?;
            let found = partial.len();
            for r in partial {
                heap.push(ScoredEntry { score: r.score, shard_id: r.shard_id, doc_address: r.doc_address, view: r.view });
                if heap.len() > top_k { heap.pop(); }
            }
            if verbose {
                eprintln!("[search] batch {}/{}: shards {:?}, {found} hits in {:.0}ms",
                    b + 1, batches.len(), batch, t.elapsed().as_secs_f64() * 1e3);
            }
        }
        // `ScoredEntry`'s Ord is already reversed on score (min-heap), so
        // ascending Ord is best first, with the deterministic tie order —
        // the same `into_sorted_vec()` `MergeResultsNode` uses. A
        // `sort_by(|a, b| b.cmp(a))` on top of that reversal put the
        // weakest hits first.
        let merged: Vec<ScoredEntry> = heap.into_sorted_vec();
        Ok(merged.into_iter().map(|e| ShardedSearchResult {
            score: e.score, shard_id: e.shard_id, doc_address: e.doc_address, view: e.view,
        }).collect())
    }

    /// Group `shards` into batches whose on-disk bytes stay under `budget`
    /// (a shard larger than the budget forms a batch of its own).
    fn batches_by_bytes(&self, shards: &[usize], budget: usize) -> Vec<Vec<usize>> {
        let mut batches: Vec<Vec<usize>> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let mut current_bytes = 0u64;
        for &i in shards {
            let bytes = self.shard_bytes_checked(i).0;
            if !current.is_empty() && current_bytes + bytes > budget as u64 {
                batches.push(std::mem::take(&mut current));
                current_bytes = 0;
            }
            current.push(i);
            current_bytes += bytes;
        }
        if !current.is_empty() { batches.push(current); }
        batches
    }

    /// File names of every searchable segment of a shard (relative names,
    /// unique across shards thanks to the segment id).
    fn shard_file_names(&self, shard: usize) -> Vec<std::ffi::OsString> {
        let Some(h) = self.shards.get(shard) else { return Vec::new() };
        let sfx_version = h.index.settings().sfx_version;
        let skip_derived = h.index.settings().skips_derived_files();
        let dict_files = h.index.load_metas().map(|m| m.dictionary_files()).unwrap_or_default();
        h.index.searchable_segment_metas().map(|metas| {
            metas.iter().flat_map(|m| m.list_files_for(sfx_version, skip_derived))
                .chain(dict_files)
                .filter_map(|p| p.file_name().map(|n| n.to_os_string())).collect()
        }).unwrap_or_default()
    }

    /// On-disk bytes of a shard's searchable segments (lazy handles: a
    /// stat per file, nothing read).
    /// Bytes of one shard's searchable segments, with how many of the files
    /// its metas name could actually be opened.
    ///
    /// A segment's meta lists files that may legitimately not be there (a
    /// component a field does not carry) and files that are there but not yet
    /// reachable — right after a reload the OPFS mount can still be settling,
    /// and every `open_read` fails. The two look identical from here, so the
    /// count is only trustworthy when nothing was missing; that is what the
    /// caller memoizes on.
    pub fn shard_bytes_and_files(&self, shard: usize) -> (u64, usize, usize) {
        let Some(h) = self.shards.get(shard) else { return (0, 0, 0) };
        let Ok(metas) = h.index.searchable_segment_metas() else { return (0, 0, 0) };
        let dir = h.index.directory();
        let sfx_version = h.index.settings().sfx_version;
        let skip_derived = h.index.settings().skips_derived_files();
        // The shard dictionary's generations count with the segments.
        let dict_files = h.index.load_metas().map(|m| m.dictionary_files()).unwrap_or_default();
        let (mut bytes, mut opened, mut listed) = (0u64, 0usize, 0usize);
        for p in metas.iter().flat_map(|m| m.list_files_for(sfx_version, skip_derived)).chain(dict_files) {
            listed += 1;
            if let Ok(f) = ld_lucivy::Directory::open_read(dir, &p) {
                bytes += ld_lucivy::HasLen::len(&f) as u64;
                opened += 1;
            }
        }
        (bytes, opened, listed)
    }

    /// On-disk bytes of every searchable segment of every shard.
    pub fn index_bytes(&self) -> u64 {
        self.index_bytes_checked().0
    }

    /// The same total, with whether every file could be read. A count that is
    /// not complete is a floor, not a measurement.
    ///
    /// The accumulator is a `u64`, not a `usize`: on wasm32 `usize` is 32 bits,
    /// and a 5.7 GB index summed there wrapped to 1.4 GB — reported as fitting
    /// in memory, which is exactly the index for which that answer is fatal.
    /// Release builds wrap silently, so nothing but the arithmetic protects it.
    fn index_bytes_checked(&self) -> (u64, bool) {
        let mut total = 0u64;
        let mut complete = true;
        for i in 0..self.shards.len() {
            let (bytes, ok) = self.shard_bytes_checked(i);
            total += bytes;
            complete &= ok;
        }
        (total, complete)
    }

    /// Whether this index is held whole or streamed, and — when it is held —
    /// raising the whole-file cache so holding it is actually what happens.
    ///
    /// Called at each search: `index_bytes` is memoized per shard against its
    /// segment list, so this costs nothing until a commit or a merge changes
    /// one. Native is unlimited, so it always answers `InMemory` and takes the
    /// unbatched path unchanged.
    pub fn residency(&self) -> Residency {
        let (index_bytes, complete) = self.index_bytes_checked();
        // An incomplete count is a floor: the index is at least this big. Only
        // a complete one may conclude that it fits — being wrong that way
        // exhausts the address space, being wrong the other way is a slow
        // search that corrects itself on the next one.
        if complete && index_bytes <= ram_index_max() {
            // On wasm32 `usize` is 32-bit; an index under the residency limit
            // always fits, but the conversion has to be explicit.
            crate::directory::raise_file_cache_budget(index_bytes.min(usize::MAX as u64) as usize);
            Residency::InMemory { index_bytes }
        } else {
            Residency::Streaming { index_bytes, batch_bytes: shard_batch_budget() }
        }
    }

    /// Read every file of every shard into the whole-file cache, so the first
    /// query finds the index in memory instead of paying for it.
    ///
    /// Returns `(bytes, files, milliseconds)`, and does nothing at all when the
    /// index is streamed — there, holding everything is precisely what does not
    /// fit.
    ///
    /// Worth doing because lazy reading buys nothing here: a single `contains`
    /// query opens about 930 files, essentially every sidecar of every segment,
    /// since a substring search has to visit them all. The cost is the same
    /// either way; paid up front it is paid once, it is measurable, and a
    /// caller can tell the user the index is loading instead of showing a first
    /// query that inexplicably takes seconds.
    ///
    /// This is a browser concern. Natively the granularity is the 4 KB page and
    /// mmap already reads only what is touched — a common query faults 853 MB
    /// of a 3 392 MB index — so preloading there would be four times the work.
    /// `residency()` answers `InMemory` on native, so callers must decide for
    /// themselves; nothing calls this implicitly.
    pub fn preload(&self) -> (u64, usize, f64) {
        let t0 = std::time::Instant::now();
        let verbose = std::env::var("LUCIVY_VERBOSE").is_ok();
        // Nothing may still be merging: a merge builds its output's FST in
        // the same address space, and loading 2.4 GB next to it killed one
        // on a 2 MB realloc. Also, the segment list settles only once the
        // merges are done — measuring residency before that is measuring
        // segments that are about to disappear.
        match self.wait_merges_quiet() {
            Ok(rounds) if verbose && rounds > 0 => {
                eprintln!("[preload] waited for merges ({rounds} active rounds) in {:.0}ms",
                    t0.elapsed().as_secs_f64() * 1e3);
            }
            Err(e) => eprintln!("[preload] cannot wait for merges: {e}"),
            _ => {}
        }
        if !self.residency().is_in_memory() {
            return (0, 0, 0.0);
        }
        let (mut bytes, mut files) = (0u64, 0usize);
        for i in 0..self.shards.len() {
            let Some(h) = self.shards.get(i) else { continue };
            let Ok(metas) = h.index.searchable_segment_metas() else { continue };
            let sfx_version = h.index.settings().sfx_version;
        let skip_derived = h.index.settings().skips_derived_files();
            let dir = h.index.directory();
            let dict_files = h.index.load_metas().map(|m| m.dictionary_files()).unwrap_or_default();
            for p in metas.iter().flat_map(|m| m.list_files_for(sfx_version, skip_derived)).chain(dict_files) {
                let Ok(slice) = ld_lucivy::Directory::open_read(dir, &p) else { continue };
                // `read_bytes` on a lazy handle is what materialises the file
                // into the cache; the bytes are dropped here and the cache
                // keeps them.
                if let Ok(b) = slice.read_bytes() {
                    bytes += b.len() as u64;
                    files += 1;
                }
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        if verbose {
            eprintln!("[preload] {files} files, {} MB in {ms:.0}ms", bytes >> 20);
        }
        (bytes, files, ms)
    }

    /// What the caller should tell the user about this index's memory, if
    /// anything. Empty when the index is held in memory.
    pub fn memory_warnings(&self) -> Vec<String> {
        match self.residency() {
            Residency::InMemory { .. } => Vec::new(),
            Residency::Streaming { index_bytes, batch_bytes } => {
                let mb = index_bytes >> 20;
                let max_mb = ram_index_max() >> 20;
                // Streamed because the count is a floor, not because the index
                // is big: some files could not be opened (a storage that is
                // still mounting after a reload). Saying "index fewer files"
                // to a 271 MB index would be nonsense; say what happened.
                let (opened, listed) = (0..self.shards.len())
                    .map(|i| { let (_, o, l) = self.shard_bytes_and_files(i); (o, l) })
                    .fold((0usize, 0usize), |(a, b), (o, l)| (a + o, b + l));
                if opened < listed {
                    return vec![format!(
                        "{} of {listed} index files could not be opened yet (at least {mb} MB \
                         counted), so searches read the index from storage for now; the \
                         count is retried at the next search.",
                        listed - opened,
                    )];
                }
                let docs = self.num_docs().max(1);
                // What the same index says a comfortable corpus would be, from
                // its own measured bytes per document rather than a guess.
                let fits = ram_index_max() / (index_bytes / docs).max(1);
                vec![format!(
                    "this index is {mb} MB and this build holds at most {max_mb} MB in memory, \
                     so searches stream it from storage a batch of {} MB at a time: expect \
                     seconds, not milliseconds. At {} KB per document, about {fits} documents \
                     would fit — this one has {docs}. Indexing fewer files, or serving the \
                     index natively, is what makes it fast.",
                    batch_bytes >> 20,
                    (index_bytes / docs) >> 10,
                )]
            }
        }
    }

    /// Memoized per shard: a stat of ~900 files is a few milliseconds each on
    /// WASMFS/OPFS (proxied), which was seconds per search. The cache key is
    /// the shard's segment list, so a commit or a merge invalidates it.
    /// Bytes of a shard, and whether every file its metas name could be read.
    fn shard_bytes_checked(&self, shard: usize) -> (u64, bool) {
        let (bytes, opened, listed) = self.shard_bytes_and_files_cached(shard);
        (bytes, opened == listed)
    }

    /// `shard_bytes_and_files`, memoized against the shard's segment list:
    /// the count only changes when a commit or a merge changes a segment.
    /// Uncached it opens every file of the shard — on OPFS that is a second
    /// per call, and `memory_status` paid it after every keystroke of the
    /// playground, queuing the next search behind it (5 September 2026).
    ///
    /// Cache only a complete count. Right after a reload the OPFS mount can
    /// still be settling and every open fails; memoizing that answer against
    /// a segment list that will not change again pinned a fourfold
    /// undercount — and an undercount is what makes an index that cannot fit
    /// in memory look like one that can (5.7 GB reported as 1.4 GB, declared
    /// resident). Now that a segment's meta only names the files its
    /// pipeline actually wrote, a failed open means the file is unreachable,
    /// not absent by design.
    pub fn shard_bytes_and_files_cached(&self, shard: usize) -> (u64, usize, usize) {
        let Some(h) = self.shards.get(shard) else { return (0, 0, 0) };
        let Ok(metas) = h.index.searchable_segment_metas() else { return (0, 0, 0) };
        let key: Vec<(String, u32)> = metas.iter()
            .map(|m| (m.id().uuid_string(), m.max_doc()))
            .collect();
        {
            let cache = self.shard_bytes_cache.lock().unwrap();
            if let Some((cached_key, bytes, opened, listed)) = cache.get(&shard) {
                if *cached_key == key {
                    if std::env::var("LUCIVY_VERBOSE").is_ok() {
                        eprintln!("[bytes] shard {shard}: cached {} MB, {} segments", bytes >> 20, key.len());
                    }
                    return (*bytes, *opened, *listed);
                }
            }
        }
        let (bytes, opened, listed) = self.shard_bytes_and_files(shard);
        let complete = opened == listed;
        if std::env::var("LUCIVY_VERBOSE").is_ok() {
            eprintln!("[bytes] shard {shard}: computed {} MB, {opened}/{listed} files, {} segments, complete={complete}",
                bytes >> 20, key.len());
        }
        if complete {
            self.shard_bytes_cache.lock().unwrap().insert(shard, (key, bytes, opened, listed));
        }
        (bytes, opened, listed)
    }

    // ── Distributed search support ──────────────────────────────────────

    /// Export BM25 statistics for the given query terms.
    /// Used by a coordinator to aggregate stats across multiple nodes.
    pub fn export_stats(
        &self,
        query_config: &QueryConfig,
    ) -> Result<crate::bm25_global::ExportableStats, String> {
        self.drain_pipeline();

        // One view per shard for the statistics and the prescan both.
        let searchers: Vec<_> = self.shards.iter().map(|s| s.reader.searcher()).collect();

        // Build the query and prescan for contains doc_freq
        let mut query = crate::query::build_query(
            query_config, &self.schema, &self.shards[0].index, None,
        )?;

        // Prescan all segments for contains doc_freq
        let all_segs: Vec<_> = searchers.iter()
            .flat_map(|s| s.segment_readers().to_vec())
            .collect();
        let seg_refs: Vec<&ld_lucivy::SegmentReader> = all_segs.iter().collect();
        query.prescan_segments(&seg_refs)
            .map_err(|e| format!("prescan: {e}"))?;

        // Collect standard BM25 terms
        let mut term_set = Vec::new();
        query.query_terms(&mut |term, _| {
            term_set.push(term.clone());
        });

        let mut stats = crate::bm25_global::ExportableStats::from_searchers(&searchers, &term_set);

        // Add contains doc_freqs from prescan
        query.collect_prescan_doc_freqs(&mut stats.contains_doc_freqs);

        // Add regex doc_freqs from prescan
        query.collect_regex_prescan_doc_freqs(&mut stats.regex_doc_freqs);

        Ok(stats)
    }

    /// Search with statistics merged across nodes (federated mode):
    /// `export_stats()` on each node, `ExportableStats::merge(&[..])` on the
    /// coordinator, this call on each node again — every node then scores as
    /// if the corpus were the federation's, without anything being copied or
    /// mounted.
    ///
    /// Same path as [`Self::search`]: the search DAG, so the shards run in
    /// parallel, the top-k is bounded per shard, an index too large for
    /// memory streams shard batch by shard batch, and an overflowing
    /// highlight sink is repaired. Until 3.0.6 this was a sequential loop
    /// that collected *every* matching document of every shard into one
    /// `Vec` before sorting — correct, but linear in the number of matches.
    pub fn search_with_global_stats(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        global_stats: &crate::bm25_global::ExportableStats,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
    ) -> Result<Vec<ShardedSearchResult>, String> {
        self.search_internal(
            query_config, top_k, highlight_sink, None,
            Some(Arc::new(global_stats.clone())),
        )
    }

    /// [`Self::search_with_global_stats`] restricted to `allowed_ids` — the
    /// pre-filter of [`Self::search_filtered`] under the federation's
    /// statistics: the ids decide which documents are visited, the
    /// statistics decide how they score.
    pub fn search_filtered_with_global_stats(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
        global_stats: &crate::bm25_global::ExportableStats,
        highlight_sink: Option<Arc<ld_lucivy::query::HighlightSink>>,
        allowed_ids: HashSet<u64>,
    ) -> Result<Vec<ShardedSearchResult>, String> {
        self.search_internal(
            query_config, top_k, highlight_sink, Some(Arc::new(allowed_ids)),
            Some(Arc::new(global_stats.clone())),
        )
    }

    /// The view a result was found in: its shard's `Searcher` at the time of
    /// the search. Every read of a result goes through it — a `DocAddress` is
    /// a segment number in that view's list, meaningless in another. A result
    /// without a view (built by a caller) is read in the shard's view of the
    /// moment, as before 24 December 2026.
    pub fn view_of(&self, result: &ShardedSearchResult) -> Result<ld_lucivy::Searcher, String> {
        if let Some(view) = &result.view {
            return Ok(view.clone());
        }
        let shard = self
            .shards
            .get(result.shard_id)
            .ok_or_else(|| format!("shard {} not found", result.shard_id))?;
        Ok(shard.reader.searcher())
    }

    /// The segment of a result in `view`, checked: an address outside the
    /// view is an error naming it, never a panic nor another segment's
    /// document.
    fn segment_in_view<'v>(
        view: &'v ld_lucivy::Searcher,
        result: &ShardedSearchResult,
    ) -> Result<&'v ld_lucivy::SegmentReader, String> {
        let addr = result.doc_address;
        let segments = view.segment_readers();
        let seg = segments.get(addr.segment_ord as usize).ok_or_else(|| {
            format!(
                "shard {}: result {addr:?} names segment {} of a view of {} segments (a result read outside the view it was found in)",
                result.shard_id, addr.segment_ord, segments.len()
            )
        })?;
        if addr.doc_id >= seg.max_doc() {
            return Err(format!(
                "shard {}: result {addr:?} names document {} of a segment of {} documents (a result read outside the view it was found in)",
                result.shard_id, addr.doc_id, seg.max_doc()
            ));
        }
        Ok(seg)
    }

    /// The id of the segment a result was found in, read in its view: the
    /// key of its highlights in a `HighlightSink`.
    pub fn segment_id_of(&self, result: &ShardedSearchResult) -> Result<ld_lucivy::index::SegmentId, String> {
        let view = self.view_of(result)?;
        Ok(Self::segment_in_view(&view, result)?.segment_id())
    }

    /// The `_node_id` of each result, read from the fast field — no document
    /// fetch. What a host needs to join hits with its own records.
    pub fn node_ids_of(&self, results: &[ShardedSearchResult]) -> Result<Vec<u64>, String> {
        door_before_resolving_results();
        results
            .iter()
            .map(|r| {
                let view = self.view_of(r)?;
                let seg = Self::segment_in_view(&view, r)?;
                let column = seg
                    .fast_fields()
                    .u64(NODE_ID_FIELD)
                    .map_err(|e| format!("fast field {NODE_ID_FIELD}: {e}"))?;
                column
                    .first(r.doc_address.doc_id)
                    .ok_or_else(|| format!("doc {:?} has no {NODE_ID_FIELD}", r.doc_address))
            })
            .collect()
    }

    /// The stored document of every result, in the results' order.
    ///
    /// Reading a document decompresses its block (LZ4, 16 KB or the document
    /// when it is larger), so a long hit list of big documents is a volume of
    /// text to decompress — 147 MB for the 5 202 hits of `mutex_lock` on the
    /// kernel, 114 ms one after the other, 11 ms on eight threads (measured 13
    /// September, `bench_docstore_fetch`). Below `PARALLEL_FETCH_MIN_HITS` the
    /// loop is sequential; above, one scheduler task per (shard, segment)
    /// group through the scatter DAG — luciole, never raw threads, so the WASM
    /// build keeps working, and `execute_dag` runs the tasks inline when it is
    /// already on a scheduler thread. The `Searcher`'s own store readers are
    /// used, so their block cache is the one every later fetch sees.
    pub fn fetch_docs(
        &self,
        results: &[ShardedSearchResult],
    ) -> Result<Vec<ld_lucivy::LucivyDocument>, String> {
        door_before_resolving_results();
        // Each result in its own view (`view_of`), its address checked there.
        let views: Vec<ld_lucivy::Searcher> = results.iter()
            .map(|r| {
                let view = self.view_of(r)?;
                Self::segment_in_view(&view, r)?;
                Ok(view)
            })
            .collect::<Result<_, String>>()?;
        if results.len() < PARALLEL_FETCH_MIN_HITS {
            return results.iter().zip(&views)
                .map(|(r, view)| view.doc(r.doc_address).map_err(|e| format!("get doc: {e}")))
                .collect();
        }

        // Group the positions by (shard, view, segment): one task each, one
        // store reader each, documents read in address order inside a group.
        let mut groups: std::collections::BTreeMap<(usize, u64, u32), Vec<usize>> = Default::default();
        for (i, r) in results.iter().enumerate() {
            let generation = views[i].generation().generation_id();
            groups.entry((r.shard_id, generation, r.doc_address.segment_ord)).or_default().push(i);
        }
        type Fetched = Vec<(usize, ld_lucivy::LucivyDocument)>;
        let names: Vec<String> = groups.keys().map(|(s, v, g)| format!("fetch_{s}_{v}_{g}")).collect();
        let mut tasks: Vec<(&str, Box<dyn FnOnce() -> Result<luciole::port::PortValue, String> + Send + 'static>)> =
            Vec::with_capacity(groups.len());
        for (name, (_, idx)) in names.iter().zip(groups) {
            let searcher = views[idx[0]].clone();
            let mut jobs: Vec<(usize, DocAddress)> = idx.iter().map(|&i| (i, results[i].doc_address)).collect();
            jobs.sort_by_key(|(_, a)| a.doc_id);
            tasks.push((name.as_str(), Box::new(move || {
                let mut out: Fetched = Vec::with_capacity(jobs.len());
                for (i, addr) in jobs {
                    let doc: ld_lucivy::LucivyDocument = searcher.doc(addr).map_err(|e| format!("get doc: {e}"))?;
                    out.push((i, doc));
                }
                Ok(luciole::port::PortValue::new(out))
            })));
        }
        let mut dag = luciole::scatter::build_scatter_dag(tasks);
        let mut result = luciole::execute_dag(&mut dag, None).map_err(|e| format!("fetch DAG: {e}"))?;
        let map = result
            .take_output::<std::collections::HashMap<String, luciole::port::PortValue>>("collect", "results")
            .ok_or_else(|| "fetch DAG: no results".to_string())?;
        let mut scatter = luciole::ScatterResults::from(map);
        let mut docs: Vec<Option<ld_lucivy::LucivyDocument>> = (0..results.len()).map(|_| None).collect();
        for name in &names {
            let fetched: Fetched = scatter
                .take::<Fetched>(name)
                .ok_or_else(|| format!("fetch DAG: no output for {name}"))?;
            for (i, doc) in fetched {
                docs[i] = Some(doc);
            }
        }
        docs.into_iter()
            .enumerate()
            .map(|(i, d)| d.ok_or_else(|| format!("fetch DAG: document {i} missing")))
            .collect()
    }

    /// Search and return results with resolved documents and highlights.
    pub fn search_with_docs(
        &self,
        query_config: &QueryConfig,
        top_k: usize,
    ) -> Result<Vec<SearchHit>, String> {
        let sink = Arc::new(ld_lucivy::query::HighlightSink::new());
        let results = self.search(query_config, top_k, Some(sink.clone()))?;
        door_before_resolving_results();

        let docs = self.fetch_docs(&results)?;
        results.iter().zip(docs).map(|(r, doc)| {
            let highlights = sink.get(self.segment_id_of(r)?, r.doc_address.doc_id)
                .unwrap_or_default();

            Ok(SearchHit {
                score: r.score,
                shard_id: r.shard_id,
                doc,
                highlights,
            })
        }).collect()
    }

    /// Commit all shards in parallel via shard actors, then persist router state.
    ///
    /// Drains the ingestion pipeline first (readers → router → shards), then commits.
    /// If deletes happened since last commit, resyncs the router's token counters.
    /// Merge every shard's segments into segments of at most `max_docs`
    /// documents, then commit. The merge policy only consolidates groups
    /// of similar size as they appear; after a bulk load an index still
    /// carries hundreds of small segments, each with its own suffix FST —
    /// 15,440 kernel files left 400 segments and 2.5 GB of `.sfx` where
    /// the suffixes are largely shared. Call this once the load is done.
    /// Groups are merged in parallel where the merge permits allow it
    /// (`LUCIVY_MERGE_CONCURRENCY`); returns the number of shards compacted.
    /// Block until no shard has a merge in flight or about to start.
    ///
    /// A commit waits for the merges it finds running, then the policy
    /// plans the next round from the segments it just published — so
    /// "commit returned" never meant "nothing is merging". Measured 25
    /// August: the playground preloaded a 2.4 GB index into memory while a
    /// background merge was still building its FST, and the merge died on a
    /// 2 MB realloc. Anything that is about to claim the address space —
    /// preload, a snapshot export — waits here first.
    ///
    /// Per shard: wait for the running merges, look at the segment count,
    /// give the updater a moment to plan, wait again; quiet is two looks at
    /// the same count with nothing running in between. Returns how many
    /// rounds saw activity.
    pub fn wait_merges_quiet(&self) -> Result<usize, String> {
        let mut active_rounds = 0usize;
        for (i, shard) in self.shards.iter().enumerate() {
            let segments = || shard.index.searchable_segment_metas().map(|m| m.len()).unwrap_or(0);
            let wait = || -> Result<(), String> {
                let guard = shard.writer.lock().map_err(|_| "writer lock poisoned")?;
                if let Some(ref writer) = *guard {
                    writer.wait_pending_merges().map_err(|e| format!("shard_{i}: {e}"))?;
                }
                Ok(())
            };
            let mut before = usize::MAX;
            for _round in 0..60 {
                wait()?;
                let now = segments();
                if now == before {
                    break;
                }
                if before != usize::MAX { active_rounds += 1; }
                before = now;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            // And the shard dictionary's background fold, meta.json included:
            // what follows (a snapshot, a preload) reads the settled files.
            shard.index.dictionary_fold().wait_settled();
        }
        Ok(active_rounds)
    }

    pub fn compact(&self, max_docs: usize) -> Result<usize, String> {
        self.ensure_open()?;
        self.ensure_writable()?;
        self.ensure_no_untagged_documents()?;
        self.commit_keeping_generation()?;
        let mut merges = 0usize;
        for (i, shard) in self.shards.iter().enumerate() {
            // Rounds until the segment count stops falling: a round only
            // merges the segments free at planning time, and a policy
            // cascade may still be releasing some.
            // A round counts when it lowers the segment count or the deleted
            // documents (a lone segment rewritten to purge its deletions).
            let segments = |shard: &Arc<LucivyHandle>| -> (usize, u64) {
                shard.index.searchable_segment_metas()
                    .map(|m| (m.len(), m.iter().map(|s| s.num_deleted_docs() as u64).sum()))
                    .unwrap_or((0, 0))
            };
            let mut before = segments(shard);
            let mut stalls = 0;
            for _round in 0..12 {
                {
                    shard.ensure_writer()?;
                    let mut guard = shard.writer.lock().map_err(|_| "writer lock poisoned")?;
                    if let Some(ref mut writer) = *guard {
                        writer.compact(max_docs).map_err(|e| format!("compact shard_{i}: {e}"))?;
                        writer.wait_pending_merges().map_err(|e| format!("compact shard_{i}: {e}"))?;
                    }
                }
                let after = segments(shard);
                if after < before { merges += 1; stalls = 0; } else { stalls += 1; }
                // A round can find nothing while a policy cascade still holds
                // segments; give it a moment and look again before giving up.
                if (after.0 <= 1 && after.1 == 0) || stalls >= 2 { break; }
                if after >= before { std::thread::sleep(std::time::Duration::from_millis(200)); }
                before = after;
            }
        }
        // The commit waits for the merges it finds in flight and reloads.
        self.commit_keeping_generation()?;
        Ok(merges)
    }

    pub fn commit(&self) -> Result<(), String> {
        // A tagged index (lucivy 4.4) commits by generation only: an untagged commit would leave its shards
        // without a generation the caller's database names.
        if self.is_tagged() && self.shards.iter().any(|s| s.next_payload.lock().map(|p| p.is_none()).unwrap_or(true)) {
            return Err("this index is tagged (lucivy 4.4): commit with commit_tagged(<generation>)".into());
        }
        self.commit_inner()
    }

    pub(crate) fn commit_inner(&self) -> Result<(), String> {
        self.commit_shards(None)
    }

    /// The commit of `commit_inner`, on every shard (`None`) or on these shards only (lucivy 4.6: a tagged commit
    /// leaves the shards that took no change untouched, nothing written in them).
    pub(crate) fn commit_shards(&self, only: Option<&[usize]>) -> Result<(), String> {
        self.ensure_open()?;
        self.ensure_writable()?;
        self.drain_pipeline();

        // Scatter commit to the shards in parallel.
        let results: Vec<(usize, Result<(), String>)> = match only {
            None => self.shard_pool.scatter(
                |r| ShardMsg::Commit { fast: false, reply: r },
                "commit_shard",
            ).into_iter().enumerate().collect(),
            Some(targets) => self.shard_pool.scatter_to(
                targets,
                |_, r| ShardMsg::Commit { fast: false, reply: r },
                "commit_shard",
            ),
        };
        for (i, result) in results {
            result.map_err(|e| format!("commit shard_{i}: {e}"))?;
        }

        for (i, shard) in self.shards.iter().enumerate() {
            if only.is_none_or(|t| t.contains(&i)) {
                let _ = shard.reader.reload();
            }
        }

        let mut router = self.router.lock().map_err(|_| "router lock poisoned")?;

        if self.has_deletes.swap(false, Ordering::Relaxed) {
            // Update doc counts from actual index state.
            for (i, shard) in self.shards.iter().enumerate() {
                router.shard_doc_counts_mut()[i] = shard.reader.searcher().num_docs();
            }

            // Resync token counters from term dictionaries.
            let text_fields = &self.text_fields;
            let shards = &self.shards;
            router.resync(|visitor| {
                for (shard_id, shard) in shards.iter().enumerate() {
                    visitor(shard_id, &|term_visitor| {
                        let searcher = shard.reader.searcher();
                        for seg_reader in searcher.segment_readers() {
                            for &field in text_fields {
                                let inv_index = seg_reader.inverted_index(field).unwrap();
                                let term_dict = inv_index.terms();
                                let mut stream = term_dict.stream().unwrap();
                                while stream.advance() {
                                    let key = stream.key();
                                    let doc_freq = stream.value().doc_freq;
                                    term_visitor(key, doc_freq);
                                }
                            }
                        }
                    });
                }
            });
        }

        // Persist router state.
        let stats_bytes = router.to_bytes();
        self.storage.write_root_file(SHARD_STATS_FILE, &stats_bytes)?;

        Ok(())
    }

    /// Direct commit — bypasses the actor system entirely.
    ///
    /// Drains reader/router mailboxes by polling (no cooperative waiting),
    /// then calls writer.commit() directly on each shard. No scheduler
    /// involvement. Safe for environments where cooperative waiting is
    /// unreliable (emscripten/ASYNCIFY).
    pub fn commit_direct(&self) -> Result<(), String> {
        self.refuse_untagged_bypass("commit_direct")?;
        // Poll-wait until reader and router mailboxes are empty.

        // Poll-wait until reader and router mailboxes are empty.
        // Messages are being processed by scheduler threads concurrently.
        let mut stall_count = 0u32;
        loop {
            let reader_pending: usize = (0..self.reader_pool.len())
                .map(|i| self.reader_pool.worker(i).mailbox_depth())
                .sum();
            let router_pending = self.router_ref.mailbox_depth();
            let shard_pending: usize = (0..self.shard_pool.len())
                .map(|i| self.shard_pool.worker(i).mailbox_depth())
                .sum();

            if reader_pending == 0 && router_pending == 0 && shard_pending == 0 {
                break;
            }

            stall_count += 1;
            if stall_count % 1000 == 0 {
                // still draining
            }
            std::thread::yield_now();
        }

        // Commit each shard directly (no actor messages).
        for (i, shard) in self.shards.iter().enumerate() {
            shard.ensure_writer()?;
            let mut guard = shard.writer.lock().map_err(|_| format!("shard_{i} writer lock poisoned"))?;
            let writer = guard.as_mut().ok_or_else(|| format!("shard_{i} writer closed"))?;
            writer.commit().map_err(|e| format!("commit shard_{i}: {e}"))?;
        }

        // Reload readers.
        for shard in &self.shards {
            let _ = shard.reader.reload();
        }

        // Persist router state.
        let router = self.router.lock().map_err(|_| "router lock poisoned")?;
        let stats_bytes = router.to_bytes();
        self.storage.write_root_file(SHARD_STATS_FILE, &stats_bytes)?;

        Ok(())
    }

    /// Fast commit: persist data but skip suffix FST rebuild.
    /// Use during bulk indexation. Call commit() at the end to rebuild FSTs.
    pub fn commit_fast(&self) -> Result<(), String> {
        self.refuse_untagged_bypass("commit_fast")?;
        self.ensure_open()?;
        self.drain_pipeline();
        let results: Vec<Result<(), String>> = self.shard_pool.scatter(
            |r| ShardMsg::Commit { fast: true, reply: r },
            "commit_fast_shard",
        );
        for (i, result) in results.into_iter().enumerate() {
            result.map_err(|e| format!("commit_fast shard_{i}: {e}"))?;
        }
        for shard in &self.shards {
            let _ = shard.reader.reload();
        }
        Ok(())
    }

    /// Close all shards (drain pipeline, commit pending writes, release locks).
    /// Delete the whole index: commit and release everything (`close`),
    /// then destroy the storage — shard files or blobs, root files
    /// included. The Cypher `DROP_LUCIVY_INDEX` equivalent. Consumes the
    /// handle: there is nothing left to hold.
    pub fn drop_index(self) -> Result<(), String> {
        self.close()?;
        let num_shards = self.shards.len();
        self.storage.drop_storage(num_shards)
    }

    pub fn close(&self) -> Result<(), String> {
        self.drain_pipeline();

        // Every write is attempted and the first error kept: the pools below
        // are stopped whatever happens (ticket of 8 November 2026). Leaving on
        // the first error left the actors on the global scheduler until the
        // process ended, each holding its shard and the storage behind it —
        // on a dead path when the index folder was gone, and rag3weaver's e2e
        // suites died at exit.
        let mut first_error: Option<String> = None;
        let mut keep = |e: String| {
            if first_error.is_none() {
                first_error = Some(e);
            }
        };
        // What visible commits wrote without a sync is synced before the index is left (lucivy 4.7.0).
        if let Err(e) = self.sync_deferred_writes() {
            keep(e);
        }

        // A served snapshot has nothing to commit and nowhere to persist:
        // its bytes are immutable. Committing into it wrote `meta.json` into
        // a read-only directory and failed the close of every snapshot.
        if !self.read_only {
            // A tagged index (lucivy 4.4) closes under its current generation, as `commit_keeping_generation`.
            match self.payload_of_current_generation() {
                Ok(Some(payload)) => {
                    for shard in &self.shards {
                        if let Ok(mut p) = shard.next_payload.lock() {
                            *p = Some(payload.clone());
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => keep(format!("close: the current generation: {e}")),
            }
            // A shard ahead of the root (a tagged commit cut before the root named its generation) is left as it is,
            // as a death would leave it: committed under the current generation, its documents of the failed commit
            // would be served under a generation the caller never validated with them (ticket of 30 November 2026).
            let ahead = match self.shards_ahead_of_the_root() {
                Ok(ahead) => ahead,
                Err(e) => {
                    keep(format!("close: the shards' generations: {e}"));
                    Vec::new()
                }
            };
            for &(i, at) in &ahead {
                keep(format!(
                    "close: shard_{i} is at generation {at}, ahead of the root: left as it is — revert_to the generation the caller keeps"
                ));
            }
            // Commit the other shards in parallel.
            let targets: Vec<usize> = (0..self.shards.len()).filter(|i| !ahead.iter().any(|(a, _)| a == i)).collect();
            let results: Vec<(usize, Result<(), String>)> = self.shard_pool.scatter_to(
                &targets,
                |_, r| ShardMsg::Commit { fast: false, reply: r },
                "close_shard",
            );
            for (i, result) in results {
                if let Err(e) = result {
                    keep(format!("close shard_{i}: {e}"));
                }
            }

            // Persist router state.
            match self.router.lock() {
                Ok(router) => {
                    let stats_bytes = router.to_bytes();
                    if let Err(e) = self.storage.write_root_file(SHARD_STATS_FILE, &stats_bytes) {
                        keep(e);
                    }
                }
                Err(_) => keep("router lock poisoned".to_string()),
            }

            // Release writer locks (commit + drain merges per shard).
            for (i, shard) in self.shards.iter().enumerate() {
                if let Err(e) = shard.close() {
                    keep(format!("close shard_{i}: {e}"));
                }
            }
        }

        // Stop the actor pools. They hold Arc clones of the shard handles —
        // and through them the storage backend; left running, "closed" only
        // meant "idle", and nothing PROVED no late task could still reach a
        // store whose backing (a database connection on the other side of an
        // FFI) the caller is about to free. After close() the handle is
        // inert, whether the writes above succeeded or not: nothing lucivy
        // holds can touch the storage again.
        self.reader_pool.shutdown("close_readers");
        let (router_stopped, router_rx) = luciole::reply::<()>();
        if self.router_ref.send(luciole::ShutdownMsg(router_stopped).into()).is_ok() {
            let _ = global_scheduler().try_wait(router_rx, "close_router");
        }
        if let Err(e) = self.router_ref.wait_stopped(global_scheduler(), "close_router_destroyed") {
            keep(e);
        }
        self.shard_pool.shutdown("close_shards");
        self.closed.store(true, Ordering::Release);
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Delete a document by its _node_id via shard actors.
    ///
    /// Uses the node_id → shard_id mapping to target only the correct shard.
    /// If the mapping is missing, broadcasts the delete to all shards.
    pub fn delete_by_node_id(&self, node_id: u64) -> Result<(), String> {
        self.ensure_writable()?;
        self.mark_uncommitted();
        let nid_field = self
            .field(NODE_ID_FIELD)
            .ok_or("_node_id field not found")?;
        let term = Term::from_field_u64(nid_field, node_id);

        let target_shard = {
            let mut router = self.router.lock().map_err(|_| "router lock poisoned")?;
            router.remove_node_id(node_id)
        };

        if let Some(shard_id) = target_shard {
            self.shard_pool.send_to(shard_id, ShardMsg::Delete { term })
                .map_err(|_| format!("shard_{shard_id} actor channel closed"))?;
        } else {
            // Broadcast delete to all shards.
            self.shard_pool.broadcast(|| ShardMsg::Delete { term: term.clone() })
                .map_err(|e| format!("broadcast delete: {e}"))?;
        }

        self.has_deletes.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Get a field by name.
    pub fn field(&self, name: &str) -> Option<Field> {
        self.field_map
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, f)| *f)
    }

    /// Number of shards.
    pub fn num_shards(&self) -> usize {
        self.shards.len()
    }

    /// Total documents across all shards.
    pub fn num_docs(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.reader.searcher().num_docs())
            .sum()
    }

    /// Count, on every shard, the word ids the committed segments reference
    /// and the shard dictionary no longer knows: words lost by a merge between
    /// two commits before 4.3.5 (see [`crate::dictionary_check`]). One entry
    /// per shard and text field, named `shard_<n>/<field>`. Read-only.
    pub fn check_dictionary(&self) -> Result<crate::dictionary_check::DictionaryCheck, String> {
        let mut total = crate::dictionary_check::DictionaryCheck { concerned: false, segments: 0, fields: Vec::new() };
        for (i, shard) in self.shards.iter().enumerate() {
            let check = shard.check_dictionary_named(&format!("shard_{i}/"))?;
            total.concerned |= check.concerned;
            total.segments += check.segments;
            total.fields.extend(check.fields);
        }
        Ok(total)
    }

    /// What this index is made of, every shard together (see
    /// [`crate::index_report`]): segments by shard, text fields over all the
    /// live documents, files by family. Read-only; reads every stored document.
    pub fn index_report(&self) -> Result<crate::index_report::IndexReport, String> {
        let mut gathered = crate::index_report::Gathered::default();
        for (i, shard) in self.shards.iter().enumerate() {
            shard.gather_report(i, &mut gathered)?;
        }
        Ok(gathered.into_report())
    }

    /// Access a shard's LucivyHandle (for advanced use, e.g. reading stored fields).
    pub fn shard(&self, shard_id: usize) -> Option<&LucivyHandle> {
        self.shards.get(shard_id).map(|arc| arc.as_ref())
    }

    /// Get a reference to the index of shard 0 (useful for tokenizer access).
    pub fn index(&self) -> &Index {
        &self.shards[0].index
    }

    /// Get router statistics (doc counts per shard, etc.).
    /// Shard holding `node_id`, if the router saw it inserted — what a
    /// pre-filtered search uses to visit only the shards that matter.
    pub fn shard_for_node_id(&self, node_id: u64) -> Option<usize> {
        self.router.lock().ok()?.shard_for_node_id(node_id)
    }

    pub fn router_stats(&self) -> Result<(Vec<u64>, u64), String> {
        let router = self.router.lock().map_err(|_| "router lock poisoned")?;
        Ok((router.shard_doc_counts().to_vec(), router.total_docs()))
    }

    // ── Delta sync ─────────────────────────────────────────────────────

    /// Get per-shard version info (version hash + segment IDs).
    /// Used by clients to request deltas from a server.
    pub fn shard_versions(&self) -> Result<Vec<lucistore::delta_sharded::ShardVersion>, String> {
        let mut versions = Vec::with_capacity(self.shards.len());
        for (i, shard) in self.shards.iter().enumerate() {
            let version = crate::sync::compute_version(shard)?;
            let meta = shard.index.load_metas()
                .map_err(|e| format!("shard_{i} load metas: {e}"))?;
            let segment_ids: HashSet<String> = meta.segments.iter()
                .map(|s| s.id().uuid_string())
                .collect();
            versions.push(lucistore::delta_sharded::ShardVersion {
                shard_id: i,
                version,
                segment_ids,
            });
        }
        Ok(versions)
    }

    /// Export a sharded delta (LUCIDS) from this handle.
    ///
    /// `client_versions`: the per-shard versions the client currently has.
    /// Returns a LUCIDS blob containing only the shards that changed.
    ///
    /// Requires filesystem-backed storage (FsShardStorage). For in-memory
    /// storage (RamShardStorage), use snapshot export instead.
    pub fn export_sharded_delta(
        &self,
        base_path: &str,
        client_versions: &[lucistore::delta_sharded::ShardVersion],
    ) -> Result<Vec<u8>, String> {
        let base = std::path::Path::new(base_path);
        let shard_data: Vec<(usize, &LucivyHandle, std::path::PathBuf)> = self.shards.iter()
            .enumerate()
            .map(|(i, shard)| (i, shard.as_ref(), base.join(format!("shard_{i}"))))
            .collect();

        let shard_refs: Vec<(usize, &LucivyHandle, &std::path::Path)> = shard_data.iter()
            .map(|(i, h, p)| (*i, *h, p.as_path()))
            .collect();

        let shard_config = self.storage.read_root_file(SHARD_CONFIG_FILE).ok();

        let delta = crate::sync::export_sharded_delta(
            &shard_refs,
            client_versions,
            None,
            shard_config,
        )?;

        Ok(lucistore::delta_sharded::serialize_sharded_delta(&delta))
    }

    /// Apply a sharded delta (LUCIDS blob) to this handle.
    ///
    /// Writes new segment files, removes old ones, updates manifests per shard.
    /// Then reloads readers so new data is visible.
    ///
    /// Requires filesystem-backed storage (FsShardStorage).
    pub fn apply_sharded_delta(&self, base_path: &str, blob: &[u8]) -> Result<(), String> {
        let base = std::path::Path::new(base_path);
        let delta = lucistore::delta_sharded::deserialize_sharded_delta(blob)?;

        for (shard_id, shard_delta) in &delta.shard_deltas {
            if *shard_id >= self.shards.len() {
                return Err(format!("shard_{shard_id} not found (have {} shards)", self.shards.len()));
            }

            let shard_path = base.join(format!("shard_{shard_id}"));
            let shard = &self.shards[*shard_id];
            // The writer's segment inventory was read at open and knows
            // nothing of what the delta just did on disk: its next commit —
            // `close()` included — would write a meta.json naming segments
            // the delta removed. Release it before touching the files,
            // recreate it from the new meta after.
            // Under the meta lock a reader reloading holds from its read of meta.json to the opening of the dictionary
            // it names, as a revert (24 December 2026): a reader of the same shard that read the meta of before cannot
            // open its dictionary in between. The dictionary is reloaded from the delta's meta inside it (META_LOCK,
            // then lock_meta: the order of every reload), and the lock is released before the reader's reload below.
            shard.reopen_writer_after(|| {
                let _meta_lock = ld_lucivy::Directory::acquire_lock(shard.index.directory(), &ld_lucivy::directory::META_LOCK)
                    .map_err(|e| format!("meta lock: {e}"))?;
                lucistore::fs_utils::apply_delta(&shard_path, shard_delta)?;
                shard.index.reload_sfx_dictionary().map_err(|e| format!("dictionary: {e}"))
            })?;

            shard.reader.reload()
                .map_err(|e| format!("shard_{shard_id} reload: {e}"))?;
        }

        Ok(())
    }
}

impl Drop for ShardedHandle {
    fn drop(&mut self) {
        // Dropping the handle closes it, and closing commits: the writes
        // still queued to the shard actors go through the same commit as
        // `close()`. Closing the shards directly, as this did before 4.3.1,
        // committed what the actors had already applied and dropped what was
        // still in their mailbox — whether a document added just before the
        // drop survived depended on timing.
        if !self.closed.load(Ordering::Acquire) {
            let _ = self.close();
        }
        // Release writer locks on all shards so other processes can open the
        // index, even when `close()` stopped on an error. Best-effort: errors
        // are silently ignored during drop.
        for shard in &self.shards {
            let _ = shard.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test and its path, removed when the guard
    /// drops: keep the guard alive as long as the handles opened under it.
    fn tmp_dir(name: &str) -> (tempfile::TempDir, String) {
        let label = name.trim_start_matches("lucivy_").replace('_', "-");
        let scratch = tempfile::Builder::new().prefix(&format!("lucivy-test-{label}-")).tempdir().unwrap();
        let p = scratch.path().to_str().unwrap().to_string();
        (scratch, p)
    }

    fn make_config(shards: usize) -> SchemaConfig {
        serde_json::from_value(serde_json::json!({
            "fields": [
                {"name": "body", "type": "text", "stored": true}
            ],
            "shards": shards
        }))
        .unwrap()
    }

    #[test]
    fn test_create_and_search_single_shard() {
        let (_scratch, dir) = tmp_dir("lucivy_sharded_single");
        let config = make_config(1);
        let handle = ShardedHandle::create(&dir, &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..10 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("document number {i} about rust"));
            handle.add_document(doc, i).unwrap();
        }

        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 10);

        let query: QueryConfig =
            serde_json::from_str(r#"{"type": "contains", "field": "body", "value": "rust"}"#)
                .unwrap();
        let results = handle.search(&query, 5, None).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].shard_id, 0);
    }

    /// **A commit under searches does not freeze** (rag3db, 19 October 2026).
    /// The finalization task of a commit (`ShardMsg::FlushDone`) holds the
    /// writer lock during `prepared.commit()`, which waits cooperatively: the
    /// wait may run, on the same thread, a message of the same actor — the
    /// fast `Commit` a search sends to see pending writes — that asks for that
    /// lock again: the thread waits on itself, the actor stays BUSY, searches
    /// and commits wait forever. Four readers loop during repeated commits; a
    /// commit that does not return within 60 s is a freeze.
    #[test]
    fn test_commit_under_concurrent_searches_does_not_freeze() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_scratch, dir) = tmp_dir("lucivy_commit_under_searches");
        let handle = Arc::new(ShardedHandle::create(&dir, &make_config(4)).unwrap());
        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();
        let add_batch = |h: &ShardedHandle, start: u64| {
            for i in start..start + 50 {
                let mut doc = LucivyDocument::new();
                doc.add_u64(nid, i);
                doc.add_text(body, &format!("document {i} about rust and lucivy"));
                h.add_document(doc, i).unwrap();
            }
        };
        add_batch(&handle, 0);
        handle.commit().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (h, s) = (handle.clone(), stop.clone());
                std::thread::spawn(move || {
                    let q: QueryConfig =
                        serde_json::from_str(r#"{"type": "contains", "field": "body", "value": "rust"}"#).unwrap();
                    while !s.load(Ordering::SeqCst) {
                        let _ = h.search(&q, 5, None);
                    }
                })
            })
            .collect();
        for round in 1u64..=30 {
            add_batch(&handle, round * 1000);
            let (tx, rx) = std::sync::mpsc::channel();
            let h = handle.clone();
            std::thread::spawn(move || {
                let _ = tx.send(h.commit());
            });
            match rx.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(r) => r.unwrap(),
                Err(_) => {
                    stop.store(true, Ordering::SeqCst);
                    panic!("the commit of round {round} has been frozen for 60 s, four readers looping");
                }
            }
        }
        stop.store(true, Ordering::SeqCst);
        for r in readers {
            r.join().unwrap();
        }
        assert_eq!(handle.num_docs(), 50 * 31);
    }

    /// **Writes deferred during a commit keep their order** against writes
    /// that arrive after it. An update is a `Delete` of the old version then
    /// an `Insert` of the new one; if the `Delete` is deferred during a commit
    /// in flight and replayed behind an `Insert` that arrived after the
    /// commit's end, it removes the new version too and the document is gone.
    /// Two threads keep fast commits in flight and four readers keep the
    /// shard actor busy with searches (so its mailbox fills up behind each
    /// `CommitDone`) while one document is updated over and over: it must
    /// exist exactly once at the end.
    #[test]
    fn test_updates_during_commits_keep_their_order() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_scratch, dir) = tmp_dir("lucivy_updates_during_commits");
        let handle = Arc::new(ShardedHandle::create(&dir, &make_config(1)).unwrap());
        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();
        let version = |v: u64| {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, 7);
            doc.add_text(body, &format!("document seven about rust, version {v}"));
            doc
        };
        for i in 1000..3000u64 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("filler {i} about rust and lucivy"));
            handle.add_document(doc, i).unwrap();
        }
        handle.add_document(version(0), 7).unwrap();
        handle.commit().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let mut committers: Vec<_> = (0..2)
            .map(|_| {
                let (h, s) = (handle.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !s.load(Ordering::SeqCst) {
                        h.commit_fast().unwrap();
                    }
                })
            })
            .collect();
        committers.extend((0..4).map(|_| {
            let (h, s) = (handle.clone(), stop.clone());
            std::thread::spawn(move || {
                let q: QueryConfig =
                    serde_json::from_str(r#"{"type": "contains", "field": "body", "value": "rust"}"#).unwrap();
                while !s.load(Ordering::SeqCst) {
                    let _ = h.search(&q, 5, None);
                }
            })
        }));
        for v in 1u64..=3000 {
            handle.delete_by_node_id(7).unwrap();
            // A gap between the two halves of the update, varied, so that a
            // commit can end inside it while the actor is busy searching.
            std::thread::sleep(std::time::Duration::from_micros(v % 400));
            handle.add_document(version(v), 7).unwrap();
        }
        stop.store(true, Ordering::SeqCst);
        for c in committers {
            c.join().unwrap();
        }
        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 2001, "document 7 must be there once, next to the 2 000 fillers");
    }

    /// **A close that fails still stops its pools** (ticket of 8 November
    /// 2026, read by rag3db while mapping a SIGSEGV at the end of its e2e
    /// suites). `close()` left on the first write that failed — here the
    /// commit, the index folder being gone — before stopping its pools: the
    /// shard actors stayed on the global scheduler until the process ended,
    /// each holding its shard and the storage behind it, on a dead path. The
    /// close must fail, say what failed, and still leave no actor holding a
    /// shard, and the handle closed.
    /// The close barrier must release router/shard ownership at its return,
    /// on both success and a deterministic root write failure. RAM only.
    fn close_releases_actors_at_return(fail_write: bool) {
        struct RootFailure {
            ram: RamShardStorage,
            fail: Arc<AtomicBool>,
        }
        impl ShardStorage for RootFailure {
            fn create_shard_handle(&self, id: usize, config: &SchemaConfig) -> Result<LucivyHandle, String> {
                self.ram.create_shard_handle(id, config)
            }
            fn open_shard_handle(&self, id: usize) -> Result<LucivyHandle, String> {
                self.ram.open_shard_handle(id)
            }
            fn write_root_file(&self, name: &str, data: &[u8]) -> Result<(), String> {
                if self.fail.load(Ordering::Acquire) { return Err("injected root write failure".into()); }
                self.ram.write_root_file(name, data)
            }
            fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String> { self.ram.read_root_file(name) }
            fn root_file_exists(&self, name: &str) -> bool { self.ram.root_file_exists(name) }
        }
        let fail = Arc::new(AtomicBool::new(false));
        let storage = Box::new(RootFailure { ram: RamShardStorage::new(), fail: fail.clone() });
        let handle = ShardedHandle::create_with_storage(storage, &make_config(2)).unwrap();
        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();
        for i in 0..20u64 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, "pending RAM document");
            handle.add_document(doc, i).unwrap();
        }
        fail.store(fail_write, Ordering::Release);
        let result = handle.close();
        if fail_write { assert!(result.unwrap_err().contains("injected root write failure")); }
        else { result.unwrap(); }
        // No retry, sleep, Arc clone or grace interval at this boundary.
        assert_eq!(Arc::strong_count(&handle.router), 1, "router still owned after close");
        for shard in &handle.shards {
            assert_eq!(Arc::strong_count(shard), 1, "shard still owned after close");
        }
        assert!(handle.closed.load(Ordering::Acquire));
        let mut doc = LucivyDocument::new();
        doc.add_u64(nid, 100);
        doc.add_text(body, "must be rejected");
        assert!(handle.add_document(doc, 100).is_err());
    }

    #[test]
    fn successful_close_releases_router_and_shards_at_return() { close_releases_actors_at_return(false); }

    #[test]
    fn failed_close_releases_router_and_shards_at_return() { close_releases_actors_at_return(true); }

    #[test]
    fn a_failed_close_still_stops_its_pools() {
        let (_scratch, dir) = tmp_dir("lucivy_close_folder_gone");
        let handle = ShardedHandle::create(&dir, &make_config(2)).unwrap();
        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();
        for i in 0..20u64 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("document {i}, never committed"));
            handle.add_document(doc, i).unwrap();
        }
        // The indexers may still be writing into the folder: retry its removal.
        let mut removed = Err(std::io::Error::other("not tried"));
        for _ in 0..100 {
            removed = std::fs::remove_dir_all(&dir);
            if removed.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        removed.unwrap();
        let err = handle.close().expect_err("the index folder is gone: the close must fail");
        assert!(!err.is_empty(), "the error says what failed");
        // An actor acknowledges its Shutdown, then the scheduler drops it:
        // give the last one a moment. Before the fix they lived on until the
        // process ended.
        let t0 = std::time::Instant::now();
        while handle.shards.iter().any(|s| Arc::strong_count(s) > 1)
            && t0.elapsed() < std::time::Duration::from_secs(2)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for (i, shard) in handle.shards.iter().enumerate() {
            assert_eq!(
                Arc::strong_count(shard),
                1,
                "shard_{i} is still held by an actor 2 s after the failed close ({err})"
            );
        }
        assert!(handle.closed.load(Ordering::Acquire), "a failed close leaves the handle closed ({err})");
    }

    /// **Dropping the handle commits what was queued** (4.3.1). The drop
    /// closed the shards directly: a document whose `Insert` the shard actor
    /// had already applied was committed, one still in its mailbox was lost,
    /// depending on timing. It goes through `close()` now. Twenty rounds, each
    /// adding 500 documents right before the drop, on four shards.
    #[test]
    fn test_drop_commits_the_writes_still_queued() {
        let (_scratch, dir) = tmp_dir("lucivy_drop_commits_queued");
        for round in 0..20u64 {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let handle = ShardedHandle::create(&dir, &make_config(4)).unwrap();
            let body = handle.field("body").unwrap();
            let nid = handle.field(NODE_ID_FIELD).unwrap();
            for i in 0..501u64 {
                let mut doc = LucivyDocument::new();
                doc.add_u64(nid, i);
                doc.add_text(body, &format!("document {i} of round {round}"));
                handle.add_document(doc, i).unwrap();
                if i == 0 {
                    handle.commit().unwrap();
                }
            }
            drop(handle);
            let reopened = ShardedHandle::open(&dir).unwrap();
            assert_eq!(reopened.num_docs(), 501, "round {round}: the documents added before the drop");
        }
    }

    /// **A shard without a writer no longer drops writes silently** (rag3db,
    /// 19 October 2026): a document sent to a shard whose writer was dropped
    /// was thrown away, and `add_document` then `commit` returned `Ok`. The
    /// next commit now reports it, as an error.
    #[test]
    fn test_writes_to_a_shard_without_writer_are_reported_by_commit() {
        let (_scratch, dir) = tmp_dir("lucivy_shard_without_writer");
        let handle = ShardedHandle::create(&dir, &make_config(1)).unwrap();
        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();
        handle.shard(0).unwrap().close().unwrap();
        let mut doc = LucivyDocument::new();
        doc.add_u64(nid, 1);
        doc.add_text(body, "a document whose shard has no writer any more");
        handle.add_document(doc, 1).unwrap();
        let e = handle.commit().unwrap_err();
        assert!(e.contains("not applied") && e.contains("no writer"), "{e}");
        // Reported once: the next commit has nothing left to say.
        assert!(handle.commit().is_ok());
    }

    #[test]
    fn test_create_and_search_multi_shard() {
        let (_scratch, dir) = tmp_dir("lucivy_sharded_multi");
        let config = make_config(3);
        let handle = ShardedHandle::create(&dir, &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..30 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            let text = if i % 3 == 0 {
                format!("rust programming language {i}")
            } else if i % 3 == 1 {
                format!("python scripting language {i}")
            } else {
                format!("java enterprise language {i}")
            };
            doc.add_text(body, &text);
            handle.add_document(doc, i).unwrap();
        }

        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 30);

        // Verify docs are distributed across shards
        let (counts, total) = handle.router_stats().unwrap();
        assert_eq!(total, 30);
        assert_eq!(counts.len(), 3);
        for &c in &counts {
            assert!(
                c > 0,
                "each shard should have at least one doc, got {:?}",
                counts
            );
        }

        // Search for "rust"
        let query: QueryConfig =
            serde_json::from_str(r#"{"type": "contains", "field": "body", "value": "rust"}"#)
                .unwrap();
        let results = handle.search(&query, 20, None).unwrap();
        assert_eq!(results.len(), 10, "should find 10 rust docs");
    }

    #[test]
    fn test_close_and_reopen() {
        let (_scratch, dir) = tmp_dir("lucivy_sharded_reopen");
        let config = make_config(2);

        // Create and insert
        {
            let handle = ShardedHandle::create(&dir, &config).unwrap();
            let body = handle.field("body").unwrap();
            let nid = handle.field(NODE_ID_FIELD).unwrap();

            for i in 0u64..20 {
                let mut doc = LucivyDocument::new();
                doc.add_u64(nid, i);
                doc.add_text(body, &format!("persistence test doc {i}"));
                handle.add_document(doc, i).unwrap();
            }
            handle.close().unwrap();
        }

        // Reopen
        let handle = ShardedHandle::open(&dir).unwrap();
        assert_eq!(handle.num_shards(), 2);

        // Reload readers to see committed data.
        for shard in &handle.shards {
            shard.reader.reload().unwrap();
        }
        assert_eq!(handle.num_docs(), 20);

        // Router state should be restored
        let (_, total) = handle.router_stats().unwrap();
        assert_eq!(total, 20);
    }

    #[test]
    fn test_delete_by_node_id() {
        let (_scratch, dir) = tmp_dir("lucivy_sharded_delete");
        let config = make_config(2);
        let handle = ShardedHandle::create(&dir, &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..10 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("deletable doc {i}"));
            handle.add_document(doc, i).unwrap();
        }
        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 10);

        // Delete node_id=5 — should target a single shard + resync counters
        handle.delete_by_node_id(5).unwrap();
        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 9);

        // Router doc counts should reflect the delete
        let (counts, total) = handle.router_stats().unwrap();
        assert_eq!(total, 9);
        assert_eq!(counts.iter().sum::<u64>(), 9);
    }

    #[test]
    fn test_blob_shard_storage() {
        use crate::blob_store::MemBlobStore;

        let store = std::sync::Arc::new(MemBlobStore::new());
        let _scratch = tempfile::Builder::new().prefix("lucivy-test-blob-shard-test-").tempdir().unwrap();
        let cache = _scratch.path().to_path_buf();

        let config = make_config(2);
        let storage = BlobShardStorage::new(store.clone(), "test_entity", &cache);
        let handle = ShardedHandle::create_with_storage(Box::new(storage), &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..20 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("blob persistence test doc {i}"));
            handle.add_document(doc, i).unwrap();
        }
        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 20);

        // Search works
        let query: QueryConfig = serde_json::from_str(
            r#"{"type": "contains", "field": "body", "value": "persistence"}"#,
        ).unwrap();
        let results = handle.search(&query, 10, None).unwrap();
        assert!(!results.is_empty());

        // Close and reopen from same blob store
        handle.close().unwrap();

        let storage2 = BlobShardStorage::new(store.clone(), "test_entity", &cache);
        let handle2 = ShardedHandle::open_with_storage(Box::new(storage2)).unwrap();
        for shard in &handle2.shards {
            shard.reader.reload().unwrap();
        }
        assert_eq!(handle2.num_docs(), 20);

        // Router state restored
        let (_, total) = handle2.router_stats().unwrap();
        assert_eq!(total, 20);

        // Search still works after reopen
        let results2 = handle2.search(&query, 10, None).unwrap();
        assert!(!results2.is_empty());

    }

    #[test]
    fn test_diag_rr_contains_search() {
        let (_scratch, dir) = tmp_dir("lucivy_diag_rr");
        let config: SchemaConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                {"name": "path", "type": "text", "stored": true},
                {"name": "content", "type": "text", "stored": true}
            ],
            "shards": 4,
            "balance_weight": 1.0
        })).unwrap();
        let handle = ShardedHandle::create(&dir, &config).unwrap();
        let path_f = handle.field("path").unwrap();
        let content_f = handle.field("content").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..100 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(path_f, &format!("file_{i}.rs"));
            doc.add_text(content_f, &format!("function test_{i}() {{ println!(\"hello\"); }}"));
            handle.add_document(doc, i).unwrap();
        }

        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 100);

        let query: QueryConfig = serde_json::from_str(
            r#"{"type": "contains", "field": "content", "value": "function"}"#
        ).unwrap();
        let results = handle.search(&query, 20, None).unwrap();
        eprintln!("diag_rr: {} results for 'function'", results.len());
        assert!(results.len() > 0, "should find docs with 'function'");
    }

    #[test]
    fn test_search_filtered_prefilter() {
        let (_scratch, dir) = tmp_dir("lucivy_sharded_prefilter");
        let config = make_config(2);
        let handle = ShardedHandle::create(&dir, &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        // Insert 20 docs, all containing "rust". node_ids 0..20.
        for i in 0u64..20 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("rust programming doc {i}"));
            handle.add_document(doc, i).unwrap();
        }
        handle.commit().unwrap();

        let query: QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "rust"
        })).unwrap();

        // Unfiltered: should find all 20.
        let all = handle.search(&query, 100, None).unwrap();
        assert_eq!(all.len(), 20);

        // Filtered: only allow node_ids {3, 7, 15}.
        let allowed: HashSet<u64> = [3, 7, 15].into_iter().collect();
        let filtered = handle.search_filtered(&query, 100, None, allowed.clone()).unwrap();

        assert_eq!(filtered.len(), 3, "should return exactly 3 results, got {}", filtered.len());

        // Verify all returned results have node_ids in the allowed set.
        for r in &filtered {
            let shard = handle.shard(r.shard_id).unwrap();
            let searcher = shard.reader.searcher();
            let seg_reader = searcher.segment_reader(r.doc_address.segment_ord);
            let node_col = seg_reader.fast_fields().u64(NODE_ID_FIELD).unwrap();
            let node_id = node_col.first(r.doc_address.doc_id).unwrap();
            assert!(
                allowed.contains(&node_id),
                "result node_id {} not in allowed set {:?}", node_id, allowed
            );
        }
    }

    #[test]
    fn test_ram_shard_storage() {
        let config = make_config(1);
        let storage = RamShardStorage::new();
        let handle = ShardedHandle::create_with_storage(Box::new(storage), &config).unwrap();

        let body = handle.field("body").unwrap();
        let nid = handle.field(NODE_ID_FIELD).unwrap();

        for i in 0u64..5 {
            let mut doc = LucivyDocument::new();
            doc.add_u64(nid, i);
            doc.add_text(body, &format!("rust programming {i}"));
            handle.add_document(doc, i).unwrap();
        }
        handle.commit().unwrap();
        assert_eq!(handle.num_docs(), 5);

        let query: QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "rust"
        })).unwrap();
        let results = handle.search(&query, 10, None).unwrap();
        assert_eq!(results.len(), 5);
    }

    #[test]
    fn test_multifield_string_query_bm25() {
        let _scratch = tempfile::Builder::new().prefix("lucivy-test-multifield-bm25-").tempdir().unwrap();
        let dir = _scratch.path().to_path_buf();
        let config: crate::query::SchemaConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                {"name": "title", "type": "text", "stored": true},
                {"name": "body", "type": "text", "stored": true},
                {"name": "score", "type": "f64", "fast": true},
            ],
            "shards": 2
        })).unwrap();
        let handle = ShardedHandle::create(dir.to_str().unwrap(), &config).unwrap();
        let title_f = handle.field("title").unwrap();
        let body_f = handle.field("body").unwrap();
        let nid_f = handle.field(NODE_ID_FIELD).unwrap();

        let docs = vec![
            ("Mutex locking", "The mutex lock mechanism is simple"),
            ("Spinlocks", "Multiple locks are held for spinlock"),
            ("Scheduling", "The scheduler handles locking primitives"),
            ("Unlocking", "Unlock the resource safely"),
            ("Clock hw", "This clock hardware has no lock"),
        ];
        for (i, (title, body)) in docs.iter().enumerate() {
            let mut doc = ld_lucivy::LucivyDocument::new();
            doc.add_u64(nid_f, i as u64);
            doc.add_text(title_f, title);
            doc.add_text(body_f, body);
            let score_f = handle.field("score").unwrap();
            doc.add_f64(score_f, i as f64);
            handle.add_document(doc, i as u64).unwrap();
        }
        handle.commit().unwrap();

        // Exact same structure as Python binding build_contains_split_multi_field:
        // boolean should [ boolean should [ contains "mutex" on title, contains "mutex" on body ],
        //                  boolean should [ contains "lock" on title, contains "lock" on body ] ]
        let query: crate::query::QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "boolean",
            "should": [
                {"type": "boolean", "should": [
                    {"type": "contains", "field": "title", "value": "mutex"},
                    {"type": "contains", "field": "body", "value": "mutex"},
                ]},
                {"type": "boolean", "should": [
                    {"type": "contains", "field": "title", "value": "lock"},
                    {"type": "contains", "field": "body", "value": "lock"},
                ]},
            ]
        })).unwrap();
        eprintln!("[TEST] boolean(boolean(contains x title, contains x body)) on 2 fields + f64, 2 shards, 5 docs");
        let results = handle.search(&query, 10, None).unwrap();
        eprintln!("[TEST] results: {}", results.len());
        assert!(!results.is_empty());
    }

    #[test]
    fn test_fuzzy_contains_small_dataset() {
        let _scratch = tempfile::Builder::new().prefix("lucivy-test-fuzzy-small-").tempdir().unwrap();
        let dir = _scratch.path().to_path_buf();
        let config: crate::query::SchemaConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                {"name": "body", "type": "text", "stored": true},
            ]
        })).unwrap();
        let handle = ShardedHandle::create(dir.to_str().unwrap(), &config).unwrap();
        let body_f = handle.field("body").unwrap();
        let nid_f = handle.field(NODE_ID_FIELD).unwrap();

        let docs = vec![
            "The mutex lock mechanism is simple",
            "Multiple locks are held for spinlock",
            "The scheduler handles locking primitives",
            "Unlock the resource safely",
            "This clock hardware has no lock",
        ];
        for (i, body) in docs.iter().enumerate() {
            let mut doc = ld_lucivy::LucivyDocument::new();
            doc.add_u64(nid_f, i as u64);
            doc.add_text(body_f, body);
            handle.add_document(doc, i as u64).unwrap();
        }
        handle.commit().unwrap();
        eprintln!("[FUZZY-TEST] {} docs indexed, 1 shard", handle.num_docs());

        // Exact contains "lock" should find 5 docs
        let q_exact: crate::query::QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "lock"
        })).unwrap();
        let r = handle.search(&q_exact, 100, None).unwrap();
        eprintln!("[FUZZY-TEST] contains 'lock': {} hits", r.len());
        assert_eq!(r.len(), 5);

        // Fuzzy "lok" d=1 should find "lock" → at least the 5 docs with "lock"
        let q_fuzzy: crate::query::QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "lok", "distance": 1
        })).unwrap();
        let r = handle.search(&q_fuzzy, 100, None).unwrap();
        eprintln!("[FUZZY-TEST] fuzzy 'lok' d=1: {} hits", r.len());

        // Fuzzy "lock" d=1 (exact match within distance) should also work
        let q_fuzzy2: crate::query::QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "lock", "distance": 1
        })).unwrap();
        let r2 = handle.search(&q_fuzzy2, 100, None).unwrap();
        eprintln!("[FUZZY-TEST] fuzzy 'lock' d=1: {} hits", r2.len());

        // Fuzzy "mutx" d=1 → "mutex"
        let q_fuzzy3: crate::query::QueryConfig = serde_json::from_value(serde_json::json!({
            "type": "contains", "field": "body", "value": "mutx", "distance": 1
        })).unwrap();
        let r3 = handle.search(&q_fuzzy3, 100, None).unwrap();
        eprintln!("[FUZZY-TEST] fuzzy 'mutx' d=1: {} hits", r3.len());

        assert!(r.len() > 0, "fuzzy 'lok' d=1 should find at least 1 doc");
    }
}
