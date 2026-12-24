//! # Check that every file an index's live segments need is on disk
//!
//! A segment is a set of files named after its id: the fixed ones (`.idx`,
//! `.term`, `.store`, `.fast`, `.fieldnorm`, `.pos`, `.offsets`, `.del` when it
//! has deletes) and, per field of the suffix index, the registry files
//! (`.sfxpost`, `.gmap`, `.word_sfxpost`, …). A missing file does not always
//! show at opening: a missing `.sfxpost` lets the index open and fails every
//! search later; a missing `.gmap` changes the rank and says nothing.
//!
//! This tool asks lucivy itself which files each live segment needs, with the
//! very rule its garbage collection and its checksum walk use
//! (`SegmentMeta::list_files_for` with the index's `sfx_version` and
//! `skips_derived_files`), and checks that each one exists; then the
//! dictionary parts `meta.json` names, by lucivy's rule (`missing_parts`) and by
//! the strict one (every generation's `.sfx` and `.termtexts` for every field).
//! Nothing is searched, nothing is written, no lock is taken for
//! writing. It prints counts and file names (a segment id and an extension),
//! never a word.
//!
//! The path is either an index (a `meta.json` in it) or a directory of shards
//! (`shard_0`, `shard_1`, … each an index). The tool refuses a directory whose
//! writer lock is held: run it on a copy, never on an index in service.
//!
//! ```text
//! cargo run --example check_index_files -- /data/copies/orchard-index
//! ```
//!
//! Exit code: 0 when every needed file is there, 3 when some are missing, 1 on
//! an error (a missing dictionary piece and the writer lock held included).

use std::path::{Path, PathBuf};

use ld_lucivy::directory::{Directory, MmapDirectory, INDEX_WRITER_LOCK};
use ld_lucivy::suffix_fst::dictionary::{dictionary_file_name, SfxDictionary};
use ld_lucivy::Index;

const USAGE: &str = "\
usage : check_index_files <chemin>

Vérifie, pour chaque segment vivant de chaque shard, que chaque fichier qu'il
attend existe, selon la règle de lucivy elle-même. Lecture seule.

<chemin> : un index (un meta.json dans le dossier) ou un dossier de shards
(shard_0, shard_1, … chacun un index). Refuse un dossier dont le verrou
d'écrivain est tenu. À lancer sur une copie.

exemple : check_index_files /data/copies/orchard-index

code de sortie : 0 rien ne manque, 3 des fichiers manquent, 1 erreur";

/// What one index (one shard) needs and lacks.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShardFiles {
    pub segments: usize,
    pub expected: usize,
    pub missing: Vec<PathBuf>,
}

/// Whether a writer holds `dir`'s writer lock (a shared lock tried and given back at once).
pub fn writer_lock_held(dir: &Path) -> Result<bool, String> {
    let path = dir.join(&INDEX_WRITER_LOCK.filepath);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{} : lecture du verrou impossible ({e})", path.display())),
    };
    let free = fs4::fs_std::FileExt::try_lock_shared(&file)
        .map_err(|e| format!("{} : essai du verrou impossible ({e})", path.display()))?;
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

/// Check one index, opened for reading only.
pub fn check_index(dir: &Path) -> Result<ShardFiles, String> {
    let directory = MmapDirectory::open(dir).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let index = Index::open(directory.clone()).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let settings = index.settings();
    let sfx_version = settings.sfx_version;
    let skip_derived = settings.skips_derived_files();
    let metas = index.searchable_segment_metas().map_err(|e| format!("{} : segments illisibles ({e})", dir.display()))?;
    let mut result = ShardFiles { segments: metas.len(), ..Default::default() };
    // The dictionary parts `meta.json` names. Two rules, both counted: lucivy's own (`missing_parts`: a generation
    // or a pending pair none of whose fields opened), and the strict one — every generation has its `.sfx` and its
    // `.termtexts` for every field of `field_ids`, since a field's piece missing alone loses that field's words while
    // lucivy's rule lets it through. A pending pair may lack a field (a segment that minted nothing in it): only
    // lucivy's rule judges it. The `.pidx` is never asked: lucivy builds it in RAM when it is absent.
    let index_meta = index.load_metas().map_err(|e| format!("{} : meta.json illisible ({e})", dir.display()))?;
    if let Some(sd) = index_meta.sfx_dictionary.as_ref() {
        let dictionary = SfxDictionary::open(&directory, sd, None);
        for part in dictionary.missing_parts() {
            result.expected += 1;
            result.missing.push(PathBuf::from(format!("dictionnaire : {part}")));
        }
        for &generation in &sd.generations {
            for &field_id in &sd.field_ids {
                for ext in ["sfx", "termtexts"] {
                    let file = PathBuf::from(dictionary_file_name(generation, field_id, ext));
                    result.expected += 1;
                    let there = directory.exists(&file).map_err(|e| format!("{} : {} illisible ({e})", dir.display(), file.display()))?;
                    if !there {
                        result.missing.push(file);
                    }
                }
            }
        }
    }
    for meta in &metas {
        let mut files: Vec<PathBuf> = meta.list_files_for(sfx_version, skip_derived).into_iter().collect();
        files.sort();
        for file in files {
            result.expected += 1;
            let there = directory.exists(&file).map_err(|e| format!("{} : {} illisible ({e})", dir.display(), file.display()))?;
            if !there {
                result.missing.push(file);
            }
        }
    }
    Ok(result)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 1 || args[0] == "-h" || args[0] == "--help" {
        eprintln!("{USAGE}");
        std::process::exit(1);
    }
    let path = Path::new(&args[0]);
    let shards = match shards_of(path) {
        Ok(shards) => shards,
        Err(e) => { eprintln!("erreur : {e}"); std::process::exit(1) }
    };
    let mut any_missing = false;
    let mut any_error = false;
    for (n, dir) in shards {
        let label = n.map(|n| format!("shard_{n}")).unwrap_or_else(|| "index".to_string());
        match writer_lock_held(&dir) {
            Ok(false) => {}
            Ok(true) => { eprintln!("{label} : erreur : le verrou d'écrivain est tenu, lancer sur une copie"); any_error = true; continue }
            Err(e) => { eprintln!("{label} : erreur : {e}"); any_error = true; continue }
        }
        match check_index(&dir) {
            Ok(files) => {
                println!("{label} : {} segment(s), {} fichier(s) attendu(s), {} manquant(s)", files.segments, files.expected, files.missing.len());
                for file in &files.missing {
                    println!("{label} : manquant : {}", file.display());
                }
                any_missing |= !files.missing.is_empty();
            }
            Err(e) => { println!("{label} : erreur : {e}"); any_error = true }
        }
    }
    let verdict = if any_error { "erreur" } else if any_missing { "des fichiers manquent" } else { "rien ne manque" };
    println!("verdict : {verdict}");
    std::process::exit(if any_error { 1 } else if any_missing { 3 } else { 0 });
}
