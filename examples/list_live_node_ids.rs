//! # List the node ids of the live documents of a full-text index
//!
//! A lucivy-core index gives every document a node id, the `_node_id` fast field: the id of the row of the database it
//! indexes. This tool reads, for every shard, the live documents of every searchable segment and prints how many there
//! are; with `--ids`, it prints every node id too, sorted, one per line, so that a caller compares them to the rows of
//! its database (the rows whose text is missing from the full-text index). Numbers only, never a word.
//!
//! It opens the index **for reading only** (no writer, nothing searched, nothing written) and refuses a directory whose
//! writer lock is held: run it on a copy, never on an index in service.
//!
//! The path is either an index (a `meta.json` in it) or a directory of shards (`shard_0`, `shard_1`, … each an index).
//!
//! ```text
//! cargo run --example list_live_node_ids -- /data/copies/orchard-index/Lucivy_Pear --ids > ids.txt
//! ```
//!
//! Exit code: 0, or 1 on an error (the writer lock held included).

use std::path::{Path, PathBuf};

use ld_lucivy::directory::{MmapDirectory, INDEX_WRITER_LOCK};
use ld_lucivy::{Index, SegmentReader};

const NODE_ID_FIELD: &str = "_node_id";

const USAGE: &str = "\
usage : list_live_node_ids <chemin> [--ids]

Compte les documents vivants d'un index plein texte, par shard ; avec --ids, écrit
aussi leurs identifiants de nœud (_node_id), triés, un par ligne. Lecture seule ;
refuse un dossier dont le verrou d'écrivain est tenu. À lancer sur une copie.

<chemin> : un index (un meta.json dans le dossier) ou un dossier de shards.

code de sortie : 0, ou 1 sur une erreur";

fn writer_lock_held(dir: &Path) -> Result<bool, String> {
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

fn shards_of(path: &Path) -> Result<Vec<(Option<usize>, PathBuf)>, String> {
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

/// The node ids of the live documents of one index, and how many live documents had none.
fn live_node_ids(dir: &Path) -> Result<(Vec<u64>, u64), String> {
    let directory = MmapDirectory::open(dir).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let index = Index::open(directory).map_err(|e| format!("{} : ouverture impossible ({e})", dir.display()))?;
    let segments = index.searchable_segments().map_err(|e| format!("{} : segments illisibles ({e})", dir.display()))?;
    let mut ids = Vec::new();
    let mut without_id = 0u64;
    for segment in &segments {
        let reader = SegmentReader::open(segment).map_err(|e| format!("{} : segment illisible ({e})", dir.display()))?;
        let column = reader.fast_fields().u64(NODE_ID_FIELD)
            .map_err(|e| format!("{} : champ {NODE_ID_FIELD} illisible ({e})", dir.display()))?;
        let alive = reader.alive_bitset();
        for doc in 0..reader.max_doc() {
            if alive.is_some_and(|a| !a.is_alive(doc)) {
                continue;
            }
            match column.first(doc) {
                Some(id) => ids.push(id),
                None => without_id += 1,
            }
        }
    }
    Ok((ids, without_id))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let with_ids = args.iter().any(|a| a == "--ids");
    let paths: Vec<&String> = args.iter().filter(|a| a.as_str() != "--ids").collect();
    if paths.len() != 1 || paths[0] == "-h" || paths[0] == "--help" {
        eprintln!("{USAGE}");
        std::process::exit(1);
    }
    let shards = match shards_of(Path::new(paths[0])) {
        Ok(shards) => shards,
        Err(e) => { eprintln!("erreur : {e}"); std::process::exit(1) }
    };
    let mut all = Vec::new();
    for (n, dir) in shards {
        let label = n.map(|n| format!("shard_{n}")).unwrap_or_else(|| "index".to_string());
        match writer_lock_held(&dir) {
            Ok(false) => {}
            Ok(true) => { eprintln!("{label} : erreur : le verrou d'écrivain est tenu, lancer sur une copie"); std::process::exit(1) }
            Err(e) => { eprintln!("{label} : erreur : {e}"); std::process::exit(1) }
        }
        match live_node_ids(&dir) {
            Ok((ids, without_id)) => {
                eprintln!("{label} : {} document(s) vivant(s), {without_id} sans {NODE_ID_FIELD}", ids.len());
                all.extend(ids);
            }
            Err(e) => { eprintln!("{label} : erreur : {e}"); std::process::exit(1) }
        }
    }
    all.sort_unstable();
    let total = all.len();
    all.dedup();
    eprintln!("total : {total} document(s) vivant(s), {} identifiant(s) distinct(s)", all.len());
    if with_ids {
        use std::io::Write;
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        for id in all {
            let _ = writeln!(out, "{id}");
        }
    }
}
