# Deux témoins à portes du moteur tombent sous deux fils

**Ouvert le 29 décembre 2026**, avec le travail `test doors (failpoints)` de la CI, qui joue les portes sous les fils de la
machine puis sous `LUCIVY_SCHEDULER_THREADS=2`. Ces deux-là tomberont sous deux fils tant que la cause n'est pas lue ; ils
ne sont pas cachés.

## Ce qui se passe

Sous `LUCIVY_SCHEDULER_THREADS=2`, à v4.6.9, deux fois sur deux, `--features failpoints --test failpoints` passe à 44 sur
46 :

- `test_failpoints_a_merge_never_commits_a_commit_that_was_refused` : « the commit fails » — le commit que la porte
  `save_metas` (`1*return`) devait refuser réussit ;
- `test_failpoints_after_a_refused_commit_the_cleaning_never_deletes_a_pair_a_later_meta_names` : « the second commit fails
  to write meta.json » — de même.

luciole écrit pendant ce temps « `wait("flush_indexer")` blocked 10s », un fil en tâche et l'autre en acteur indexeur.

À v4.6.8, sous deux fils, la même suite ne va pas jusqu'à eux : elle se fige à son dixième témoin
(`test_failpoints_a_fold_that_panics_releases_its_slot`), le blocage que la 4.6.9 répare.

## Ce qui est supposé, pas prouvé

Sous deux fils, l'un tenu par une fusion à sa porte, une autre écriture de `meta.json` (celle qui suit un pli du
dictionnaire) prendrait le coup unique de la porte avant le commit que le témoin vise. Ce serait un défaut du montage, pas du
moteur. À prouver par un relevé de chaque appel à `save_metas` (le fil, la pile) entre la pose de la porte et le commit.

## Ce qui reste à faire

1. Le relevé, sous deux fils et sous les fils par défaut.
2. Les deux témoins seuls à v4.6.8 sous deux fils.
3. L'attente de dix secondes de `flush_indexer`, lue pour elle-même : avec deux fils, est-ce un vrai blocage borné ?
4. Selon le relevé : réparer le montage (une porte qui ne vise que le commit du témoin), ou le moteur.
