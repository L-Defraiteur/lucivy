# Deux témoins à portes du moteur tombent sous deux fils, après leurs voisins

**Ouvert le 29 décembre 2026**, avec le travail `test doors (failpoints)` de la CI, qui joue les portes sous les fils de la
machine puis sous `LUCIVY_SCHEDULER_THREADS=2`. Ces deux-là y tombent sous deux fils tant que la cause n'est pas réparée ; ils
ne sont pas cachés. **Le défaut est d'avant la 4.6.9** (mesuré, ci-dessous).

## Ce qui se passe

Sous `LUCIVY_SCHEDULER_THREADS=2`, dans la suite entière `--features failpoints --test failpoints` (`--test-threads=1`) :

- `test_failpoints_a_merge_never_commits_a_commit_that_was_refused` : « the commit fails » — le commit que la porte
  `save_metas` (`1*return`) devait refuser réussit ;
- `test_failpoints_after_a_refused_commit_the_cleaning_never_deletes_a_pair_a_later_meta_names` : « the second commit fails
  to write meta.json » — de même.

luciole écrit pendant ce temps « `wait("flush_indexer")` blocked 10s », un fil en tâche et l'autre en acteur indexeur.

## Ce qui est mesuré (29 décembre 2026, sous deux fils)

| | v4.6.8 | v4.6.9 |
|---|---|---|
| la suite entière | se fige à son dixième témoin (`test_failpoints_a_fold_that_panics_releases_its_slot`), deux fois | 44 sur 46, deux fois : ces deux-là |
| la suite entière sans ce dixième témoin | 33 sur 35, deux fois : **ces deux-là** | 43 sur 45, deux fois : **ces deux-là** |
| chacun seul | passe, deux fois sur deux | passe, trois fois sur trois |

Un relevé de chaque appel à `save_metas` après la pose de la porte (une variante jamais commitée, à v4.6.9) montre que le
premier appel est le commit même du témoin, sous deux fils comme sous les fils par défaut : rien ne vole le coup de la porte
quand le témoin tourne seul.

## Ce que cela dit

Les deux témoins dépendent de ce que les témoins d'avant, dans le même processus, laissent en cours (une fusion, un pli,
l'état des portes) : seuls, ils passent ; après leurs voisins, sous deux fils, ils tombent, à v4.6.8 comme à v4.6.9.

## Ce qui reste à faire

1. Trouver le voisin qui laisse quelque chose en cours : jouer la suite par moitiés, sous deux fils.
2. Lire l'attente de dix secondes de `flush_indexer` pour elle-même : avec deux fils, un vrai blocage borné, ou l'effet d'un
   travail laissé par un voisin ?
3. Réparer le montage (chaque témoin attend que ce qu'il a lancé soit fini, et la porte ne vise que son propre commit), ou
   le moteur si le voisin révèle un défaut.
