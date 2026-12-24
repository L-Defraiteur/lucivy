//! **Tagged generations** (lucivy 4.4, the B way of `docs/lucivy/20-11-2026/02-conception-lucivy-4-4-la-voie-b.md` in
//! rag3db). A caller whose database names a generation of the index tags each commit with it (`commit_tagged`),
//! keeps on disk the last generation its database validated and the ones above (`release_below` lets the others go),
//! brings the four shards back to one of them (`revert_to`, all or nothing), or opens one for reading without
//! touching the directory (`open_read_only_at`).
//!
//! On disk, per shard: `meta.<g>.json`, a copy of `meta.json` taken at each tagged commit the shard took part in, and
//! `generations.json`, `{"kept": [...], "current": g}`, the generations it keeps a meta of. At the root:
//! `_shard_stats.<g>.bin` and `_generations.json`, the generations the caller keeps, the authority. Since 4.6 a tagged
//! commit writes nothing in a shard that took no change: a shard at generation `g` is its meta of the **floor** of
//! `g`, the highest of its generations at or below `g` that the root keeps or that is older than all the root keeps. A
//! shard's own generation is the payload of its `meta.json` (`lucivy-generation:<g>`), which merges and compactions
//! carry over: a revert cut between two shards is seen. The garbage collection and the deletion of consumed
//! dictionary pairs spare whatever a kept meta names (`ld_lucivy`), and `meta.json` carries `min_lucivy` so that an
//! older lucivy refuses the index instead of collecting the kept generations.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ld_lucivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use ld_lucivy::directory::{DirectoryLock, FileHandle, Lock, WatchCallback, WatchHandle, WritePtr};
use ld_lucivy::Directory;

use crate::handle::LucivyHandle;
use crate::shard_router::ShardRouter;
use crate::sharded_handle::{ShardStorage, ShardedHandle, SHARD_STATS_FILE};

const ROOT_GENERATIONS: &str = "_generations.json";
const PAYLOAD_PREFIX: &str = "lucivy-generation:";

fn stats_of(g: u64) -> String {
    format!("_shard_stats.{g}.bin")
}

fn state_json(kept: &[u64], current: u64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "kept": kept, "current": current })).unwrap()
}

fn parse_state(bytes: &[u8]) -> Result<(Vec<u64>, u64), String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| format!("{ROOT_GENERATIONS}: {e}"))?;
    let kept = v["kept"].as_array().map(|a| a.iter().filter_map(|g| g.as_u64()).collect()).unwrap_or_default();
    Ok((kept, v["current"].as_u64().unwrap_or(0)))
}

/// The generation a shard's `meta.json` carries, if tagged.
fn shard_generation(shard: &LucivyHandle) -> Result<Option<u64>, String> {
    let metas = shard.index.load_metas().map_err(|e| format!("meta.json: {e}"))?;
    Ok(metas.payload.as_deref().and_then(|p| p.strip_prefix(PAYLOAD_PREFIX)).and_then(|g| g.parse().ok()))
}

/// **The generations of a shard's own list that count** (lucivy 4.6): those the root keeps, and those older than
/// every generation the root keeps (a floor `release_below` left to a shard that took no change since). A generation
/// above them is the leftover of a commit cut before the root was written: never read.
fn valid_generations(own: &[u64], root_kept: &[u64]) -> Vec<u64> {
    let lowest = root_kept.iter().min().copied();
    let mut valid: Vec<u64> = own.iter().copied()
        .filter(|k| root_kept.contains(k) || lowest.is_some_and(|m| *k < m))
        .collect();
    valid.sort_unstable();
    valid.dedup();
    valid
}

/// **A kept meta brought back, marked for 4.6**: a meta written by an older lucivy says an older `min_lucivy`, and a
/// revert by 4.6 put it back verbatim — the index then said nowhere that an older lucivy must keep out, and one that
/// opened it would rewrite each shard's list from the root's and lose a floor (seen on an index tagged by 4.5.1, 30
/// November 2026). The bytes are kept as they are when the meta already says the floor of the written form, or a
/// newer version (`tagged_mark`).
fn marked_for_floors(meta: &[u8]) -> Result<Vec<u8>, String> {
    let mut value: serde_json::Value = serde_json::from_slice(meta).map_err(|e| e.to_string())?;
    // The floor of the written form, never the version that wrote the meta (23 December 2026): `tagged_mark`.
    // A kept meta brought back was durable when it was kept: the durable floor.
    let Some(mark) = ld_lucivy::index::tagged_mark(value["index_settings"]["min_lucivy"].as_str(), false) else {
        return Ok(meta.to_vec());
    };
    value["index_settings"]["min_lucivy"] = serde_json::Value::String(mark);
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Two metas that differ only by `min_lucivy`: the same content (a revert by 4.6 raises it in the meta it brings
/// back, not in the kept meta of an older lucivy).
fn same_content(a: &[u8], b: &[u8]) -> bool {
    let strip = |bytes: &[u8]| -> Option<serde_json::Value> {
        let mut v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        if let Some(settings) = v.get_mut("index_settings").and_then(|s| s.as_object_mut()) {
            settings.remove("min_lucivy");
        }
        Some(v)
    };
    matches!((strip(a), strip(b)), (Some(x), Some(y)) if x == y)
}

/// **The floor of `g`** among a shard's valid generations: the highest one at or below `g`. The shard's state at
/// generation `g` is its `meta.<floor>.json` (a shard that took no change since the floor is the same at `g`).
fn floor_of(valid: &[u64], g: u64) -> Option<u64> {
    valid.iter().copied().filter(|k| *k <= g).max()
}

/// **The tagged generations of an index directory, without opening it** (lucivy 4.6): the kept generations, ascending,
/// and the current one, as the root's `_generations.json` says. `commit_tagged` writes it last, once every shard that
/// moved has committed and kept its meta: `current` is the last generation fully committed. An untagged index says
/// `([], 0)`; a path that holds no index is an error. Reads two files, takes no lock: safe while another handle has the
/// index open.
pub fn tagged_generations_at(path: &str) -> Result<(Vec<u64>, u64), String> {
    let root = Path::new(path);
    if !root.join(crate::sharded_handle::SHARD_CONFIG_FILE).exists() {
        return Err(format!("no lucivy index in {path}"));
    }
    match std::fs::read(root.join(ROOT_GENERATIONS)) {
        Ok(bytes) => {
            let (mut kept, current) = parse_state(&bytes)?;
            kept.sort_unstable();
            Ok((kept, current))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Vec::new(), 0)),
        Err(e) => Err(format!("{path}/{ROOT_GENERATIONS}: {e}")),
    }
}

impl ShardedHandle {
    /// Whether this index commits by tagged generations.
    pub fn is_tagged(&self) -> bool {
        self.storage.root_file_exists(ROOT_GENERATIONS)
    }

    fn tagged_state(&self) -> Result<(Vec<u64>, u64), String> {
        if !self.is_tagged() {
            return Ok((Vec::new(), 0));
        }
        parse_state(&self.storage.read_root_file(ROOT_GENERATIONS)?)
    }

    /// **The tagged generations of each shard** (lucivy 4.6): its own `generations.json` lists the generations it
    /// keeps a `meta.<g>.json` of, among those that count (see `valid_generations`). A shard that took no change in a
    /// tagged commit writes nothing, and its state at that generation is its meta of the floor (`floor_of`).
    fn shard_generations(&self) -> Result<(Vec<u64>, u64, Vec<Vec<u64>>), String> {
        let (kept, current) = self.tagged_state()?;
        let owns = self.shards.iter()
            .map(|shard| valid_generations(&ld_lucivy::index::kept_tagged_generations(shard.index.directory()), &kept))
            .collect();
        Ok((kept, current, owns))
    }

    fn write_shard_own(shard: &LucivyHandle, i: usize, own: &[u64], current: u64) -> Result<(), String> {
        shard.index.directory().atomic_write(Path::new(ld_lucivy::index::TAGGED_GENERATIONS_FILE), &state_json(own, current))
            .map_err(|e| format!("shard_{i}: generations.json: {e}"))
    }

    /// Whether a shard's `meta.json` is, byte for byte, its meta of the floor of `current`: nothing committed since.
    fn is_at_its_floor(shard: &LucivyHandle, i: usize, own: &[u64], current: u64) -> Result<bool, String> {
        let Some(floor) = floor_of(own, current) else { return Ok(false) };
        let dir = shard.index.directory();
        let now = dir.atomic_read(Path::new("meta.json")).map_err(|e| format!("shard_{i}: meta.json: {e}"))?;
        match dir.atomic_read(&ld_lucivy::index::tagged_meta_path(floor)) {
            Ok(kept) => Ok(now == kept || same_content(&now, &kept)),
            Err(_) => Ok(false),
        }
    }

    fn delete_shard_meta(shard: &LucivyHandle, k: u64) -> Result<(), String> {
        match shard.index.directory().delete(&ld_lucivy::index::tagged_meta_path(k)) {
            Ok(()) | Err(DeleteError::FileDoesNotExist(_)) => Ok(()),
            Err(e) => Err(format!("meta.{k}.json: {e}")),
        }
    }

    /// **Commits as generation `g`** the shards that took a change, strictly above the current generation; a shard
    /// that took none is left untouched, nothing written in it (lucivy 4.6: a one-document commit wrote meta.json,
    /// generations.json twice, meta.<g>.json and .managed.json in each of the four shards, about 12 of the 44 files
    /// a caller syncs for it). Its state at `g` is its meta of the floor. A shard that keeps no generation yet (the
    /// first tagged commit) always commits. The tagged generations from the last released one up stay on disk until
    /// `release_below`.
    pub fn commit_tagged(&self, g: u64) -> Result<(), String> {
        // What visible commits wrote without a sync is synced first (lucivy 4.7.0): the generation tagged here names it.
        self.sync_deferred_writes()?;
        let (mut kept, current, owns) = self.shard_generations()?;
        if g <= current && !kept.is_empty() {
            return Err(format!("commit_tagged({g}): the index is at generation {current}, a tagged commit goes above it"));
        }
        // Every change accepted so far has reached its shard: the shards that took one are known.
        self.drain_pipeline();
        // A shard moved since its floor if its writer took a change, or if its meta.json is no longer the meta of its
        // floor: a commit that made no generation (`commit_keeping_generation`, `close`) committed changes and cleared
        // the written flag, and those changes belong to `g` (1 December 2026: taken for unmoved, such a shard kept its
        // older floor, and `revert_to(g)` brought rag3weaver's index back empty). A merge also rewrites meta.json: the
        // shard then commits for nothing, which is only a few writes.
        let mut touched: Vec<usize> = Vec::new();
        for (i, shard) in self.shards.iter().enumerate() {
            if shard.has_written() || owns[i].is_empty() || !Self::is_at_its_floor(shard, i, &owns[i], current)? {
                touched.push(i);
            }
        }
        for (i, shard) in self.shards.iter().enumerate() {
            if touched.contains(&i) {
                // generations.json names g before the commit and before meta.<g>.json: a merge that collects in
                // between keeps it, and the shard is marked tagged before its commit, so that its meta.json already
                // says min_lucivy. A cut commit leaves g in this list only, above the root: it does not count.
                let mut own = owns[i].clone();
                own.push(g);
                Self::write_shard_own(shard, i, &own, g)?;
                *shard.next_payload.lock().map_err(|_| "payload lock poisoned")? = Some(format!("{PAYLOAD_PREFIX}{g}"));
            } else {
                // Changes counted on every shard before the router picked one: none reached this one.
                shard.mark_committed();
                // A meta.<g>.json left by a commit of g cut before the root was written, g now used again: it would
                // become this shard's floor. It goes, and the list that named it.
                if shard.index.directory().exists(&ld_lucivy::index::tagged_meta_path(g)).unwrap_or(false) {
                    Self::delete_shard_meta(shard, g).map_err(|e| format!("shard_{i}: {e}"))?;
                    Self::write_shard_own(shard, i, &owns[i], current)?;
                }
            }
        }
        #[cfg(feature = "failpoints")]
        let committed = if fail::eval("tagged::before_commit", |_| ()).is_some() {
            Err(format!("commit_tagged({g}): injected failure before the shards commit"))
        } else {
            self.commit_shards(Some(&touched))
        };
        #[cfg(not(feature = "failpoints"))]
        let committed = self.commit_shards(Some(&touched));
        for &i in &touched {
            self.shards[i].next_payload.lock().map_err(|_| "payload lock poisoned")?.take();
        }
        committed?;
        for &i in &touched {
            let shard = &self.shards[i];
            // The dictionary fold rewrites meta.json in the background after a commit: the copy waits for it, and
            // takes a meta.json that says generation g, never an earlier one.
            shard.index.dictionary_fold().wait_settled();
            if shard_generation(shard)? != Some(g) {
                return Err(format!("commit_tagged({g}): shard_{i}'s meta.json does not say generation {g} after its commit"));
            }
            let dir = shard.index.directory();
            let meta = dir.atomic_read(Path::new("meta.json")).map_err(|e| format!("shard_{i}: meta.json: {e}"))?;
            dir.atomic_write(&ld_lucivy::index::tagged_meta_path(g), &meta).map_err(|e| format!("shard_{i}: meta.{g}.json: {e}"))?;
        }
        #[cfg(feature = "failpoints")]
        if fail::eval("tagged::before_root", |_| ()).is_some() {
            return Err(format!("commit_tagged({g}): injected death before the root names it"));
        }
        kept.push(g);
        let stats = self.storage.read_root_file(SHARD_STATS_FILE)?;
        self.storage.write_root_file(&stats_of(g), &stats)?;
        // Last: the root names g once every shard that moved keeps it.
        self.storage.write_root_file(ROOT_GENERATIONS, &state_json(&kept, g))
    }

    /// The caller's database has durably validated `g`: every tagged generation below `g` goes; their files leave at
    /// the next garbage collection. Never `g` itself, nor anything above. A shard keeps its floor of the lowest
    /// generation left, even below `g` (lucivy 4.6): a shard that took no change since is that floor.
    pub fn release_below(&self, g: u64) -> Result<(), String> {
        let (kept, current, owns) = self.shard_generations()?;
        let (gone, stay): (Vec<u64>, Vec<u64>) = kept.into_iter().partition(|k| *k < g);
        let anchor = stay.first().copied().unwrap_or(current);
        let mut drop_metas: Vec<(usize, Vec<u64>)> = Vec::new();
        for (i, shard) in self.shards.iter().enumerate() {
            let floor = floor_of(&owns[i], anchor);
            let keep: Vec<u64> = owns[i].iter().copied().filter(|k| *k >= g || Some(*k) == floor).collect();
            Self::write_shard_own(shard, i, &keep, current)?;
            drop_metas.push((i, owns[i].iter().copied().filter(|k| !keep.contains(k)).collect()));
        }
        self.storage.write_root_file(ROOT_GENERATIONS, &state_json(&stay, current))?;
        for (i, metas) in drop_metas {
            for k in metas {
                Self::delete_shard_meta(&self.shards[i], k)?;
            }
        }
        for k in gone {
            self.storage.delete_root_file(&stats_of(k))?;
        }
        Ok(())
    }

    /// Brings one shard back to the meta it is given, and reopens it from the disk.
    fn set_shard_meta(shard: &LucivyHandle, meta: &[u8]) -> Result<(), String> {
        shard.reopen_writer_after(|| {
            // Under the meta lock a reader reloading holds from its read of meta.json to the opening of the dictionary
            // it names (24 December 2026): a reader that read the meta of before cannot open its dictionary in
            // between. Taken here, on the caller's thread, and released before the reader's reload below.
            let _meta_lock = shard.index.directory().acquire_lock(&ld_lucivy::directory::META_LOCK)
                .map_err(|e| format!("meta lock: {e}"))?;
            shard.index.directory().atomic_write(Path::new("meta.json"), meta).map_err(|e| format!("meta.json: {e}"))?;
            shard.index.reload_sfx_dictionary().map_err(|e| format!("dictionary: {e}"))
        })?;
        shard.reader.reload().map_err(|e| format!("reader: {e}"))
    }

    /// Brings the four shards back to generation `g`, kept on disk: all or nothing. Each shard goes back to its floor
    /// of `g` (lucivy 4.6), untouched if it is already there. The generations above are forgotten, their meta files
    /// deleted, their documents gone with their segments.
    pub fn revert_to(&self, g: u64) -> Result<(), String> {
        self.ensure_writable_for_tagged()?;
        let (kept, _, owns) = self.shard_generations()?;
        if !kept.contains(&g) {
            return Err(format!("revert_to({g}): not a kept generation (kept: {kept:?})"));
        }
        let mut done: Vec<(usize, Vec<u8>)> = Vec::new();
        for (i, shard) in self.shards.iter().enumerate() {
            let dir = shard.index.directory();
            let step = (|| -> Result<Option<Vec<u8>>, String> {
                #[cfg(feature = "failpoints")]
                if fail::eval("tagged::revert_shard", |_| ()).is_some() {
                    return Err(format!("shard_{i}: injected failure"));
                }
                let floor = floor_of(&owns[i], g).ok_or_else(|| format!("shard_{i} keeps no generation at or below {g}"))?;
                let before = dir.atomic_read(Path::new("meta.json")).map_err(|e| format!("shard_{i}: meta.json: {e}"))?;
                let target = dir.atomic_read(&ld_lucivy::index::tagged_meta_path(floor)).map_err(|e| format!("shard_{i}: meta.{floor}.json: {e}"))?;
                let target = marked_for_floors(&target).map_err(|e| format!("shard_{i}: meta.{floor}.json: {e}"))?;
                if before == target {
                    return Ok(None);
                }
                Self::set_shard_meta(shard, &target).map_err(|e| format!("shard_{i}: {e}"))?;
                Ok(Some(before))
            })();
            match step {
                Ok(Some(before)) => done.push((i, before)),
                Ok(None) => {}
                Err(e) => {
                    // All or nothing: the shards already back go forward again.
                    for (j, before) in done.into_iter().rev() {
                        Self::set_shard_meta(&self.shards[j], &before).map_err(|e2| format!("{e}; and shard_{j} could not go forward again: {e2}"))?;
                    }
                    return Err(format!("revert_to({g}): {e}; every shard is left where it was"));
                }
            }
        }
        let stats = self.storage.read_root_file(&stats_of(g))?;
        self.storage.write_root_file(SHARD_STATS_FILE, &stats)?;
        *self.router.lock().map_err(|_| "router lock poisoned")? = ShardRouter::from_bytes(&stats)?;
        let (below, above): (Vec<u64>, Vec<u64>) = kept.into_iter().partition(|k| *k <= g);
        for (i, shard) in self.shards.iter().enumerate() {
            let own: Vec<u64> = owns[i].iter().copied().filter(|k| *k <= g).collect();
            Self::write_shard_own(shard, i, &own, g)?;
        }
        self.storage.write_root_file(ROOT_GENERATIONS, &state_json(&below, g))?;
        for k in above {
            for shard in &self.shards {
                let _ = Self::delete_shard_meta(shard, k);
            }
            self.storage.delete_root_file(&stats_of(k))?;
        }
        Ok(())
    }

    /// **A commit that makes no new version of the caller's database**: a maintenance (purge, compaction), a rebuild,
    /// documents set aside by rule. On a tagged index, where `commit()` is refused, its meta.json keeps the current
    /// generation in its payload and no generation is made; `revert_to` a kept generation still brings back what that
    /// generation held. Untagged, a plain commit.
    pub fn commit_keeping_generation(&self) -> Result<(), String> {
        if !self.is_tagged() {
            return self.commit_inner();
        }
        let (_, current) = self.tagged_state()?;
        for shard in &self.shards {
            *shard.next_payload.lock().map_err(|_| "payload lock poisoned")? = Some(format!("{PAYLOAD_PREFIX}{current}"));
        }
        let committed = self.commit_inner();
        for shard in &self.shards {
            shard.next_payload.lock().map_err(|_| "payload lock poisoned")?.take();
        }
        committed
    }

    /// **A visible commit** (lucivy 4.7.0): what was added and deleted becomes searchable (segments written, dictionary
    /// folded, readers reloaded), **without syncing anything to the disk** and without a new generation. It is
    /// `commit_keeping_generation` with the syncs deferred: the next `commit_tagged` (or `close`) syncs what this one
    /// wrote, then makes it durable. A process death loses nothing (the page cache survives it); a power cut may lose
    /// what was not synced, and the index then opens at the last durable generation (a shard whose `meta.json` is lost
    /// or torn comes back to its kept `meta.<g>.json`). On a storage without a local root, a plain
    /// `commit_keeping_generation`.
    pub fn commit_visible(&self) -> Result<(), String> {
        let Some(root) = self.storage.local_root() else { return self.commit_keeping_generation() };
        ld_lucivy::directory::deferred_sync::begin(&root);
        let committed = self.commit_keeping_generation();
        ld_lucivy::directory::deferred_sync::end(&root);
        committed
    }

    /// Syncs what visible commits deferred (see [`commit_visible`](Self::commit_visible)); nothing when none did.
    pub(crate) fn sync_deferred_writes(&self) -> Result<(), String> {
        if let Some(root) = self.storage.local_root() {
            ld_lucivy::directory::deferred_sync::sync_pending(&root).map_err(|e| format!("cannot sync the deferred writes: {e}"))?;
        }
        Ok(())
    }

    /// **Drops every change not yet committed** (lucivy 4.6): the documents added and deleted since the last commit,
    /// on every shard, and what the router recorded of them. For a caller whose tagged commit failed before the
    /// shards committed: its changes are dropped, then `revert_to` brings the index back to the generation its database
    /// keeps (a revert refuses uncommitted documents). The readers see nothing: they only ever saw the last commit.
    pub fn discard_uncommitted(&self) -> Result<(), String> {
        if self.read_only {
            return Err("a read-only handle has nothing to discard".into());
        }
        // Every change accepted so far has reached its shard, and is dropped there.
        self.drain_pipeline();
        for (i, shard) in self.shards.iter().enumerate() {
            if shard.has_uncommitted() {
                let mut guard = shard.writer.lock().map_err(|_| format!("shard_{i}: writer lock poisoned"))?;
                if let Some(writer) = guard.as_mut() {
                    writer.rollback().map_err(|e| format!("shard_{i}: rollback: {e}"))?;
                }
            }
            shard.next_payload.lock().map_err(|_| "payload lock poisoned")?.take();
            shard.mark_committed();
        }
        // The router counted the dropped documents (their node ids and tokens): back to the last commit's state.
        let router = if self.storage.root_file_exists(SHARD_STATS_FILE) {
            ShardRouter::from_bytes(&self.storage.read_root_file(SHARD_STATS_FILE)?)?
        } else {
            let config = crate::query::SchemaConfig::from_stored_json(&self.storage.read_root_file(crate::sharded_handle::SHARD_CONFIG_FILE)?)
                .map_err(|e| format!("cannot parse shard config: {e}"))?;
            ShardRouter::with_options(self.shards.len(), config.df_threshold.unwrap_or(5000), config.balance_weight.unwrap_or(0.2))
        };
        *self.router.lock().map_err(|_| "router lock poisoned")? = router;
        self.has_deletes.store(false, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// A maintenance of a tagged index commits nothing of its caller's: documents not yet committed would land
    /// outside every generation.
    pub(crate) fn ensure_no_untagged_documents(&self) -> Result<(), String> {
        if self.is_tagged() && self.shards.iter().any(|s| s.has_uncommitted()) {
            return Err("this index is tagged (lucivy 4.4): commit_tagged(<generation>) the pending documents before a maintenance".into());
        }
        Ok(())
    }

    /// The payload a commit that makes no new generation writes on a tagged index (`close`); `None` untagged.
    pub(crate) fn payload_of_current_generation(&self) -> Result<Option<String>, String> {
        if !self.is_tagged() {
            return Ok(None);
        }
        let (_, current) = self.tagged_state()?;
        Ok(Some(format!("{PAYLOAD_PREFIX}{current}")))
    }

    /// **The shards whose `meta.json` names a generation above the root's current one** (lucivy 4.6.3): a
    /// `commit_tagged` cut after they committed and before the root named the generation. `close` leaves them as they
    /// are, as a death would; `tagged_generations` says them, `revert_to` brings them back. Empty untagged.
    pub(crate) fn shards_ahead_of_the_root(&self) -> Result<Vec<(usize, u64)>, String> {
        if !self.is_tagged() {
            return Ok(Vec::new());
        }
        let (_, current) = self.tagged_state()?;
        let mut ahead = Vec::new();
        for (i, shard) in self.shards.iter().enumerate() {
            if let Some(at) = shard_generation(shard)? {
                if at > current {
                    ahead.push((i, at));
                }
            }
        }
        Ok(ahead)
    }

    /// The commits that bypass `commit_inner` write a `meta.json` with no generation: refused on a tagged index.
    pub(crate) fn refuse_untagged_bypass(&self, what: &str) -> Result<(), String> {
        if self.is_tagged() {
            return Err(format!("this index is tagged (lucivy 4.4): {what} would commit outside every generation; commit_tagged or commit_keeping_generation"));
        }
        Ok(())
    }

    fn ensure_writable_for_tagged(&self) -> Result<(), String> {
        if self.read_only {
            return Err("a read-only handle does not revert".into());
        }
        if self.shards.iter().any(|s| s.has_uncommitted()) {
            return Err("uncommitted documents: commit or drop them before a revert".into());
        }
        Ok(())
    }

    /// The tagged generations on disk, ascending, and the current one. A shard whose `meta.json` names a generation
    /// outside what the directory says (a revert cut between two shards) is said, by name. A shard that took no
    /// change since its floor of the current generation names that floor (lucivy 4.6), or the current generation
    /// after a commit that keeps it.
    pub fn tagged_generations(&self) -> Result<(Vec<u64>, u64), String> {
        let (kept, current, owns) = self.shard_generations()?;
        if kept.is_empty() {
            return Ok((kept, current));
        }
        for (i, shard) in self.shards.iter().enumerate() {
            let at = shard_generation(shard)?;
            let floor = floor_of(&owns[i], current);
            if !(floor.is_some() && at >= floor && at <= Some(current)) {
                return Err(format!(
                    "shard_{i} is at generation {at:?}, its floor of {current} is {floor:?} and the directory at {current}: a revert was cut — revert_to({current}) or rebuild"
                ));
            }
        }
        Ok((kept, current))
    }

    /// Opens generation `g` of a directory for reading only: nothing written, nothing deleted.
    pub fn open_read_only_at(path: &str, g: u64) -> Result<ShardedHandle, String> {
        let storage = GenerationStorage { base: PathBuf::from(path), g };
        if !storage.root_file_exists(&stats_of(g)) {
            return Err(format!("generation {g} is not kept in {path}"));
        }
        let mut handle = ShardedHandle::open_with_storage(Box::new(storage))?;
        handle.read_only = true;
        Ok(handle)
    }
}

/// The storage of one kept generation, read-only.
struct GenerationStorage {
    base: PathBuf,
    g: u64,
}

impl GenerationStorage {
    fn root_name(&self, name: &str) -> String {
        if name == SHARD_STATS_FILE { stats_of(self.g) } else { name.to_string() }
    }
}

impl ShardStorage for GenerationStorage {
    fn create_shard_handle(&self, _shard_id: usize, _config: &crate::query::SchemaConfig) -> Result<LucivyHandle, String> {
        Err("a kept generation is read-only".into())
    }

    fn open_shard_handle(&self, shard_id: usize) -> Result<LucivyHandle, String> {
        let shard_dir = self.base.join(format!("shard_{shard_id}"));
        let inner = crate::directory::NativeDirectory::open(shard_dir.to_str().unwrap())
            .map_err(|e| format!("cannot open shard_{shard_id} dir: {e}"))?;
        // The shard at generation g is its meta of the floor of g (lucivy 4.6).
        let (root_kept, _) = parse_state(&self.read_root_file(ROOT_GENERATIONS)?)?;
        let own = valid_generations(&ld_lucivy::index::kept_tagged_generations(&inner), &root_kept);
        let floor = floor_of(&own, self.g)
            .filter(|f| shard_dir.join(ld_lucivy::index::tagged_meta_path(*f)).exists())
            .ok_or_else(|| format!("shard_{shard_id} does not keep generation {}", self.g))?;
        LucivyHandle::open_read_only(GenerationDirectory { inner: Box::new(inner), meta: ld_lucivy::index::tagged_meta_path(floor) })
    }

    fn write_root_file(&self, name: &str, _data: &[u8]) -> Result<(), String> {
        Err(format!("a kept generation is read-only: cannot write {name}"))
    }

    fn read_root_file(&self, name: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.base.join(self.root_name(name))).map_err(|e| format!("cannot read {name}: {e}"))
    }

    fn root_file_exists(&self, name: &str) -> bool {
        self.base.join(self.root_name(name)).exists()
    }

    fn drop_storage(&self, _num_shards: usize) -> Result<(), String> {
        Err("a kept generation is read-only".into())
    }
}

/// A shard directory seen at one kept generation: `meta.json` is read from `meta.<g>.json`, nothing is written.
#[derive(Clone, Debug)]
struct GenerationDirectory {
    inner: Box<dyn Directory>,
    meta: PathBuf,
}

impl GenerationDirectory {
    fn map<'a>(&'a self, path: &'a Path) -> &'a Path {
        if path == Path::new("meta.json") { &self.meta } else { path }
    }

    fn read_only(path: &Path) -> std::io::Error {
        std::io::Error::other(format!("a kept generation is read-only: {}", path.display()))
    }
}

impl Directory for GenerationDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.inner.get_file_handle(self.map(path))
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        Err(DeleteError::IoError { io_error: Arc::new(Self::read_only(path)), filepath: path.to_path_buf() })
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(self.map(path))
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        Err(OpenWriteError::IoError { io_error: Arc::new(Self::read_only(path)), filepath: path.to_path_buf() })
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.inner.atomic_read(self.map(path))
    }

    fn atomic_write(&self, path: &Path, _data: &[u8]) -> std::io::Result<()> {
        Err(Self::read_only(path))
    }

    fn sync_directory(&self) -> std::io::Result<()> {
        Ok(())
    }

    /// A reader may take the meta lock; nothing is written here, so a lock held in memory only is enough.
    fn acquire_lock(&self, _lock: &Lock) -> Result<DirectoryLock, LockError> {
        Ok(DirectoryLock::from(Box::new(())))
    }

    fn watch(&self, _watch_callback: WatchCallback) -> ld_lucivy::Result<WatchHandle> {
        Ok(WatchHandle::empty())
    }
}
