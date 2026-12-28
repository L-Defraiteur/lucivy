# Deux vidages par recherche sous écriture continue

**Ouvert le 28 décembre 2026**, sur une relecture de la 4.6.9 (la vue unique d'une recherche). Un coût, pas un défaut de
résultat ; non mesuré.

## Ce qui se passe

Depuis la 4.6.9, une recherche vide le pipeline et commite les shards non commités dans `search_views`, à son départ ; puis
les nœuds `drain` et `flush` de son DAG refont la même chose. Sans écriture entre les deux, le second passage ne trouve rien
et coûte peu. Sous écriture continue, des documents arrivent entre les deux : chaque recherche fait alors deux vidages et
deux commits au lieu d'un.

## Où regarder

`lucivy_core/src/sharded_handle.rs`, `search_views`, et les nœuds `drain` et `flush` de `lucivy_core/src/search_dag.rs`.

## Ce qu'on propose

Mesurer d'abord : recherches par seconde et commits par recherche, avec et sans un écrivain continu, à 4.6.8 et à 4.6.9.
Si l'écart compte, que les nœuds `drain` et `flush` sautent quand les vues de la recherche sont déjà prises.
