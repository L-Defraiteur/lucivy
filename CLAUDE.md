# ld-lucivy — Contexte projet

## Architecture

Moteur full-text search Rust avec substring matching via Suffix FST. Trois couches :

- **ld-lucivy** : moteur core (index, query, scoring, merger, segments, SFX engine)
- **lucivy_core** : handle unifié (`ShardedHandle`), query builder, tokenizers, snapshot/delta, blob store
- **luciole** : framework actor/DAG (crate séparé, WASM-safe)
- **lucistore** : persistance partagée (BlobStore, ShardStorage, snapshot/delta, sync)
- **sparse_vector** : index sparse (postings + WAND, `src/wand/`) sur lucistore, shardé via luciole
  (`ShardedSparseHandle`) — crate ami, Apache 2.0 (depuis 4.8.0), code original (design inspiré de Qdrant, aucun code
  dérivé : audit ligne à ligne, voir `docs/24-08-2026/05-wand-comparaison.md`).
  Commit atomique depuis le 26 août au soir : temporaire + `rename` + `sync`,
  pied CRC-32, contrôle de longueur à l'ouverture,
  `LUCIVY_SPARSE_VERIFY_CRC=1` pour vérifier le CRC ; `_sparse_config.json`
  versionné et tolérant. **Segmenté depuis le 27 août** : un index est
  `meta.json` + N `seg_<id>.mmap` (format v3 : la dimension **est** le
  token id global, table triée) + `seg_<id>.ids` ; un commit n'écrit que le
  delta (28-33 ms au lieu de 320 à 200 k vecteurs), une suppression est un
  tombstone, un merge marche les tables triées ensemble sans rien remapper
  (`segments::merge_segments`, `&[&Segment]` — donc fusionner deux index
  est le même appel), et un commit compacte au-delà de 8 segments
  (`LUCIVY_SPARSE_MAX_SEGMENTS`) — pour le nombre de fichiers et le chemin
  d'écriture, **pas** pour la vitesse de recherche : au repos, trois runs,
  elle ne bouge pas de 1 à 100 segments. Les benchs sparse lisent le dump
  rag3weaver (`~/lucivy_bench/sparse/*.jsonl`, extrait de 500 docs commité
  dans `tests/fixtures/`). Deux chiffres faux ont été publiés avant :
  ×5,3 (corpus uniforme, poids plats → le WAND n'élague rien) et ×7,8
  (machine occupée à produire le dump). **Un bench sur données synthétiques
  mesure le générateur ; sur machine chargée, la charge.** Les v1/v2 s'ouvrent et se convertissent
  au commit suivant. Design : `docs/27-08-2026/01-…`. Vérité :
  `test_global_dims.rs`, `test_segments.rs`, `test_mmap_durability.rs`,
  benchs `bench_commit_cost.rs` et `bench_segment_search.rs`.
  **Filtre (27 août)** : donner des ids **triés et sans doublon** — ils sont
  lus sur place, l'appartenance est une recherche binaire, et le filtre coûte
  ×0,15 (il *gagne*) à 0,1 % du corpus et ×1,3 au pire jusqu'à 100 % ;
  540 000 ids répondent en 0,22 ms (6,0 ms avant). Un ensemble non trié est
  copié et trié à **chaque** requête. Un filtré = un non filtré intersecté,
  mêmes documents et même ordre, scores à quelques ULP près (les deux chemins
  somment les lanes dans un ordre différent). Vérité : `test_filter_truth.rs`,
  bench `bench_filter_selectivity.rs`
- **Bindings** (5 crates) :
  - CXX bridge rag3db : `lucivy_fts/rust/src/bridge.rs`
  - WASM emscripten : `bindings/emscripten/src/lib.rs` (extern "C" + SharedArrayBuffer + pthreads)
  - Node.js napi : `bindings/nodejs/src/lib.rs` (napi-rs)
  - Python PyO3 : `bindings/python/src/lib.rs` (pyo3)
  - C++ standalone : `bindings/cpp/src/lib.rs` (cxx bridge namespace lucivy)

Note : wasm-bindgen (single-threaded) a été retiré — emscripten est le seul binding WASM.

## Query types — v2 compat layer

Toutes les queries texte passent par le SFX engine quand sfx_enabled=true.
Les anciens types sont routés automatiquement via `build_query()` dans `lucivy_core/src/query.rs`.

| Type | Route vers | Paramètres |
|------|-----------|------------|
| `contains` | natif SFX | `field, value, distance, anchor_start, exact_match, regex, strict_separators` |
| `contains_split` | natif SFX | split whitespace → boolean should de contains |
| `term` | → contains + anchor_start + exact_match | cross-token exact match |
| `fuzzy` | → contains + distance | cross-token fuzzy via trigram pigeonhole ; `fuzzy_metric: "jaro_winkler"` + `min_similarity` (0.9) valide les candidats par Jaro-Winkler au lieu de Levenshtein — depuis le 6 septembre, **toutes** les occurrences d'une fenêtre (`jaro_spans` : groupes de sous-chaînes chevauchantes ≥ seuil **et** à ≤ `distance` éditions, la meilleure de chaque groupe), définition partagée avec la vérité terrain (`grep_spans_jaro`, ligne `jw1` du panel vérifiée, 10/10) |
| `regex` | → contains + regex=true | cross-token regex via literal extraction |
| `phrase` | → contains | multi-token adjacency |
| `startsWith` | → contains + anchor_start | SI=0 only |
| `startsWith_split` | → contains_split + anchor_start | |
| `parse` | value simple → OR de contains par mot×champ ; syntaxe booléenne (AND/OR/NOT, guillemets, +/-, parenthèses autonomes) → `boolean` de contains (NOT > AND > OR, mots côte à côte = OR) ; highlights dans les deux cas, multi-`fields` | `query_warnings` dit laquelle |
| `phrase_prefix` | → contains | prefix match dernier token |
| `boolean` | composite | must/should/must_not |
| `disjunction_max` | composite | max score sub-queries |
| `more_like_this` | TF-IDF natif | pas SFX (recommandation, pas substring) |

### Paramètres contains (QueryConfig)

- `anchor_start: bool` — SI=0 only (match au début du token)
- `exact_match: bool` — match couvre le(s) token(s) entier(s)
- `distance: u8` — Levenshtein (0=exact, >0=fuzzy via RegexContinuationQuery)
- `regex: bool` — pattern regex cross-token
- `strict_separators: bool` — valider les séparateurs entre tokens

### Bornes mémoire côté requête (3.0.2)

- `LUCIVY_HIGHLIGHT_SPAN_CAP` (4 M natif / 1 M wasm) : le sink d'highlights
  s'arrête là ; `ShardedHandle` relance alors la recherche filtrée aux ids du
  top-k pour ne remplir que leurs spans (scores/ordre de la 1ʳᵉ passe).
- `LUCIVY_MAX_MATCHES_PER_SEGMENT` (4 M natif / 20 k wasm ; `0` = illimité) :
  plafond de `MatchV3` par segment et par requête ; au-delà la requête est
  tronquée sur ce segment, jamais d'abort, et **la recherche le dit** :
  `ShardedHandle::last_search_truncated()` (Python `last_search_truncated`,
  Node `lastSearchTruncated()`, wasm `memory_status.last_search_truncated`).
  Chemin : thread-local dans `resolve.rs` → `Query::prescan_truncated` →
  métrique `truncated` du nœud `build_weight` → handle. Le panel de 21
  requêtes ne l'atteint pas ; « t » sur 10k fichiers kernel l'atteint.
  `LUCIVY_HIGHLIGHT_SPAN_CAP=0` = illimité aussi.

### Recherche filtrée (`allowed_ids`) — pré-filtre réel depuis le 26 août

Le jeu d'ids voyage jusqu'au prescan v3 : `filtered_segment_reader`
(`sharded_handle.rs`) pose sur un clone du lecteur le bitset alive (collecteur,
comme avant) **et** `set_doc_filter` (canal séparé, lu par les trois prescans
→ `BriquesContext.filter_docs: Option<&dyn DocFilter>` → `resolve_filtered`).
`BuildWeightNode` ne prescanne que les shards actifs. Une recherche filtrée
score **comme si l'index était le sous-ensemble** : `doc_freq` compté par le
prescan filtré, `N` = taille du sous-ensemble (`AggregatedBm25StatsOwned::
with_subset_docs`, tokens mis à l'échelle → longueur moyenne du corpus
conservée) ; ordre d'une requête mono-terme inchangé, scores égaux au non
filtré seulement si tout est autorisé ; non filtré inchangé (canal séparé du
bitset de suppression). Vérité : `test_filtered_search_truth.rs` ; bench
`bench_filtered_search_cost`.

## SFX Engine

Suffix FST avec partitionnement SI=0/SI>0 pour le substring matching.

- **SI=0** : début de token (pour anchor_start/startsWith)
- **SI>0** : suffixes (pour contains anywhere)
- **Cross-token** : `falling_walk` + `sibling_table` pour matcher à travers les frontières de tokens
- **Fuzzy** : trigram pigeonhole via RegexContinuationQuery
- **Regex** : extraction de littéraux, validation regex sur candidats

Fichiers par segment (v3, par champ) : `.sfx`, `.sfxpost`, `.termtexts`, `.posmap`,
`.word_sfxpost`, `.word_pos_map`, `.sibling_v3`. Référence 10 000 fichiers
au soir du 4 septembre : 508 Mo (1 152 le matin), `.sfx` 41 % ; **au soir
du 5 septembre (branche `v4`) : 455 Mo en v3, 345 en dictionnaire** — les
postings ne portent plus de span d'octets (`SFP5`, `WSP5`), l'offset d'une
position se dérive du `.posmap` (`PMP4`, un point de contrôle par 16
positions) et des `own_len` ; `docs/05-09-2026/02-architecture.md` §6 bis.
(`.bytemap` : jusqu'au 4 septembre 2026, ignoré depuis ; `.gapmap`,
`.sepmap` : v2.)

**`sfx_version` par défaut = 3** depuis le 23 août 2026. Un `meta.json` sans le champ
est un index v2 (le champ est maintenant toujours écrit). Les tests du moteur v2
utilisent `Index::create_in_ram_sfx2`.

## Sharding

- `ShardedHandle` : N shards, routing configurable
- `balance_weight=1.0` : round-robin, indexation rapide — c'est le défaut du
  `ShardRouter` (`DEFAULT_BALANCE_WEIGHT`, `shard_router.rs:36`), **pas celui
  d'un index** : `ShardedHandle` applique `unwrap_or(0.2)` quand la config ne
  le dit pas (`sharded_handle.rs:1687`, `:1741`). Les deux commentaires
  divergent ; c'est 0,2 qui s'applique.
- `balance_weight=0.2` (défaut effectif) : token-aware, co-localise les
  documents similaires
- BM25 cross-shard : `ExportableStats` sérialisable, `merge()`, `search_with_global_stats()`
- Distributed ready : export_stats → merge → search_with_global_stats
  (+ `search_filtered_with_global_stats` : le même, restreint à des ids).
  Depuis le 26 août au soir ce mode **passe par le DAG** comme `search()` :
  shards en parallèle, top-k borné, batching mémoire, réparation des
  highlights. Les stats fusionnées voyagent via `DagOpts::global_stats`
  jusqu'à `BuildWeightNode`, où elles remplacent l'agrégat local et écrasent
  les `doc_freq` du prescan local (le prescan tourne quand même : c'est lui
  qui remplit le cache rejoué par les scorers). Vérité :
  `test_federated_search.rs` — union des nœuds = index unique, **et scores
  égaux**. Avant : boucle séquentielle, tous les hits dans un `Vec` sans
  plafond.

## Formats d'échange

- **LUCE** : snapshot complet (tous les shards)
- **LUCID** : delta incrémental (1 shard)
- **LUCIDS** : delta incrémental sharded (N shards, seulement les shards modifiés)

## Persistence — Directories

| Type | Usage | I/O pattern |
|------|-------|-------------|
| StdFsDirectory | Natif + WASM/OPFS | Deferred I/O : tout en RAM jusqu'au terminate() |
| RamDirectory | Tests | Pure RAM |
| BlobDirectory | ACID (mmap + DB blob) | Extensible (Postgres, S3, etc.) |

**WASM crucial** : `FsWriter` bufferise en RAM, I/O au `terminate()` seulement.
Jamais d'I/O dans un actor handler.

## WASM — Règles critiques

- **JAMAIS de `thread::spawn`** en WASM — tout via le scheduler (actors/tasks)
- `docstore_compress_dedicated_thread: false` en WASM
- Watch callbacks inline en WASM (pas de thread)
- GC thread skip en WASM
- `WRITER_HEAP_PER_THREAD = 15MB` en WASM (25 Mo par fil en natif, jusqu'à 16 fils depuis le 13 septembre ; budget SFX 128 Mo par fil, 128 Mo en tout sur WASM)
- `MAXIMUM_MEMORY = 4GB` (limit 32-bit WASM)
- Repli du dictionnaire (`sfx_version` 4) : **sur wasm32 le chemin d'avant le 6 septembre** — pas de
  `.minted.sfx` par segment (`sfx_dag_v3.rs`), repli synchrone au commit (`sync_fold()`,
  `dictionary_commit.rs`). Mesuré dans Chrome : le fond n'y gagne rien en temps, et les FST par
  segment bâties en parallèle montaient le pic de 2 023 à 2 279 Mo (2.6.0) ; différé en natif.
- Fusions de fond : `LUCIVY_MERGE_CONCURRENCY` = 1 sur wasm (une fusion v3
  rebâtit la FST en RAM), **2 pour un index à dictionnaire partagé** (posé
  par le binding, mesuré le 5 septembre : pic mémoire inchangé, attente
  avant service 74 → 4 s) ; `--merge-concurrency=N` / option
  `mergeConcurrency` pour forcer ; `memoryStatus().heap_bytes` = pic de la
  mémoire linéaire.

## luciole — framework Actor/DAG

Crate séparé dans `luciole/`. WASM-safe.

- **Actor** : trait avec priorités (Idle→Critical), GenericActor avec handlers typés
- **Scheduler** : pool threads persistants, WASM compatible
- **DAG** : construction + exécution topologique, undo, checkpoint
- **StreamDag** : pipeline streaming avec drain topologique
- **pipe_to / collect_replies_to / task_pipe_to** : request-reply non-bloquant
- **execute_dag_async** : DagExecutor actor (DAG level-by-level)
- **WaitGraph** : tracking dépendances, dump mermaid/text
- **ActorActivity** : labels dynamiques (String) dans les dumps scheduler
- **BranchNode** : FONCTION pas struct (`BranchNode(|| cond)`)

## Bindings — état 3.0.0 (25 août 2026)

| Binding | Snapshot | Delta | 3.0.0 : `query_warnings`, `compact`, `wait_merges_quiet`, `index_bytes`, `drop_index`, `open_snapshot(_from)` | Filtré (`allowed_ids`) |
|---------|----------|-------|------|------|
| Python | export+import+**servi en place** | export+apply (sharded) | oui — tests `tests/test_v3_api.py` (93 verts, 4 skip documentés) | oui |
| Node.js | export+import+**servi en place** | export+apply (sharded) | oui — `tests/v3_api.mjs` | oui |
| C++ (cxx) | export+import+**servi en place** | export+apply (sharded) | oui — tests Rust dans `lib.rs` ; `rollback` = erreur honnête | oui |
| Emscripten | import only | manquant | `memory_status`, `preload`, drapeaux (`--scheduler-threads`, `--max-merged-docs`, `--max-builds`, `--ram-index-max-mb`…) | non |

Stockage blob ACID (`BlobStore`, `BlobShardStorage`, lazy) : **exposé dans
les trois bindings natifs** depuis le 25 août au soir — Python
(`Index.create_with_blob_store` / `open_with_blob_store`, objet duck-typé,
GIL relâché sur tout appel), Node (`BlobIndex`, classe asynchrone, callbacks
via `ThreadsafeFunction`), C++ (`lucivy::BlobBackend`, classe abstraite dans
`include/lucivy/blob_backend.h`). Règle : les méthodes du store tournent sur
les threads du scheduler ; thread-safe, jamais de réentrance dans l'index,
et le thread appelant ne doit pas tenir GIL / boucle d'événements.

Emscripten manque : export_snapshot, export_sharded_delta, apply_sharded_delta.
Emscripten a `Lucivy.dropIndex(path)` (5 septembre, tard) : supprimer un
répertoire d'index **par le worker** — WASMFS garde en cache ce qu'il a monté,
un répertoire supprimé depuis le fil principal existe encore pour lui et la
création suivante au même chemin échoue (`I/O error (os error 29)`).

**Dictionnaire partagé exposé partout** (5 septembre au soir, branche `v4`) :
`shared_dictionary` dans `SchemaConfig` (alias de `sfx_version` 4,
`effective_sfx_version()`, contradiction refusée) — Python
`Index.create(..., shared_dictionary=True)` et `create_with_blob_store`,
Node `Index.create(path, fields, shards, sharedDictionary)` et
`BlobIndexOptions.sharedDictionary`, C++ `lucivy_create` accepte un objet
schéma complet (comme le chemin blob), emscripten `IndexConfig.shared_dictionary`,
bridge rag3db : le JSON de schéma tel quel. Décrit dans chaque README, le
CHANGELOG (« Unreleased ») et `lucivy_core/README.md`. **Le défaut depuis le 6
septembre au soir** (décision de Lucie : « 240 ms pour une regex, ça va ») —
`SchemaConfig::effective_sfx_version()` rend 4 sauf `shared_dictionary: false` ou
`sfx_version` explicite ; `IndexSettings::default()` du crate bas niveau reste 3 ;
un index existant garde la version de son `meta.json` ; le harnais garde ses deux
modes (`V3_SFX_VERSION`, 3 par défaut). **Ouverture paresseuse d'un blob store** : les
fichiers `dict-*` sont lus entiers à l'ouverture (les tests `lazy` de Python et C++ créent
leur index avec `shared_dictionary: false` pour mesurer le contrat par segment). **Compaction du dictionnaire en fusion de
flux** (fin de session du 5, `suffix_fst/dictionary_compact.rs`) : au-delà
de 8 générations, les plus petites fusionnent (le compte revient à 4),
union des FST en ordre de clés, records copiés tels quels ou parents
fusionnés, sortie en flux, `.termtexts` par tas en trois passes ; noyau
19 s et 229 Mo au lieu de 48 s et 12,8 Go, fichiers identiques octet
pour octet (`01` §13). **Repli différé (6 septembre au matin,
`indexer/dictionary_commit.rs`, `suffix_fst/dictionary_fold.rs`)** : chaque
segment écrit la FST de ses textes neufs (`.minted.sfx`) à côté de `.minted.termtexts` (**la paire mintée** ; `.newsfx` / `.newtexts` avant 4.3, encore lus partout — `dictionary::pair_file_names`, `find_pair`),
le commit ne bâtit plus rien — il nomme ses segments dans
`SfxDictionaryMeta.pending_segments` (leurs paires sont des parties du
dictionnaire, lues comme des générations) et une tâche de fond les fusionne
en génération, compacte, permute le dictionnaire vivant et fait réécrire
`meta.json` par l'acteur (`SuDictionaryFoldedMsg`) ; **la recherche attend le
repli par défaut** (`dictionary_wait`, `LUCIVY_DICT_WAIT=0` pour mesurer la
fenêtre : 3 → 20 ms sur le panel), la fermeture de l'écrivain aussi ;
`LUCIVY_DICT_MAX_PENDING` (**64 depuis le 13 septembre** : à 16, chaque commit de 10 000 fichiers du noyau repliait en synchrone, 25 s des 97) et `LUCIVY_DICT_SYNC_FOLD=1` ; test
`deferred_fold_settles`. **Cache partagé des ids trouvés** (`dictionary::LookupCache`, 13 septembre) : table fixe de paires atomiques sans verrou, chaque hit vérifié sur `.termtexts` avant usage ; noyau 97 → 66 s, `docs/13-09-2026/07-indexation-profil.md`. **Index dérivé des groupes de parents** (`dict-<g>.<champ>.pidx`, `suffix_fst/dictionary_pidx.rs`, 13 septembre tard, branche `v4.3`) : un point de contrôle par 16 groupes des records de plus de 16 groupes, écrit par compactions et replis, reconstruit en RAM s'il manque, ignoré par un ancien lecteur (format 8 intact) ; noyau 48,2 → 47,4 s, décodage des parents 52 → 23 s de CPU ; vérifié dans Chrome sur 10 000 fichiers (un `.pidx` par génération et par shard, comptes et spans de l'après-midi) et sur l'index Linux 2.6.0 écrit par la 4.2.0 rouvert sans le fichier ; **tout fichier ajouté à une génération se déclare dans `dictionary::GENERATION_EXTENSIONS`** (inventaire du GC, snapshots, `remove_leftovers`, tailles, banc) ; `07` § 5 sexies. Le chemin par jeton a aussi été allégé (lecteurs
`.termtexts` et vues FST ouverts une fois par champ, textes en attente en
16 tranches) ; un cache des clés trouvées a été mesuré et refusé. **Filtre de Bloom**
(`suffix_fst/dictionary_bloom.rs`) sur la clé d'internement devant les marches FST : 97,5 % des
marches pour rien sautées, mur natif égal (les collecteurs ne sont pas le chemin critique), Chrome
2.6.0 40 s pour 41-42, pic égal ; reconstruit à la première écriture d'un index rouvert
(`SfxDictionary::filter`), test `reopened_writer_mints_no_duplicate_ids`.

## Extension rag3db (lucivy_fts)

- `lucivy_fts/rust/src/bridge.rs` — bridge CXX Rust (dans ce repo)
- `../../lucivy_fts/` — code C++ de l'extension (repo séparé)

## Scoring

- BM25 standard, correct cross-shard (diff=0.0000 single vs 4-shard)
- Fuzzy : tiers (`tier * 1000 + bm25`), scores négatifs voulus. Levenshtein :
  tier = **distance d'édition vérifiée** (0 exact, -1 une édition…) — plus le
  compte de trigrammes manquants, résidu du pigeonhole sans vérification qui
  donnait « 16 misses » sur une substitution (26 août). Jaro-Winkler : tier
  `-(1 - sim) * 10`. En v3 le tier transite par `CachedPrescan.coverage` →
  `SfxWeight` → `SfxScorer::with_coverage` (raccordé le 25 août au soir ;
  avant, jeté par `FuzzyQueryV3`). Test : `test_fuzzy_tiers.rs`.
- `ExportableStats` : sérialisable (Serialize/Deserialize) pour distributed search

## Tests

- `cargo test --lib` : 1431 passed, 0 failed, 16 ignored (les 3 anciens rouges
  réparés/retirés le 23 août : invariants de l'ancien design)
- `cargo test -p lucivy-core` : tout vert. `bench_sharding` t01 est `#[ignore]` :
  c'est un bench (clone du kernel, 90 000 docs × 3, des heures en debug) — le
  lancer en `--release -- --ignored`, sous `$LUCIVY_BENCH_DIR` ou
  `$HOME/lucivy_bench` (chemins codés en dur sur une autre machine jusqu'au
  26 août → « Permission denied ») ; t04 (`sfx:false`) supprimé, ce mode n'existe plus
- Vérité terrain : `docs/BENCHMARKS.md`
- Compatibilité 3.0.x : `cargo test --release -p lucivy-core --test test_compat_308` —
  la fixture `lucivy_core/tests/fixtures/index-3.0.8/` a été écrite par le wheel PyPI
  3.0.8 ; v4 doit rendre ses réponses, puis convertir sans perte (le contrat de 4.0.0)
- Temps d'indexation de référence (noyau, index neufs) : **dictionnaire 35 s le 13 septembre dans la nuit (branches empilées de `v4.3` : `.pidx` 47,4, textes en attente par époque de commit 39,9, collecteur sans allocation par occurrence 35 — `minted` 22 539 376, `pending` 6 570 578, 308 segments, à comparer à chaque A/B, alterné deux fois), 48,2 s au soir** (97,4 le matin même : plafond de paires 64, cache partagé vérifié, compaction et replis en pipeline sans allocation par clé — 10,5 → 3,0 s —, puis 16 fils d'indexation à budgets par fil constants, 308 segments, requêtes égales ; `docs/13-09-2026/07`) ; avant : v3 56 s, dictionnaire 131 s le 5 au soir →
  **106,8 s le 6 au matin** (repli différé), dictionnaire + `derived_in_ram` 134 → **110,9 s** ; 30 000 fichiers :
  15,2-15,4 / **23,0** s (31,3 la veille). Le dictionnaire coûte ×1,5 à l'indexation ; ce qui reste
  (attente finale 2,6 s, ~5 s non attribuées) : 04 §2 sexies
- Bench sharding : `bench_sharding.rs` (90K docs Linux kernel)
- Banc comparatif rejouable (5 septembre au soir) : `benches/compare_engines.sh <corpus> [dossier]` —
  lucivy (v3, dictionnaire, `derived_in_ram`) contre Elasticsearch 8.19 (trigrammes + `wildcard`,
  conteneur, optionnel) et tantivy 0.25 (défaut, `NgramTokenizer`), taille, neuf requêtes vérifiées
  par le scan des fichiers, les cas où les questions diffèrent (séparateurs, fuzzy à travers la
  frontière, regex, deux caractères, phrase floue), prix des positions ; rapport `compare_engines.md`
- Bench vs tantivy : `bench_vs_tantivy.rs`
- IMPORTANT : toujours `> /tmp/fichier.txt 2>&1`, JAMAIS `| tail`
- **Avant chaque commit de feature** (13 septembre au soir) : WASM rebâti et **panel de parité de 21 requêtes rejoué dans Chrome** sur 10 000 fichiers (dictionnaire puis sans positions), diffé contre les rapports de référence de `~/lucivy_bench/scratch-positions/parity_10k_{pos,nopos}_fix.json` — recette dans `docs/13-09-2026/10-knowledge-dump.md` § 6

## Build

```bash
# Tests ld-lucivy
cargo test --lib

# Tests luciole
cargo test -p luciole --lib

# Build WASM emscripten
bash bindings/emscripten/build.sh

# Playground (port 9877 ; dictionnaire partagé par défaut depuis le 6 septembre, `?nodict` = une FST par
# segment, `?dict` accepté sans effet ; `?ram` = derived_in_ram, `?nopos` = positions: false, `?commit=N` fichiers,
# `?commitmb=M` Mo de texte (8 par défaut : le pic mémoire suit la taille des segments, Godot 3,3 → 1,8 Go),
# `?merges=N`, `?verbose` (traces `[merge]`, `[preload]` dans diag.log),
# `?corpus=corpus-kernel-16k.tar.gz` ; un seul onglet qui indexe à la fois,
# corpus du terminal (`index mdn|linux|go|godot|typescript|postgres|cpython|redis|git|curl|sqlite|nginx`,
# `index owner/repo[@branche]` ou une URL github.com) décrits dans playground/corpora.json, bâtis par
# `python3 playground/tools/build_corpus.py all` (même filtre que la page ; pages.yml les bâtit au
# déploiement ; git les ignore). **Un seul index en mémoire à la fois dans la page** (6 septembre au soir :
# `closeAllOpen()` avant toute indexation ou ouverture, quelle que soit la porte — terminal, clone GitHub,
# fichiers déposés, snapshot, ↻) ; **la barre d'onglets est dynamique** (`renderTabs`, un onglet par entrée
# du registre `lucivy_corpora` = un index en OPFS : source lucivy, corpus, dépôts `gh:`, `user`, `snapshot`),
# un clic rouvre depuis l'OPFS avec un témoin (`activateSlot`), une croix supprime (`dropSlot`) ;
# **OPFS chaud borné** : budget = min(8 Gio, moitié du quota `navigator.storage.estimate()`), avant une
# indexation `ensureRoom(texte × 9)` évince le corpus le moins récemment ouvert (jamais la source lucivy ni
# les index utilisateur), `storageFullError` traduit le quota atteint ; deux onglets partagent le même
# répertoire OPFS et échouent au commit)
cd playground && node serve.mjs
```

## Docs

**Pour repartir (14 septembre au matin, 4.3.0 publiée)** : `docs/14-09-2026/01-rapport-nuit-4.3.0.md`, puis `docs/13-09-2026/09-architecture.md` et `10-knowledge-dump.md` (à jour au fil de la nuit). **Chantiers du 13 au soir, tard (branches empilées `v4.3` → `4.3.0.1-commit-path` → `4.3.0.2-minted-pair`, publiés en 4.3.0)** : le `.pidx`, `docs/13-09-2026/07-indexation-profil.md` § 5 sexies — mesure de la forme des records (2,9 % groupés, 79 % des parents), index à points de contrôle, cycle de vie du fichier, A/B contre 4.2.0 rebâtie dans un arbre à part ; puis **§ 5 septies, le chemin sériel du commit** — `benches/gdb_timeline.py` (le pool dans le temps : vallées à un fil occupé à chaque commit), textes en attente par époque de commit (`DictionaryShared.epoch`, `begin_commit_epoch` dans `prepare_commit`, `forget_committed_pending`), plus de `HashSet` d'ids repliés, noyau 48,2 → 39,9 s à ids et segments identiques ; le bug de hachage attrapé par le compteur `minted` ; puis **§ 5 octies, le collecteur** — une entrée de mot par ordinal, intervalles au lieu de `BTreeMap`, tampons réutilisés, champ mort `content_overlap` retiré, noyau 39 → 35 s, contrôle à l'octet (dictionnaire identique ; en v3 le record d'un mot porte la forme de la première occurrence, celle de `.termtexts`, `diff_two_sfx_files`), panel de parité Chrome 20/21 + 21/21 ; puis **deux défauts d'exactitude corrigés, présents dans 4.0.0 à 4.2.0** (§ 5 nonies) : la coupe d'une liste de candidats par le `.gmap` d'un segment petit face à la liste gardait un item par id (les occurrences répétées d'une aiguille dans un jeton perdues selon la forme des segments — `de` sur le noyau à 24 fils d'écriture), et le relâché rendait des spans finissant dans un caractère multi-octets (recouvrement de contenu pris sur le mot d'après quand le suivant commence par un caractère de 3 octets, et candidats ancrés de la partition mot-dépouillé non filtrés à `sti` 0) ; tests `keep_in_segment_keeps_every_item_of_a_repeated_id`, `test_relaxed_multibyte` ; **§ 5 octies bis** : textes en attente sondés avant les parties (marches FST 68 → 38 s de CPU) ; parité Chrome 21/21 dans les deux dispositions ; **§ 5 decies** : la paire dans son propre nœud du DAG, essayé et retiré (rien de mesurable) ; **§ 5 undecies** : la paire mintée renommée `.minted.termtexts` / `.minted.sfx` (les deux noms lus). Comparatif régénéré pour 4.3.0 : `docs/compare-engines-2026-09-14.md` (lucivy 29-35 s, tailles égales). **Pour repartir (13 septembre au soir, 4.2.0 publiée)** : `docs/13-09-2026/08-rapport-session-soir.md` (la demi-journée : document store, fetch parallèle, indexation 97 → 48 s, compaction, fils, comparatif régénéré, la 4.2.0 et son incident crates.io), puis `09-architecture.md` et `10-knowledge-dump.md` (autonomes, à jour ; le matin dans `03`, `04`, `05`). **Indexation profilée le 13 septembre** : `docs/13-09-2026/07-indexation-profil.md` — noyau 97 → 66 s (plafond de paires 64, cache partagé vérifié), profileur gdb `benches/gdb_sample.sh` + `gdb_top.py`, puis **compaction du dictionnaire 8,4 → 2,6 s** (banc `bench_dict_compaction.rs`, sortie identique à l'octet), puis **16 fils d'indexation** à budgets par fil constants (segments de même forme, requêtes égales), noyau 48 s ; ce qui reste (marche des parents, finalisation en ligne, arrêt du monde au commit). **Pour repartir (13 septembre)** : `docs/13-09-2026/03-rapport-session.md` (la journée : 4.1.0 publiée, le défaut des doublons, la CI refaite, le « 70 short » qui était notre motif, le banc épinglé, les spans à la demande), puis `04-architecture.md` et `05-knowledge-dump.md` (autonomes ; §5 de l'architecture ouvrait la piste du **document store** ; **mesurée dans `06-document-store.md`** : les 123 ms étaient 147 Mo de texte relus en entier par le harnais, la décompression LZ4 (48 ms) et la première touche du mmap — pas le cache de 4 blocs, pas le champ ; la vérification sans positions est bien parallèle par segment ; ce qui reste : les bindings relisent le document entier pour lire `_node_id`, un fast field, et le fetch des champs est séquentiel — **corrigé le même jour** : `_node_id` par fast field partout, `ShardedHandle::fetch_docs` parallèle par (shard, segment) via luciole au-delà de 64 hits, 114 → 15 ms sur 5 202 hits, vérifié sur 10 000 fichiers dans Chrome ; banc `bench_docstore_fetch.rs`, test `test_fetch_docs`). **Vision notée le 13 septembre** : `docs/13-09-2026/01-index-a-la-carte.md` — déclarer à la création les questions qu'on veut pouvoir poser (`features: ["contains:relaxed", "spans", …]`) et laisser le moteur choisir la forme de stockage la plus petite qui y répond exactement ; catalogue question → structures, règles à ne pas casser, étapes. **Pour repartir : `docs/11-09-2026/01-recap-session-index-sans-positions.md` puis `02-knowledge-dump.md` et `03-architecture.md`.** **Correction publiée le 12 septembre** : `docs/12-09-2026/01-elasticsearch-regex-casse.md` — les « 70 documents manquants » d'Elasticsearch sur la ligne regex du banc venaient de notre motif, pas du champ `wildcard` (`case_insensitive` de Lucene replie les littéraux, pas les classes) ; vérifié sur les octets stockés par Elasticsearch lui-même, corrigé dans les README, la page, l'article, le rapport et le script du banc. **Défaut du moteur publié trouvé et corrigé le 11 au soir** (4.0.2 comprise) : `04-doublons-de-spans-en-relache.md` — en relâché, un span en double quand l'aiguille termine un mot découpé en morceaux (`lock` dans `superblock`), tf et score gonflés ; déduplication par octets (`orchestrator::dedup_occurrences`), le harnais compte maintenant les doublons (il comparait des ensembles), test `test_relaxed_duplicate_spans`. **Chantier en cours (branche `v4.1`, depuis le 8 septembre)** : `docs/08-09-2026/01-chantier-positions-optionnelles.md`
— l'index sans positions (`positions: false` : postings `SFP6`/`WSP6` documents + fréquences, ni
`.posmap` ni `.word_pos_map` ni `.sibling_v3` ; candidats par la FST et les listes de documents, chaque
match vérifié sur le texte stocké avec les prédicats mêmes de la vérité terrain — `briques::stored`).
**Étapes 1 à 3 faites le 11 septembre** : littérales, fuzzy (Levenshtein, Jaro-Winkler), regex ;
`test_positions_off` (mêmes documents, spans et scores qu'avec positions, v3 et dictionnaire), panel de
vérité terrain 10/10 ; 10 000 fichiers 352 → 221 Mo (−37 %) ; `fuzzy_spans_long` et Myers (`last_row`,
`within_distance`) ; les quatre bindings ; trace `V3_DIAG_STORED`. **Noyau entier** (Linux 7.2 recloné,
101 141 fichiers, 941 Mo — liens symboliques suivis par le harnais) : 5 289 → **2 603 Mo, ×2,77 le texte, −51 %**,
panel 10/10 ; littérales ×2-3 (relecture des documents trouvés), `de` deux fois plus rapide sans positions,
regex ×0,09 ; indexation 109 → 101 s, pic de mémoire 15,4 → 13,6 Go ; plus rien de positionnel n'est calculé
(`without_positions`, `is_docs_only`). Tests des bindings (Python 113, Node, C++ 19) et suites complètes verts,
CHANGELOG « Unreleased ». Reste : la décision de publier (et, en option, le raccourci des sous-chaînes d'un seul
jeton, restreint à l'ASCII). Les corpus vivent dans `~/lucivy_bench/linux-7.2` (`/tmp` est vidé à
10 jours, mémo `tmp-nettoye-apres-10-jours`).
**Le 7 septembre** : `docs/07-09-2026/01-post-reddit.md` (le cadrage, la recette du GIF et du MP4 de
`images/`), `02` à `04` les posts prêts à coller par subreddit, `06-article-every-engine-lies-a-little.md` (l'article,
publié sur `playground/blog/` — la page canonique, lien « blog » dans l'en-tête de la vitrine),
`07-soumettre-article-hn-lobsters-twir.md` (comment et quand le soumettre), `08-sonde-tantivy-elasticsearch.md`
(la sonde : trigrammes configurés = tout ≥ 3 caractères trouvé, `pin_loc` compris ; < 3 = zéro silencieux, `©` ;
rapport §3 bis), `09-pistes-taille-index.md` (la composition de l'index du noyau fichier par fichier et trois pistes :
positions optionnelles avec spans par relecture, suffixes aux frontières de sous-mots, `.gmap`), `05-captures-agregees-et-casse.md`
(suggestions 4.1 : captures agrégées d'une regex, option de casse sur `contains` ; ce que la casse
fait déjà — `contains` insensible, regex sensible, vérifié dans le code). **Dossier de référence : `docs/06-09-2026/` — pour repartir, lire dans l'ordre
`03-journal-session-6-septembre.md` (la journée du 6 : le chantier indexation
×2,1 → ×1,5 et le repli différé, Jaro-Winkler vérifié, la vitrine revue, le
dictionnaire par défaut, la course trouvée, la compat prouvée avec `main`,
**4.0.0, 4.0.1 puis 4.0.2 publiées**, la relecture extérieure ; **§11 les
objectifs** : poster les réponses aux issues, l'import tantivy/ES, l'article),
`01-reponses-issues-4.0.1.md` (postées le 6 au soir),
`02-import-tantivy-elasticsearch.md` (la proposition 4.1), `04-architecture.md`
et `05-knowledge-dump.md` (autonomes). Le dossier précédent, `docs/05-09-2026/`,
pour le détail : `10-journal-session-5-septembre-nuit.md` (la nuit du 5 au 6 : `?ram` mesuré,
les douze corpus et deux bugs de la page, l'invite libre, le commit par
volume, le banc comparatif rejouable, la présentation, et **le coût du
dictionnaire à l'indexation, mesuré et cadré**), puis `04-progression-et-a-faire.md`
(**§2 sexies : le prochain chantier**, chronométrer `lookup_or_mint` et la
génération, cache de hachage, recouvrement), `09-plan-d-action-presentation.md`
(sur quoi on se vend : six piliers avec leur preuve, le tableau « où ils
trébuchent », ce qui reste : le titre de la page, publier), `11-architecture.md`
et `12-knowledge-dump-baselines-tests-outils.md` (autonomes ; le détail
d'avant dans 07 et 08) ; puis `06-journal-session-5-septembre-soir.md` (la soirée du 5 : les postings
sans octets `SFP5`/`WSP5`/`PMP4`, l'option `derived_in_ram`, la fuzzy
tentée sans gain, la fixture 3.0.8 et `test_compat_308`, le passage en
4.0.0 non publié), puis `04-progression-et-a-faire.md` (l'état et le todo :
§2 postings, §2 ter dérivés, §2 quater fuzzy, §2 bis vitrine, §3 4.0.0),
puis `07-architecture.md` et `08-knowledge-dump-baselines-tests-outils.md`
(autonomes, à jour) ; le détail d'avant : `05-journal-session-5-septembre-suite.md` (la fin de la session du 5 :
la compaction du dictionnaire en flux, le playground et le navigateur
validés — 15 440 fichiers du noyau, fusions à 2 pour le dictionnaire,
panel de 21 requêtes —, deux corrections trouvées en mesurant, le
chantier des postings cadré, l'état des tailles), puis
`04-progression-et-a-faire.md` (l'état et le todo tenus au fil de l'eau :
c'est là que le prochain chantier est cadré, §2), puis
`01-journal-session-5-septembre.md` (la journée du 5 : le plan par shard,
les alternatives par préfixe, la coupe en galop, le `.gmap` GMP2, les A/B
30 000 et noyau entier, l'option `shared_dictionary`, la vérité terrain du
noyau, ce qui reste, et §13 la compaction du dictionnaire en fusion
de flux), `02-architecture.md` (l'architecture complète avec
le mode dictionnaire §3 : fichiers, générations, plan puis exécution,
l'option, la fusion et le permis, ce que les postings portent, le
navigateur) et `03-knowledge-dump-baselines-tests-outils.md` (corpus,
harnais, baselines de taille et de temps, A/B, profil, tests, bancs de
compaction et de postings, le navigateur — build, playground, rejeu de
requêtes par le serveur de debug —, scratchpad, protocole, pièges) —
tous autonomes. Le détail brut est
dans `docs/04-09-2026/` : `11-journal-chantier-plan-fst.md` (le journal du
5, mesures intermédiaires et fausses pistes), `10-…rapport.md` (le rapport
d'avant le chantier, note d'état en tête), `09-journal-chantier-dictionnaire.md`
(le chantier dictionnaire de la nuit du 4 au 5), `07` et `08` (état du 5 au
matin), `06-chantier-dictionnaire-partage-rapport.md` (le plan du
dictionnaire tel qu'écrit avant de coder). Puis
`04-recap-journee-et-a-faire.md` (−36 % d'index en une journée),
`05-piste-dictionnaire-partage-par-shard.md` (la décision, mesurée ×2,2), `01-recap-findings-et-plan-d-action.md`
(le plan, avec l'état et le gain mesuré de chaque étape), `03-journal-des-etapes.md`
(chaque étape : changement, taille, justesse, A/B de temps, commandes) et
`02-audit-taille-index-sfx-v3.md` (l'audit du format v3 : le `.sfx` était aux
trois quarts une table de parents ; script `benches/scan_index_size.py`).
**Le travail v4 est sur la branche `v4`, pas sur `main`**, et un binaire 3.0.x
ne lit pas un index v4 : conteneur `.sfx` **version 8** (tous les parents en
table, valeur FST = offset ; clés coupées à la frontière du token, plus de
marqueur, overlap dans le record, plat ≤ 32 parents / groupé par overlap
au-delà, `own_len` dérivé de la clé — journal
`09-journal-chantier-dictionnaire.md` ; la version 7, intermédiaire, est
refusée), ordinaux sur 28 bits (`.word_pos_map` `WMP3`), tables d'offsets
par blocs (`block_offsets.rs` : `SFP4`, `WSP4`, `SIB4`, `.termtexts`
layout 3), **postings sans span d'octets depuis le 5 au soir** (`SFP5` :
une position par entrée ; `WSP5` : positions + décalage des seules
entrées de queue ; `.posmap` `PMP4` avec un offset d'octet par 16
positions, `byte_at` sur le contexte des briques, `place_spans` sur les
matches gardés ; −35 à −38 % sur les postings, −12 à −14 % sur l'index
dictionnaire, **noyau entier 5 717 → 4 938 Mo, ×5,8 le texte** ; les
anciens layouts lus, leurs spans encore servis), **option `derived_in_ram`**
(`.posmap`, `.word_pos_map`, `.sibling_v3` non écrits, rebâtis octet pour
octet depuis les postings **à l'ouverture** des lecteurs de segments, en
parallèle, cache par segment sur l'`Index` — `suffix_fst/derived.rs` ;
noyau **3 344 Mo, ×3,9 le texte**, l'ouverture paie, jamais une requête ;
structures résidentes ; jamais le défaut ; **dans le navigateur, mesuré
tard le 5** : OPFS −26 % sur le noyau et −23 % sur MDN, temps avant service
et requêtes égaux, mais pic mémoire +524 Mo à l'indexation du noyau
(3 859 Mo sur 4 096) et +252 au repos — option du playground `?ram`, pas la
vitrine ; `docs/05-09-2026/04` §2 ter) ;
**`sfx_version` 4 = dictionnaire partagé par shard**
(`dict-<g>.<champ>.sfx/.termtexts`, `.gmap` par segment — `GMP2` depuis le
5 au soir : têtes de blocs de 64 + statistique « mots longs » du segment,
`GMAP` encore lu —, une génération
par commit avec ses seuls nouveaux textes, compaction **en fusion de
flux** des plus petites générations au-delà de
`LUCIVY_DICT_MAX_GENERATIONS` = 8 ; référence 10 000 : 390 Mo, −66 %
depuis le 4 au matin, 30 000 : −20 %, noyau entier **7,3 → 5,6 Go à
format égal** (−23 % ; le « 11,06 → 5,98 » d'avant comparait un v3 du
matin en conteneur 5), ×6,7 le texte ; à la requête, **un plan par shard** (`briques/plan.rs`,
depuis `prescan_segments_more`) remplit en parallèle les cellules FST de
la mémo du lecteur partagé avant le scatter par segment, un reste avalé
est un `Alts::Prefix` testé sur `.termtexts` au lieu d'une liste, et la
coupe des listes au `.gmap` galope ; à froid sur 30 000 fichiers, ×2-22 le
5 au matin → **×0,8-1,9** le soir (`11` §4 : exactes 2,5-5,3 ms contre
1,7-3,3 en v3, fuzzy plus rapide ; noyau entier idem, `11` §4 bis ; avec
le `.gmap` GMP2, `11` §6.1 : **×0,8-1,6, le ×1,5 tenu sur neuf requêtes
sur dix**, la regex à ×1,6) ; les tests fédéré, filtré et roundtrip LUCE
ont une variante `sfx_version 4` ; **le défaut depuis le 6 septembre** (voir plus haut) —
décision à prendre, la règle du ×1,5 n'est manquée que par la regex),
`.posmap` `PMP3` (3 octets), `.sibling_v3` `SIB3` (sans gap), `.termtexts`
layout 2 (méta dans la table d'offsets), plus de `.bytemap` en v3. Chaque
lecteur ouvre encore les layouts précédents. Règle du 4 septembre : la taille
disque/RAM d'abord, l'exactitude est ce qu'on vend, le temps acceptable tant
qu'aucune requête n'approche ×1,5. Protocole par étape : index de référence
10 000 fichiers (`/tmp/lucivy-cmp`, `V3_INDEX_DIR`), panel
`v3_ground_truth_demo` identique (comptes et spans), A/B de temps sur
30 000 fichiers (`/tmp/lucivy-cmp-90k`, `V3_MAX_DOCS=30000`,
`V3_COMMIT_EVERY=2000`), réouverture des index de référence antérieurs.
Veille : `docs/28-08-2026/` — lire d'abord
`07-rapport-progression-et-taille-index.md` (ce qui a été fait, et pourquoi la
promotion attend une réduction de la taille d'index), `08-architecture.md` et
`09-knowledge-dump-tests-benchs-publication.md` (autonomes : tous les tests,
tous les bancs, la publication). Puis `06-comparaison-moteurs-mesures.md`
(lucivy contre Elasticsearch et tantivy, mesuré), `02-fuzzy-perdait-des-documents.md`
(le bug de rappel de 3.0.2-3.0.6), `04-strategie-diffusion.md`,
`05-reponses-issues.md`, et les brouillons de post `01`/`03`.
Veille : `docs/27-08-2026/02-rapport-outils-tests-et-a-faire.md`, puis
`01-design-sparse-segments-dimension-globale.md`. Avant : `docs/26-08-2026/`
et `docs/25-08-2026/` (`05` à `08`).

Les docs sont dans `docs/` organisés par dossier daté. Convention depuis le
24 août 2026 : `JJ-MM-AAAA` (triable). Dossier courant : `24-08-2026/` —
**lire d'abord `06-recap-progression-et-a-faire.md`, `07-architecture.md`,
`08-knowledge-dump-tests-benchs.md`** (état de fin de journée, autonomes) ;
01-05 sont le détail. Dialogue avec la session rag3weaver :
`../rag3db/extension/rag3weaver/docs/23-aout-2026-20h33/`.
- `9-mai-2026-11h14/` — session courante (deadlock fix, compat layer, feature inventory)
- `24-mars-2026-20h35/` — knowledge dump complet
- `3-mai-2026-15h00/` — design pipe_to, execute_dag_async

## Style

- Ne pas mentionner Claude dans les docs ou le code
- Docs en français
- Code et commentaires en anglais

## Packages publiés

**4.0.0 publiée le 6 septembre 2026 vers minuit** (tag `v4.0.0`, `main` = `1153050`), puis
**4.0.1 dans l'heure** (tag `v4.0.1`, `main` = `7f18415`) : le tag 4.0.0 était parti sur
une CI rouge (clippy, build sans features par défaut — rien du moteur) ; 4.0.1 est le même
moteur, republié après correction, et `release.yml` reçut alors un job `checks` (clippy,
lib avec et sans features, `lucivy-core`, `lucivy-cpp`) dont dépendent toutes les
publications. **Règle : ne jamais pousser un tag `v*` avant que la CI du commit soit
verte** — la barrière du workflow le garantit maintenant, mais on regarde quand même.
**4.0.2 le 6 septembre vers 14 h 30** (tag `v4.0.2`, `main` = `5937c3a`) : le job `checks`
a rougi deux fois de suite sur des pushes de `main` sans tag, et les deux fois c'était un
test et pas le moteur — `blob_store_save_failure_surfaces_in_commit_without_hanging`
(une panne du store laissait un `.lucivy-meta.lock` dans le cache sans gardien : tout
verrou suivant attendait 10 s puis `LockBusy` ; corrigé dans `BlobWriter::flush`, les
verrous ne vont jamais au store, test `store_outage_leaves_no_lock_file_and_no_half_written_file`)
puis `luce_v3_sharded_roundtrip` (top-10 d'un ex æquo complet = ordre des segments ;
compare maintenant tous les hits triés par score puis id). Le tag n'est parti qu'après
la CI verte du commit exact, et `checks` a rejoué vert sur le tag avant les publications.
Le contrat de 4.0 (ouvre 3.0.x, 3.0.x n'ouvre pas 4.0, le premier commit convertit) est
vérifié par `test_compat_308` et, le 6 au soir, par un index de 10 000 fichiers bâti par
`main` (3.0.8) et rouvert par v4 : 10/10. Le dictionnaire partagé est le défaut depuis 4.0.0.
Publier reste une décision explicite de Lucie.
**4.1.0 publiée le 13 septembre 2026** (tag `v4.1.0`, `main` = `0a41f24`) : l'index sans positions, le correctif
« une occurrence, un span », la CI en trois fichiers (`ci.yml`, `build.yml`, `release.yml` qui appelle les deux).
Chemin suivi : branche de travail → PR vers `main` → fusion en avance rapide → tag sur `main`. Deux aléas en route :
un `startup_failure` de GitHub (relancé, sans rapport avec nos fichiers) et un test qui comparait un top-10 d'ex æquo
(`test_snapshot_served`, corrigé comme le roundtrip LUCE l'avait été).
**4.3.11 publiée le 19 novembre 2026 vers 11 h 50** (tag `v4.3.11` sur `main` = `29594b9`, PR #48 et #49, rebase ; tag sur le mot
de Lucie, « oui si c'est un correctif on est obligé », après CI et bâti verts du SHA exact ; publication du premier coup). **Sans
positions, une requête floue longue ne relit plus chaque valeur entière** : un index sans positions vérifie ses candidats sur le
texte stocké, et la coupe du pigeonnier la moins chère au FST est souvent un morceau court (`ledic | …` pour la requête de 230 octets
de l'archiviste, présent dans un tiers des documents d'un index de code). Chaque valeur passait entière dans la distance d'édition
d'une aiguille trop longue pour être bit-parallèle (`last_row` au-delà de 64 octets) : 23 Mo et 6,5 s par segment pour aucun
résultat. La distance ne tourne plus que dans des fenêtres autour des occurrences des morceaux (`briques::stored::piece_windows`,
Levenshtein et coupe en morceaux seulement), assez larges pour que la distance de chaque fin soit celle de la valeur entière :
mêmes occurrences, mêmes spans. 6,8 s → 0,19 s sur 20 000 fichiers (153 ms avec positions). Témoin `test_no_positions_long_fuzzy`
(compteur `n_stored_dp_bytes` du profil, 238 818 → 26 729 octets) ; mesure `test_no_positions_queries` (ignorée). Depuis la 4.3.10,
main porte aussi, en tests seulement : le parcours de corpus commun (`common::corpus::walk`, PR #46) et plus aucun chemin d'un poste
ni test qui passe en sautant (PR #47, `LUCIVY_DIAG_INDEX`).
**4.3.10 publiée le 18 novembre 2026 vers 17 h 30** (tag `v4.3.10` sur `main` = `c1ec97d`, PR #42 à #45, rebase ; tag sur le mot
de Lucie, « ok pour publier 4.3.10 quand pret », après CI et bâti verts du SHA exact). `release.yml` a dû être relancé deux fois :
le job `build / node darwin-x64` n'obtenait pas de runner `macos-latest` (aucune étape, annulé au bout de 15 min), et toute la
publication en dépendait ; rien n'a été publié à moitié. (1) **Les scores d'un OU se somment en f64**, arrondis une fois
(`SumCombiner`, la somme de `DisjunctionMaxCombiner`, le pivot de `block_wand`) : l'union retirait une clause épuisée par
`swap_remove` (`buffered_union.rs`, `refill`), et l'ordre de la somme f32 suivait la disposition des segments, si bien que les mêmes
documents avaient un ulp d'écart d'un index à l'autre. Témoin `test_parse_scores_identical_across_layouts` (41 documents, un segment
ou deux, scores égaux au bit). (2) **`indexed: false` signalé** sur un champ `text` ou `string` (`schema_warnings`, avertissement à
`build_schema`), les champs restant indexés ; lot écrit par Codex le 16, qualifié le 18. (3) `test_compare_two_indexes` :
`LUCIVY_CMP_DETAIL`, `LUCIVY_CMP_ONLY_OUT`. Qualifié sur `-p lucivy-core --no-fail-fast` avec `V3_CORPUS` = un `git archive` de
rag3db et `/tmp/lucivy-cmp` = linux v7.2 (`~/lucivy_bench/linux-7.2` à luciepc, 8d3ae59288f1). Évaluation du travail de Codex :
rag3db `docs/lucivy/18-11-2026/01-evaluation-du-travail-de-codex.md`.
**4.3.9 publiée le 16 novembre 2026 vers 9 h 45** (tag `v4.3.9` sur `main` = `0825bcd`, PR #39 à #41, rebase ; tag sur le mot
de Lucie après CI verte du SHA exact ; publication du premier coup) : une recherche filtrée par `allowed_ids` prend la longueur
moyenne de ses admis. Depuis 4.3.7, N et les fréquences de documents étaient ceux de la vue, mais la longueur moyenne d'un champ
restait celle du corpus entier (`total_num_tokens` mis à l'échelle de N_vue / N_corpus) ; une base qui garde ses versions
fermées (les générations de rag3weaver) classait donc avec la longueur de toute son histoire. `AggregatedBm25StatsOwned::
with_subset(N, tokens par champ)` : `BuildWeightNode` somme, par lecteur filtré, les fieldnorms des admis lus **au milieu
de leur palier** (`view_tokens`, la borne basse sous-estimait de 6 %), corrigés par le total exact du segment
(`inverted_index(f).total_num_tokens()`). Format inchangé. Témoin `test_filtered_scores_ignore_hidden_lengths` (rangs exacts,
scores à 5e-3 relatif : mesuré 3,97e-4 à un shard, 1,89e-3 à deux, contre 3,98e-1 avant). Outil `test_compare_two_indexes`
(`LUCIVY_CMP_A`, `_B`, `_QUERIES`, `_B_IDS` ou `_B_VISIBLE=1`). La marge de `test_merge_drops_dead_ids` est bornée par la
structure (8 octets par plage d'ids gardés), pas par un pourcentage. Conception : rag3db `docs/lucivy/16-11-2026/01-bm25-au-rang-visible.md`.
**4.3.8 publiée le 15 novembre 2026 vers 1 h** (tag `v4.3.8`, `main` = `dd04204`, PR #35 à #38, rebase ; tag sur l'accord
explicite de Lucie, donné d'avance, après CI et bâti verts du SHA exact ; publication du premier coup) : deux défauts du
dictionnaire partagé et la maintenance. (1) Le `.gmap` d'un segment fusionné était l'union de ceux d'entrée : les ids des mots
dont tous les documents sont supprimés restaient, postings vides — `merge_segments_dict` ne garde plus que les ids qui ont un
document vivant (`live_ids_of`). (2) La compaction ne fusionnait que les groupes d'au moins deux segments : un shard réduit à
un segment gardait ses supprimés pour toujours. (3) `IndexWriter::compact_dictionary` (`SuCompactDictionaryMsg`) réécrit le
dictionnaire sur les ids que les `.gmap` validés citent, sans renuméroter. (4) `ShardedHandle::maintain` (purge, compaction,
`index_report` avant et après, garde `max_purge_ratio` 0,5), `live_node_ids`, `index_report`. Sur `Lucivy_Scope` de
code-rag3db-depot après la purge de 8 809 orphelins : 4,27 → 1,16 Go, dictionnaire 513,8 → 400,7 Mo. Témoins
`test_merge_drops_dead_ids`, `test_maintain`. Mesures et tickets : rag3db `docs/lucivy/14-11-2026/02-les-fils-de-lucivy-et-le-profil-leger.md`.
**4.3.7 publiée le 14 novembre 2026 vers 14 h** (tag `v4.3.7`, `main` = `9a09170`, PR #31, rebase ; tag sur le mot de Lucie
après CI et bâti verts du SHA exact ; publication du premier coup) : une recherche filtrée par `allowed_ids` classe comme son
sous-ensemble — `set_alive_bitset` ne mettait pas `num_docs` à jour, la vue (`with_subset_docs`) valait l'index entier et l'IDF
mêlait le N du corpus aux fréquences de la vue (2,26 contre 0,047 sur 100 documents filtrés à 10, pour term, contains, phrase
et parse). Témoin `test_filtered_scores_match_the_subset` (1 et 2 shards). Correction du 13 au soir : `lucivy-wasm` publiait
déjà par trusted publishing (jeton vide à l'étape de publication, provenance signée) ; l'avertissement npm sur les jetons est
général. Mesure du plein texte du dépôt (14 nov.) : 928 Mo de texte indexé, dont 92 % de minifiés et 844 Mo de doublons
(un scope reçoit les lignes qu'il couvre) — rag3db `docs/lucivy/14-11-2026/01-ce-que-pese-lucivy-scope-document-par-document.md`.
**4.3.6 publiée le 13 novembre 2026 vers 22 h 50** (tag `v4.3.6`, `main` = `ea5251d`, PR #29 puis #30, rebase ; tag sur le mot
de Lucie après CI et bâti verts du SHA exact ; publication du premier coup) : `check_dictionary` (Rust `LucivyHandle` et
`ShardedHandle`, Node `checkDictionary()`, Python `check_dictionary()`), qui compte les ids de mots que les segments
référencent et que le dictionnaire ne connaît plus, et dit si une reconstruction est due ; 31 862 + 480 sur l'index sauvé,
0 sur les copies des bases de Lucie (sonde de hotfixs). `lucivy-wasm` n'est apparu sur npm que 17 min après « + publié »
(« being processed »). **À surveiller** : son job publie avec un jeton npm, que npm annonce restreindre (« npm tokens that
bypass 2FA are being restricted… ») — passer `lucivy-wasm` au trusted publishing avant la prochaine version. Ouverts : une
recherche filtrée par `allowed_ids` ne classe pas comme sa vue (N du dépôt, df de la vue ; témoin rouge sur la branche
`4.3.6-score-filtre-par-terme`, ticket rag3db `docs/lucivy/tickets/2026-11-13-une-recherche-filtree-…`), et le poids du plein
texte de la base du dépôt (ticket `2026-11-13-le-plein-texte-du-depot-pese-cent-fois-ses-sources.md`).
**4.3.5 publiée le 13 novembre 2026 vers 20 h** (tag `v4.3.5`, `main` = `aaa7160`, PR #27 puis #28, rebase ; tag posé sur
le mot de Lucie après CI et bâti verts du SHA exact) : une fusion lancée entre deux commits (politique :
`handle_start_merges` ; explicite : `handle_merge`, qui déroulait le DAG du commit) promouvait les segments écrits depuis
le dernier commit sans replier leurs textes dans le dictionnaire partagé ; le commit suivant les sautait et
`delete_consumed_pairs` effaçait leur paire : mots perdus, documents écartés par le flou (« NO WINDOW ») et introuvables
par un mot qu'eux seuls portaient. Trouvé par `test_playground_repro` réécrit (comparaison par chemin, détail en échec),
puis figé sur un index sauvé (31 862 ids du gmap sans texte dans le dictionnaire) ; témoin
`test_merge_keeps_new_words`. Correctif : `PrepareNode` ne promeut que dans un commit, `merge_entries_outside_commit`
pour les deux portes, fusion de segments non commités refusée en v4. **Un index déjà touché garde la perte : à
reconstruire** (dit dans le CHANGELOG). Tests comparant deux recherches par identité stable, test Node qui ferme ses
index. Jobs macOS sans runner relancés à chaque run (piste : bâtir darwin sous Linux avec zig, à essayer).
**4.3.4 publiée le 13 novembre 2026 vers 16 h 15** (tag `v4.3.4`, `main` = `89c024d`, PR #26 depuis la branche `4.3.4`,
rebase ; tag posé sur le mot de Lucie après la CI et le bâti verts du SHA exact) : la variante C des barrières d'arrêt
(Codex, `fa1d027` : admission des envois par un compteur atomique à bit de fermeture, garde empruntée), une boîte
complète seulement après la destruction de l'acteur, de sa boîte et des messages en file ; `close()` et
`Pool::shutdown` l'attendent (`ActorRef::wait_stopped`) ; `Pool::shutdown` dans un handler panique. Deux défauts trouvés
en la qualifiant à luciepc : `drop(discard)` refusé par clippy, et un réveil perdu dans `SchedulerHandle::do_shutdown`
(notifié hors du verrou de la file, présent depuis mars ; `destruction_completion_worker` bloqué aux tours 106 et 152,
piles relevées sous gdb lancé en parent, `ptrace_scope` = 1 ; 1 500 tours verts après). Coût mesuré (harnais
`cout-envoi` de Codex, A/B/C en palindrome, 10 échantillons) : C de −2,5 à −4 % en pinned, jusqu'à −12,7 % en worker à
un producteur ; B, la barrière à mutex, de −12 à −38 %. Rust 1.100 (9 novembre) en CI : trois lints clippy (`lucivy-fst`
levenshtein, `sstable` delta, réécrits sans changement ; ces crates restent en 0.1.1 et 0.27.0) et Cargo range la
sortie des scripts de build sous `build/<crate>/<hash>/out` (le `find` de l'en-tête cxx de `lucivy-cpp` adapté). Deux
jobs macOS annulés à 15 min sans runner attribué (pénurie GitHub, `runner_name` vide, aucune étape) : relancés, verts.
Ticket ouvert : le flou à distance 1 perd des documents trouvés à distance 0 (`test_playground_repro`, 3 rouges sur 5
sur 4.3.3). Numéros : 4.3.x pour tout correctif, 4.4 réservée à un changement d'index ou d'API cassant (Lucie).
**4.3.3 publiée le 11 novembre 2026 vers 17 h 45** (tag `v4.3.3`, `main` = `663975a`, PR #25 « 4.3.3 » après les PR #22,
#23 et #24, toutes fusionnées par rebase ; tag posé par la session sur le mot de Lucie, après la CI verte du SHA exact) :
un correctif, format inchangé — `ShardedHandle::close()` en échec arrête quand même ses pools (chaque écriture tentée, la
première erreur gardée et rendue après l'arrêt du pool de lecture, du routeur — son `Shutdown` attendu — et du pool des
shards ; `closed` posé même en échec ; témoin `a_failed_close_still_stops_its_pools`) ; tests seulement : un test de corpus
sans son corpus rougit avec la recette (`lucivy_core/tests/common/mod.rs`, `LUCIVY_CORPUS_ABSENT_OK=1` posé par la CI).
Tout sorti du premier coup (PyPI 5 wheels + sdist, npm ×7, crates.io ×5, `lucivy-fst` inchangé en 0.1.1). `npm view` des
paquets Linux a d'abord répondu 404 depuis son cache local : `--prefer-online` les montre. La démo (`playground/`) reste en
4.3.2, le WASM n'a pas été rebâti (décision de Lucie). Tickets : `docs/tickets/` sur `main` (PR #24).
**4.3.2 publiée le 7 novembre 2026 vers 22 h** (tag `v4.3.2`, `main` = `dd70c04`, PR #21 depuis les branches
empilées `4.3.1.1-flou-borne` → `4.3.1.2-passage-long`, rebase ; tag posé par la session sur le mot de Lucie, après la CI
verte du SHA exact) : quatre correctifs de recherche, format inchangé — un passage exact d'un document retrouvé à toute
longueur (les chaînes coupées à 8 positions, `MAX_CHAIN_DEPTH`, ratées dès 44 octets en strict et 56 en relâché) ; le
flou d'une requête longue sans plus de O(n²) (le planificateur des briques comptait toutes les sous-chaînes : 200 mots à
distance 1, 4 shards, 15,8 s → 96 ms ; à distance ≥ 2 au-delà de 64 octets, coupes à ±16 octets de la coupe égale, rappel
14/14 avec deux fautes) ; les deux apostrophes cherchées à la requête (`’` contre `'`) ; les clés inconnues
(`boost`, `offset`, `slop`, coquilles, `terms`, `max_expansions`) nommées par `query_warnings`. CI : les runners macOS sur
`macos-latest` (GitHub a retiré `macos-14` ; pas de bâti planifié, il mange le quota d'Actions). Tout sorti du premier coup
(PyPI 5 wheels + sdist, npm ×7, crates.io ×5, `lucivy-fst` inchangé en 0.1.1, release GitHub 12 artefacts). Témoins :
`test_fuzzy_many_terms`, `test_long_exact_passage`, `test_apostrophe_and_unknown_keys` ; tickets : branche `tickets-2026-11-07`.
**4.3.1 publiée le 25 octobre 2026 vers 20 h** (tag `v4.3.1`, `main` = `8561f72`, PR #20 depuis la branche `4.3.1`,
rebase ; tag posé par la session sur autorisation de Lucie, après la CI verte du SHA exact) : concurrence du `ShardedHandle`
— une recherche sous commits concurrents paniquait dans `idf()` (`src/query/bm25.rs`, statistiques de deux états de
l'index) et tuait l'acteur de shard qui la servait, avec sa boîte et ses écritures différées (documents perdus derrière des
commits `Ok`, gels) ; un commit en vol par shard, les écritures, commits et drains différés et traités sur place à sa fin ;
fermer commite toujours (le drop passe par `close()`) ; les écritures d'un shard sans écrivain dites par le commit suivant ;
la page isolée avant le moteur. Sous charge, le code d'avant (`bb07627`) perdait 11 fois sur 80, la 4.3.1 0 fois ; parité
navigateur 21/21 sur 10 000 fichiers. Tout sorti du premier coup (PyPI 5 wheels + sdist, npm ×7, crates.io ×5,
`lucivy-fst` inchangé en 0.1.1, release GitHub 12 artefacts). Relecture et chiffres : `docs/25-10-2026/02-relecture-4.3.1.md`
(branche `docs-pipeline-publication`), pipeline : `01-pipeline-de-publication.md`.
**4.3.0 publiée le 14 septembre 2026 au petit matin** (tag `v4.3.0`, `main` = `8e47953`, PR #19 depuis les branches
empilées `v4.3` → `4.3.0.1-commit-path` → `4.3.0.2-minted-pair`, rebase) : indexation 48 → 35 s à index égal, deux
correctifs d'exactitude présents depuis 4.0.0, la paire mintée renommée ; tout est sorti du premier coup (PyPI 5 wheels +
sdist, npm ×6, `lucivy-wasm`, crates.io ×5, `lucivy-fst` inchangé en 0.1.1, release GitHub 12 artefacts). Autorisation de
Lucie avant de dormir, conditionnée à tout vert et tout à jour (README ×5, ARCHITECTURE.md, article, page, comparatif
régénéré, tableau navigateur remesuré). Rapport : `docs/14-09-2026/01-rapport-nuit-4.3.0.md`.
**4.2.0 publiée le 13 septembre 2026 au soir** (tag `v4.2.0`, `main` = `bf33ddd`, PR #17 depuis la branche
renommée `v4.2` ; GitHub a rebasé les commits à la fusion, donc le tag a attendu la CI verte du **nouveau** SHA de
`main`) : indexation ×2 à index égal, résultats lus à la demande, comparatif régénéré. **Aléa** : PyPI, les six
paquets npm et `lucivy-wasm` sont sortis, `luciole` et `lucistore` aussi, mais **`ld-lucivy` a échoué sur
crates.io** — il compilait contre le `lucivy-fst` 0.1.0 publié, qui n'a pas `MapBuilder::with_registry` (ajouté le
jour même sans bump), donc `lucivy-core` et `sparse-vector` 4.2.0 n'ont pas suivi. Correction (branche `v4.3`) :
`lucivy-fst` 0.1.1 publié **en premier** par le workflow (version lue par `cargo metadata`, chaque crate la
sienne), trusted publisher ajouté sur crates.io pour `lucivy-fst` par Lucie, et tous les jobs de publication
**sautent une version déjà présente** (PyPI `skip-existing`, npm `npm view` avant `npm publish`, crates.io
déjà) — le rattrapage se fait par `workflow_dispatch` de `release.yml` sur `main` avec `publish=true`, qui ne
republie que ce qui manque. Le premier dispatch a été **refusé par l'environnement** (`release` n'autorisait que
les tags `v*` comme cible de déploiement : trois jobs en échec en 1 s sans étape, crates.io sauté) ; depuis, `main` est
aussi une branche de déploiement autorisée (`gh api -X POST repos/…/environments/release/deployment-branch-policies
-f name=main -f type=branch`), et **le chemin de republication partielle est** : `gh workflow run release.yml --ref
main -f publish=true` — chaque job saute ce qui existe déjà, « attach to the release » ne tourne que sur un tag. Leçon :
**un crate modifié doit changer de numéro avant le tag**, même la fourche FST.
**CI depuis le 11 septembre au soir (branche `v4.1`)** : trois fichiers, un rôle chacun. `ci.yml` — le code est
juste : lib ×3 jeux de features, clippy, **toute la suite `lucivy-core` et `lucivy-cpp`**, vérité terrain du dépôt,
**pytest** et **toutes les suites Node**, C++ — à chaque push sur `main` et sur une branche `v…`, à chaque PR vers
`main` ; `build.yml` — 5 plateformes Python/Node, sdist, WASM — sur les PR vers `main`, les pushes de `main` qui
touchent aux bindings, à la main ; `release.yml` (tag `v*`) **appelle** les deux avant de publier : le job `checks`,
une copie de la CI, n'existe plus. Chemin vers `main` : une PR depuis la branche de travail, fusion quand tout est
vert, puis le tag. Les jobs de publication restent dans `release.yml` (trusted publishing lié à ce nom de fichier
et à l'environnement `release`).


| Registre | Package | Publié | Date |
|----------|---------|---------|---------|
| PyPI | `lucivy` | **4.3.11** (19 novembre 2026), **4.3.10** (18 novembre 2026), **4.3.9** (16 novembre 2026), **4.3.8** (15 novembre 2026), **4.3.7** (14 novembre 2026), **4.3.6** (13 novembre 2026, nuit), **4.3.5** (13 novembre 2026, soir), **4.3.4** (13 novembre 2026), **4.3.3** (11 novembre 2026), **4.3.2** (7 novembre 2026), **4.3.1** (25 octobre 2026), **4.3.0** (14 septembre 2026), **4.2.0** (13 septembre 2026 au soir), **4.1.0** (13 septembre 2026), **4.0.0**, **4.0.1**, **4.0.2** (5 wheels `cp39-abi3` : manylinux_2_28 x86_64 + aarch64, macOS x86_64 + arm64, win_amd64 ; + sdist) — par le tag | 6 septembre 2026 (nuit, puis 14 h 30) |
| npm | `lucivy` + `lucivy-linux-x64-gnu`, `lucivy-linux-arm64-gnu`, `lucivy-darwin-x64`, `lucivy-darwin-arm64`, `lucivy-windows-x64` | **4.3.11**, **4.3.10**, **4.3.9**, **4.3.8**, **4.3.7**, **4.3.6**, **4.3.5**, **4.3.4**, **4.3.3**, **4.3.2**, **4.3.1**, **4.3.0**, **4.2.0**, **4.1.0**, **4.0.0**, **4.0.1**, **4.0.2** — par le tag | 6 septembre 2026 (nuit, puis 14 h 30) |
| npm | `lucivy-wasm` | **4.3.11**, **4.3.10**, **4.3.9**, **4.3.8**, **4.3.7**, **4.3.6**, **4.3.5**, **4.3.4**, **4.3.3**, **4.3.2**, **4.3.1**, **4.3.0**, **4.2.0**, **4.1.0**, **4.0.0**, **4.0.1**, **4.0.2** (job `wasm` + `publish-wasm`) | 6 septembre 2026 (nuit, puis 14 h 30) |
| crates.io | `ld-lucivy`, `lucivy-core`, `luciole`, `lucistore`, `sparse-vector` (+ `lucivy-fst` 0.1.x) | **4.3.11** (19 novembre, par le tag, du premier coup), **4.3.10** (18 novembre, par le tag, après deux relances d'un job macOS sans runner), **4.3.9** (16 novembre, par le tag, du premier coup), **4.3.8** (15 novembre, par le tag, du premier coup), **4.3.7** (14 novembre, par le tag, du premier coup), **4.3.6** (13 novembre dans la nuit, par le tag, du premier coup), **4.3.5** (13 novembre au soir, par le tag, après relance d'un job macOS), **4.3.4** (13 novembre, par le tag, après relance des jobs macOS), **4.3.3** (11 novembre, par le tag, d'un coup), **4.3.2** (7 novembre, par le tag, d'un coup), **4.3.1** (25 octobre, par le tag, d'un coup), **4.3.0** (14 septembre, par le tag, d'un coup), **4.2.0** (le 13 septembre au soir : `luciole` et `lucistore` par le tag, `lucivy-fst` 0.1.1, `ld-lucivy`, `lucivy-core` et `sparse-vector` par le dispatch de rattrapage), **4.1.0**, **4.0.0**, **4.0.1**, **4.0.2** — par le tag, en dernier | 6 septembre 2026 (nuit, puis 14 h 30) |
| (avant) | tout | 3.0.7 le 28 août (nuit), 3.0.8 le 28 août à 15 h | |

3.0.7 dans la nuit du 27 au 28, juste après 3.0.6 : **le fuzzy relâché
perdait des documents** depuis le 23 août (donc 3.0.2 à 3.0.6). `auto`
choisissait le générateur `pivot`, qui tire ses candidats des postings de
trigrammes — lesquels n'existent qu'à l'intérieur des chunks d'un token — donc
une occurrence dont les trigrammes partagés enjambent tous un séparateur n'a
aucun posting et **son document n'est pas rendu du tout**. Corrigé : séparateurs
relâchés ⇒ `pivot` exclu, condition connue d'avance. Trouvé par un nouveau
panel `v3_ground_truth_demo` (93 605 fichiers du kernel, comptes **et** spans
comparés à une lecture du disque) ; `bench_sharding` ne pouvait pas le voir,
toutes ses lignes affichent « 20 hits » parce que 20 est le plafond de
résultats. Détail : `docs/28-08-2026/02-fuzzy-perdait-des-documents.md`.
**L'environnement `release` n'a aucun réviseur requis** — les publications
partent seules dès qu'un tag correspond.

3.0.6 juste avant : **npm est passé au trusted publishing**
(OIDC) — les 6 paquets que publie `release.yml` ont un publieur de confiance
`L-Defraiteur/lucivy` / `release.yml` / environnement `release` /
permission `publish`, le secret `NPM_TOKEN` a été supprimé, et la CI a tout
publié **sans un seul OTP**, avec attestation de provenance signée. Vérifier
la configuration : `npx -y npm@latest trust list <paquet> --otp=<code>` (un
OTP par appel, et le nom du paquet est obligatoire malgré la doc).
`lucivy-wasm` est publié par le job `wasm` + `publish-wasm` de `release.yml` depuis **3.0.8**
(commit `657af55` ; il n'y a jamais eu de 3.0.9 — la note qui suit datait de 3.0.6) : aucun workflow ne construisait alors le
WASM (`build.sh` demande emsdk + nightly `-Z build-std`), donc son trusted
publisher ne sert à rien tant qu'un job emscripten n'existe pas — à ajouter,
`build.sh` marche déjà tel quel avec `mymindstorm/setup-emsdk` puisqu'il
retombe sur `emcc` dans le `PATH` si `$HOME/emsdk` est absent.
**Attention compat** : `sparse.mmap` passe en format v3, un binaire 3.0.5 ne
lira pas un index écrit par 3.0.6.

3.0.5 le 26 au soir : **binaires pour cinq plateformes** par
`.github/workflows/release.yml` (matrice maturin + cargo, Linux dans
manylinux_2_28, Intel macOS cross-compilé depuis `macos-14` — `macos-13`
n'a plus de runner), GitHub Release `v3.0.5` avec les 11 artefacts, PyPI
par **trusted publishing** (OIDC, plus de token), npm à la main cette fois
(le token « bypass 2FA » ne contournait rien → `EOTP` ; et npm a refusé le
nom `lucivy-win32-x64-msvc` pour « spam », d'où `lucivy-windows-x64`).
Prochaine version : configurer le trusted publisher npm sur les 6 paquets
(ils existent maintenant) et supprimer `NPM_TOKEN`. Les jobs de
publication attendent l'approbation de l'environnement `release` **et**
la variable **de dépôt** `PUBLISH_ENABLED=true` (pas d'environnement : le
`if:` d'un job ne voit pas celles-là). Page de présentation + troncature
signalée dans la même version (voir `CHANGELOG.md`, `RELEASE.md`).
3.0.4 le 26 à midi : recherche filtrée = vrai pré-filtre (regex sur 10 ids
126 → 4 ms), stack overflow du look-ahead corrigé. 3.0.3 la même nuit : palier fuzzy = distance vérifiée, playground mobile, index
à moitié écrit reconstruit, montage OPFS. 3.0.2 juste avant : CI verte, bornes
mémoire côté requête, paliers fuzzy raccordés (voir `CHANGELOG.md`). Avant : 3.0.0 puis 3.0.1 le même soir : les crates 3.0.0 étaient partis avant deux
correctifs du cœur (interblocage lazy sans `blob_len`, message de
finalisation perdu) et avec leurs README 2.x. Leçon : **publier les crates en
dernier**, après les bindings et les README, pas en premier.

Précédent : `ld-lucivy` / `lucivy-core` 2.0.0, `luciole` / `lucistore` 0.1.0,
PyPI 2.0.1, npm 2.0.2. Tokens de publication : `.vault/` (ignoré par git),
`source .vault/load.sh` ; npm demande un OTP en direct.

Règle : **tout le workspace porte le même numéro** (décision du 25 août) —
une seule version à retenir pour les utilisateurs.

Ordre de publication crates.io : `luciole` → `lucistore` → `ld-lucivy` →
`lucivy-core` (→ `sparse-vector`). Jamais de `cargo publish` sans le feu vert
explicite de Lucie.
