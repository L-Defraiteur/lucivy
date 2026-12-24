# Les tests de fusion ignorés depuis le passage aux acteurs

*Ouvert le 24 décembre 2026, à la fin des corrections du dictionnaire de shard
(`fix/dictionary-pairs-deleted-under-the-meta-lock`). Ces tests touchent la même zone : la fusion, le ramassage et la
suppression pendant une fusion.*

**État** : ouvert.

## Ce qui est ignoré

Neuf tests portent la même raison, `#[ignore = "merge timing: async merge in actor system doesn't complete before
assertion"]`. Depuis que les fusions tournent comme tâches de l'ordonnanceur, ces tests affirment avant que la
fusion ait fini.

| fichier:ligne | test |
|---|---|
| `src/core/tests.rs:240` | `garbage_collect_works_as_intended` |
| `src/core/tests.rs:348` | `test_positions_merge_bug_non_text_json_vint` |
| `src/core/tests.rs:374` | `test_positions_merge_bug_non_text_json_bitpacked_block` |
| `src/indexer/commit_dag.rs:556` | `test_commit_dag_merges_all_segments` |
| `src/indexer/commit_dag.rs:608` | `test_commit_dag_with_deletes` |
| `src/indexer/segment_updater.rs:813` | `test_delete_during_merge` |
| `src/indexer/merger.rs:1516` | `merges_f64_fast_fields_correctly` |
| `src/indexer/index_writer.rs:2818` | `test_index_events_commit_and_merge` |
| `src/directory/mmap_directory/mod.rs:680` | `test_mmap_released` |

Les autres `#[ignore]` du dépôt ont une autre raison et restent hors de ce ticket :
- des mesures ou des bancs à jouer à la main ;
- des tests qui demandent un index réel ou un service extérieur ;
- `test_format_6` et `test_format_7`, dont la forme TermInfo a changé.

## Ce qu'il faudrait

Rendre chaque test jouable en attendant la fin de la fusion **sans dormir** :
- `IndexWriter::wait_merging_threads` ;
- ou une attente sur les événements de l'index, la fin d'une fusion étant publiée (`subscribe_index_events`) ;
- ou une porte de test qui signale quand un lot de fusions est enregistré (`merges_done::after`, déjà sous
  `failpoints`).

Chaque test retrouve alors son assertion d'origine. Un test qui tombe une fois rendu jouable est un défaut à part,
avec son propre ticket.

Les trois tests du ramassage et de la suppression pendant une fusion (`garbage_collect_works_as_intended`,
`test_delete_during_merge`, `test_commit_dag_with_deletes`) passent en premier, parce qu'ils touchent la zone de ces
corrections.
