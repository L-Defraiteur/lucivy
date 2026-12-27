# `Box<dyn Query>` ne transmet pas `prescan_truncated`

*Ouvert le 25 décembre 2026, en cherchant les requêtes qui enveloppent une sous-requête sans lui transmettre le
pré-balayage. Lu, pas joué.*

**État** : ouvert, non corrigé, non prouvé.

## Le constat

`impl Query for Box<dyn Query>` (`src/query/query.rs`) transmet à la requête boîtée toutes les méthodes du
pré-balayage, sauf `prescan_truncated`. Celle-ci garde le défaut du trait, `false`.

Or presque tous les appels passent par une boîte : le nœud `build_weight` appelle `self.query.prescan_truncated()` sur
un `Box<dyn Query>`, et `BooleanQuery` comme la macro `forward_prescan_to_subqueries!` l'appellent sur des
`&Box<dyn Query>`. La résolution de méthode trouve d'abord l'implémentation pour `Box<dyn Query>` : la lecture dit
donc que l'indicateur de troncature (`LUCIVY_MAX_MATCHES_PER_SEGMENT`) ne remonte jamais, et que
`last_search_truncated()` reste faux.

Le témoin `test_truncation_flag.rs` dit le contraire s'il est vert : c'est à vérifier en le jouant, avant toute
correction. S'il est vert, la lecture se trompe quelque part, et ce ticket se ferme.

## Ce qui est proposé

Si le témoin est rouge : ajouter à l'implémentation pour `Box<dyn Query>`
`fn prescan_truncated(&self) -> bool { self.as_ref().prescan_truncated() }`, après avoir vu le rouge.
