//! # Count the word ids of a shard dictionary that have no text
//!
//! A dictionary index (`sfx_version` 4) gives every word a global id, minted
//! by the indexers and counted in `meta.json` (`sfx_dictionary.next_ids`); the
//! text of an id lives in a generation of the dictionary or in the pending
//! pair of the segment that minted it. A segment cites its words by id, through
//! its `.gmap`. An id a live segment cites and no dictionary part holds a text
//! for is a word that can no longer be found: the documents that hold it lost
//! it.
//!
//! This tool opens an index **for reading only** (no writer, no lock taken for
//! writing, nothing written) and, for every shard and every field of the
//! dictionary, prints numbers only, never a word or an id:
//!
//! - the words minted (`next_ids`);
//! - the minted ids without a text (every id below `next_ids`);
//! - of those, the ids a live segment still cites, and the segments citing them;
//! - the live documents touched: those whose postings hold at least one cited id
//!   without a text (counted exactly, from each segment's `.sfxpost`).
//!
//! An id without a text that no live segment cites is not a loss (a dead text a
//! compaction let go, or an id of a segment that was never committed): it is
//! counted, and left out of the verdict.
//!
//! The path is either an index (a `meta.json` in it) or a directory of shards
//! (`shard_0`, `shard_1`, … each an index). The tool refuses a directory whose
//! writer lock is held: run it on a copy, never on an index in service.
//!
//! ```text
//! cargo run --example count_dictionary_ids_without_text -- /data/copies/orchard-index
//! ```
//!
//! Exit code: 0 when nothing is lost, 2 when some cited ids have no text, 1 on
//! an error (the writer lock held included).

use std::io::Write;
use std::path::{Path, PathBuf};

use ld_lucivy::directory::{MmapDirectory, INDEX_WRITER_LOCK};
use ld_lucivy::suffix_fst::gmap::GmapReader;
use ld_lucivy::suffix_fst::sfxpost_v2::SfxPostReaderV2;
use ld_lucivy::{Index, SegmentReader};

const USAGE: &str = "\
usage : count_dictionary_ids_without_text <chemin>

Compte, par shard et par champ du dictionnaire de suffixes, les mots frappés,
ceux sans texte, et les documents touchés. N'affiche que des nombres.

<chemin> : un index (un meta.json dans le dossier) ou un dossier de shards
(shard_0, shard_1, … chacun un index). Lecture seule ; refuse un dossier dont
le verrou d'écrivain est tenu. À lancer sur une copie.

exemple : count_dictionary_ids_without_text /data/copies/orchard-index

code de sortie : 0 rien de perdu, 2 des mots perdus, 1 erreur";

/// The counts of one field of one shard's dictionary.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FieldCount {
    pub field_id: u32,
    /// `next_ids` of the field, as the opened `meta.json` names it.
    pub minted: u64,
    /// Ids below `minted` that no opened dictionary part holds a text for.
    pub without_text: u64,
    /// Distinct ids cited by a live segment's `.gmap` and without a text: the words lost.
    pub cited_without_text: u64,
    /// Live segments citing at least one id without a text.
    pub segments_touched: u64,
    /// Live documents whose postings hold at least one cited id without a text.
    pub documents_touched: u64,
    /// Touched segments whose `.sfxpost` could not be read: their documents are not counted.
    pub segments_without_postings: u64,
}

/// The counts of one shard (or of the index itself, `shard: None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardCount {
    pub shard: Option<usize>,
    pub fields: Vec<FieldCount>,
}

impl ShardCount {
    pub fn lost(&self) -> u64 {
        self.fields.iter().map(|f| f.cited_without_text).sum()
    }
}

/// Whether a writer holds `dir`'s writer lock. The lock file is opened for reading only; a shared lock is tried
/// and given back at once, which a writer holding its exclusive lock refuses. No file is created.
pub fn writer_lock_held(dir: &Path) -> Result<bool, String> {
    let path = dir.join(&INDEX_WRITER_LOCK.filepath);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{} : lecture du verrou impossible ({e})", path.display())),
    };
    let free = fs4::fs_std::FileExt::try_lock_shared(&file)
        .map_err(|e| format!("{} : essai du verrou impossible ({e})", path.display()))?;
    // Dropping the file gives the shared lock back.
    drop(file);
    Ok(!free)
}

/// The indexes under `path`: itself when it holds a `meta.json`, else its `shard_<n>` directories, in order.
pub fn shards_of(path: &Path) -> Result<Vec<(Option<usize>, PathBuf)>, String> {
    if path.join("meta.json").is_file() {
        return Ok(vec![(None, path.to_path_buf())]);
    }
    let entries = std::fs::read_dir(path).map_err(|e| format!("{} : lecture impossible ({e})", path.display()))?;
    let mut shards = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("{} : lecture impossible ({e})", path.display()))?;
        let name = entry.file_name();
        let Some(n) = name.to_str().and_then(|n| n.strip_prefix("shard_")).and_then(|n| n.parse::<usize>().ok()) else { continue };
        if entry.path().join("meta.json").is_file() {
            shards.push((Some(n), entry.path()));
        }
    }
    if shards.is_empty() {
        return Err(format!("{} : ni meta.json, ni dossier shard_<n> avec un meta.json", path.display()));
    }
    shards.sort_by_key(|(n, _)| *n);
    Ok(shards)
}

/// Count one index, opened for reading only.
pub fn count_index(dir: &Path) -> Result<Vec<FieldCount>, String> {
    let directory = MmapDirectory::open(dir).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let index = Index::open(directory).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let Some(dictionary) = index.sfx_dictionary() else { return Ok(Vec::new()) };
    let meta = dictionary.meta();
    let segments = index.searchable_segments().map_err(|e| format!("{} : segments illisibles ({e})", dir.display()))?;
    let readers = segments.iter().map(SegmentReader::open).collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{} : segment illisible ({e})", dir.display()))?;

    let mut field_ids: Vec<u32> = meta.next_ids.keys().copied().chain(meta.field_ids.iter().copied())
        .chain(readers.iter().flat_map(|r| r.sfx_fields().map(|f| f.field_id()).collect::<Vec<_>>()))
        .collect();
    field_ids.sort_unstable();
    field_ids.dedup();

    let mut counts = Vec::new();
    for field_id in field_ids {
        let texts = dictionary.field(field_id).and_then(|f| f.termtexts_reader());
        let has_text = |id: u32| texts.as_ref().is_some_and(|t| t.text(id).is_some());
        let minted = meta.next_ids.get(&field_id).copied().unwrap_or(0);
        let without_text = (0..minted).filter(|&id| !has_text(id as u32)).count() as u64;
        let mut count = FieldCount { field_id, minted, without_text, ..Default::default() };
        let mut cited = std::collections::BTreeSet::new();
        for reader in &readers {
            let Some(field) = reader.sfx_fields().find(|f| f.field_id() == field_id) else { continue };
            let Some(gmap_file) = reader.sfx_index_file("gmap", field) else { continue };
            let gmap_bytes = gmap_file.read_bytes().map_err(|e| format!("{} : .gmap illisible ({e})", dir.display()))?;
            let gmap = GmapReader::open(gmap_bytes.as_slice()).ok_or_else(|| format!("{} : .gmap invalide", dir.display()))?;
            // Local ordinals whose global id has no text.
            let lost_locals: Vec<u32> = gmap.iter().enumerate()
                .filter(|&(_, global)| !has_text(global))
                .map(|(local, global)| { cited.insert(global); local as u32 })
                .collect();
            if lost_locals.is_empty() {
                continue;
            }
            count.segments_touched += 1;
            // The segment's postings, by local ordinal (no `.gmap` given to the reader).
            let postings = reader.sfxpost_file(field).or_else(|| reader.sfx_index_file("sfxpost", field))
                .and_then(|f| f.read_bytes().ok())
                .and_then(SfxPostReaderV2::open_owned);
            let Some(postings) = postings else {
                count.segments_without_postings += 1;
                continue;
            };
            let alive = reader.alive_bitset();
            let mut touched = vec![false; reader.max_doc() as usize];
            for local in lost_locals {
                postings.for_each_doc(local, |doc, _| {
                    if (doc as usize) < touched.len() && alive.is_none_or(|a| a.is_alive(doc)) {
                        touched[doc as usize] = true;
                    }
                });
            }
            count.documents_touched += touched.iter().filter(|&&t| t).count() as u64;
        }
        count.cited_without_text = cited.len() as u64;
        counts.push(count);
    }
    Ok(counts)
}

/// Check the locks, count every shard, print, and give the exit code.
pub fn count_path(path: &Path) -> Result<Vec<ShardCount>, String> {
    let shards = shards_of(path)?;
    let held = |shards: &[(Option<usize>, PathBuf)]| -> Result<Option<PathBuf>, String> {
        for (_, dir) in shards {
            if writer_lock_held(dir)? {
                return Ok(Some(dir.clone()));
            }
        }
        Ok(None)
    };
    if let Some(dir) = held(&shards)? {
        return Err(format!("{} : le verrou d'écrivain est tenu, l'index est en service ; lancer l'outil sur une copie", dir.display()));
    }
    let mut counts = Vec::new();
    for (shard, dir) in &shards {
        counts.push(ShardCount { shard: *shard, fields: count_index(dir)? });
    }
    // A writer that opened while we read: the counts may describe an index that moved.
    if let Some(dir) = held(&shards)? {
        return Err(format!("{} : un écrivain a pris le verrou pendant la lecture, l'index est en service ; lancer l'outil sur une copie", dir.display()));
    }
    Ok(counts)
}

/// The tool, arguments without the program name: prints to `out`, returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write) -> i32 {
    let path = match args {
        [one] if one != "-h" && one != "--help" => PathBuf::from(one),
        [one] if one == "-h" || one == "--help" => {
            let _ = writeln!(out, "{USAGE}");
            return 0;
        }
        _ => {
            let _ = writeln!(out, "{USAGE}");
            return 1;
        }
    };
    let counts = match count_path(&path) {
        Ok(counts) => counts,
        Err(e) => {
            let _ = writeln!(out, "erreur : {e}");
            return 1;
        }
    };
    let mut lost = 0;
    let mut not_cited = 0;
    for shard in &counts {
        let label = match shard.shard {
            Some(n) => format!("shard {n}"),
            None => "index".to_string(),
        };
        if shard.fields.is_empty() {
            let _ = writeln!(out, "{label} : pas de dictionnaire de suffixes");
        }
        for f in &shard.fields {
            let _ = write!(out,
                "{label}, champ {} : {} mots frappés, {} sans texte, dont {} cités par {} segment(s), {} document(s) touché(s)",
                f.field_id, f.minted, f.without_text, f.cited_without_text, f.segments_touched, f.documents_touched);
            if f.segments_without_postings > 0 {
                let _ = write!(out, " ({} segment(s) sans postings lisibles, leurs documents non comptés)", f.segments_without_postings);
            }
            let _ = writeln!(out);
            not_cited += f.without_text.saturating_sub(f.cited_without_text);
        }
        lost += shard.lost();
    }
    if not_cited > 0 {
        let _ = writeln!(out, "note : {not_cited} identifiant(s) sans texte qu'aucun segment vivant ne cite : pas une perte");
    }
    if lost == 0 {
        let _ = writeln!(out, "ok");
        0
    } else {
        let _ = writeln!(out, "perdu : {lost} identifiants sans texte");
        2
    }
}

#[allow(dead_code)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args, &mut std::io::stdout().lock());
    std::process::exit(code);
}
