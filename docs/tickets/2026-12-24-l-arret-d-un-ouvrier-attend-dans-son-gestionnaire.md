# L'arrêt d'un ouvrier attend sa finalisation dans son gestionnaire d'acteur

*Ouvert le 24 décembre 2026, à la relecture des corrections du dictionnaire de shard.*

**État** : ouvert. Le défaut existait avant cette branche : il est vu sur la 4.7.2, à `c5d2441`, sans aucun changement.

## Le défaut

`IndexerState::handle_shutdown` (`src/indexer/indexer_actor.rs`, vers la ligne 362) soumet la finalisation du segment
en cours, puis l'attend avec `wait_pending_finalize`. Or `wait_pending_finalize` appelle `scheduler.wait`, une attente
coopérative, et ceci depuis le gestionnaire d'`IndexerShutdownMsg`. luciole l'interdit et panique :

```
thread 'scheduler-0' panicked at luciole/src/reply.rs:312:13:
[luciole] FATAL: cooperative wait ("pending_finalize") inside actor handler. Use pipe_to/collect_to/task_pipe_to instead of blocking waits in handlers.
```

Cela se produit quand un écrivain est lâché, ou arrêté, alors qu'un segment est en cours. La panique est rattrapée,
et les tests passent : `test result: ok. 8 passed`, sur le binaire `failpoints` de la 4.7.2. Mais la finalisation
n'est plus attendue, et le segment en cours peut finir après l'arrêt de l'acteur.

## Ce qu'on a vu

- **Sur la 4.7.2 (`c5d2441`)**, binaire `failpoints` entier, sans changement : la panique sort pendant
  `test_failpoints_a_compaction_that_misses_a_segment_loses_no_word`, juste après `test_fail_on_flush_segment`, qui
  lâche un écrivain avec un segment en cours.
- **Sur la branche** : la même panique, dans `test_failpoints_documents_accepted_after_a_failed_flush_are_indexed_or_the_commit_fails`.

## La réparation

Remplacer l'attente par un message, comme le dit luciole (`pipe_to`, `collect_to` ou `task_pipe_to`). La
finalisation renvoie son résultat à l'acteur par un message, et l'acteur ne s'arrête qu'après l'avoir reçu. Il faut
aussi un témoin : un écrivain lâché avec un segment en cours, aucune panique luciole, et le segment finalisé ou
annoncé perdu.
