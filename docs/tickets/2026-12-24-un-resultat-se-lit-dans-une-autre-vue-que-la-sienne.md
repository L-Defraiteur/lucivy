# Un résultat se lit dans une autre vue que celle où il a été trouvé

*Ouvert le 24 décembre 2026, après trois abandons d'un témoin de charge (recherches et commits ensemble), lus dans
leurs cœurs.*

**État** : ouvert ; correction en cours sur la branche `fix/a-result-keeps-its-view` (et `-4.6`, `-4.7`).

## Le défaut

`ShardedHandle::search` rend des `ShardedSearchResult { score, shard_id, doc_address }`. Un `DocAddress` est un numéro
de segment (`segment_ord`, la place du segment dans la liste du `Searcher`) et un numéro de document dans ce segment.
Il ne veut rien dire hors du `Searcher` où il a été trouvé : c'est un indice dans **sa** liste de segments.

Le résultat ne garde pas ce `Searcher`. Tout ce qui le résout ensuite (`node_ids_of`, `fetch_docs`, les surlignages)
prend `shard.reader.searcher()` **du moment**. Entre la recherche et la résolution, la liste des segments peut avoir
changé :

- un commit recharge le lecteur (un segment de plus) ;
- une fusion remplace plusieurs segments par un seul ;
- une autre recherche, sur un autre fil, recharge le lecteur quand le pli du dictionnaire a fini
  (`LucivyHandle::try_wait_dictionary_fold` appelle `reader.reload()`).

Alors :

- `segment_ord` dépasse la nouvelle liste : `Searcher::segment_reader` panique (indice hors bornes,
  `src/core/searcher.rs`), et `Searcher::doc` indexe `store_readers[segment_ord]` sans vérifier ;
- ou, pire, `segment_ord` tombe sur **un autre segment** (ou le même segment renuméroté après une fusion qui a retiré
  des documents effacés) : on rend l'identifiant, le document ou les surlignages **d'un autre document, sans erreur**.

La recherche elle-même est juste ; c'est sa lecture après coup qui se trompe.

## Ce qu'on a vu

Un témoin de charge : trois fils cherchent en boucle (`search` puis `node_ids_of`) pendant qu'un écrivain commite en
boucle. Trois fois sur une série, un fil chercheur panique (indice hors bornes dans `Searcher::segment_reader`, appelé
par `node_ids_of`). Le témoin attendait alors ses fils 30 s, puis disait « did not end within 30 s » et s'arrêtait par
`abort()` : la panique était prise pour un gel. Le même défaut se lit dans le code des lignes 4.6 et 4.7.

## Tous les endroits qui lisent un résultat hors de sa vue

Relevé dans le code, ligne principale (les numéros bougent d'une ligne à l'autre, les noms non) :

**`lucivy_core`**

1. `ShardedHandle::node_ids_of` : `shard.reader.searcher()` puis `segment_reader(segment_ord)` — panique ou mauvais
   identifiant.
2. `ShardedHandle::fetch_docs` : un `searcher()` par shard pris à l'appel, puis `searcher.doc(doc_address)` — panique
   (`store_readers[segment_ord]`) ou document d'un autre ; le regroupement par `(shard, segment_ord)` suppose aussi une
   seule vue.
3. `ShardedHandle::search_with_docs` : recherche, puis `fetch_docs`, puis `searcher()` repris pour le `segment_id` des
   surlignages — trois vues possibles pour un seul résultat.
4. `ShardedHandle::search_internal` (la passe de réparation des surlignages quand le puits déborde) : lit les
   `_node_id` des résultats de la première passe avec un `searcher()` repris.
5. `Searcher::doc` (moteur, `src/core/searcher.rs`) : indexe `store_readers[segment_ord]` sans vérifier ; et
   `Searcher::segment_reader` panique hors bornes. Ce n'est pas la cause, c'est ce qui transforme une adresse périmée
   en panique au lieu d'une erreur.
6. Le passage par le fil des acteurs : `execute_weight_on_shard` prend sa vue, rend des adresses, et **jette la vue** ;
   `SearchShardNode`, `MergeResultsNode` et la passe par lots de `search_once` (`ScoredEntry`) ne la portent pas.
   Le vieil acteur générique (`create_shard_actor`, `ShardSearchReply`, encodé en octets) ne peut pas la porter : il
   n'est plus lancé (`spawn_shard_actors` n'a pas d'appelant).
7. `LucivyHandle::search` / `search_filtered` (un shard seul) rendent aussi des `(score, DocAddress)` sans leur vue.
   Leurs appelants sont des tests ; une résolution après coup par un appelant aurait le même défaut.

**Liaisons** (chacune résout les surlignages avec `shard.reader.searcher()` repris, après `node_ids_of`) :

8. `bindings/cpp/src/lib.rs`, `collect_results_with_highlights`.
9. `bindings/python/src/lib.rs`, la collecte des résultats (surlignages).
10. `bindings/nodejs/src/lib.rs`, idem.
11. `bindings/emscripten/src/lib.rs`, `collect_sharded_results`.
12. `lucivy_fts/rust/src/bridge.rs`, `collect_search_results` et `collect_search_results_with_highlights` : document lu
    par `searcher.doc(doc_address)` dans une vue reprise, puis surlignages.

**Voisins, même famille, mais pas une résolution** (relevés, non corrigés par ce lot) :

- `BuildWeightNode` prend trois fois `searcher()` (statistiques, segments v3 à préparer, shard 0), et l'acteur en
  reprend un pour exécuter : la préparation et l'exécution d'une même recherche peuvent voir deux vues. Le cache de
  préparation est rangé par `segment_id` : un segment arrivé entre les deux n'y est pas. Aucune adresse fausse, mais des
  statistiques et un cache d'une autre vue.
- `ShardedHandle::export_stats` prend aussi deux vues (statistiques, préparation).
- La passe de réparation des surlignages relance une recherche : si une fusion passe entre les deux, les surlignages
  sont rangés sous les `segment_id` de la nouvelle vue, et ceux des résultats de la première manquent (rien de faux,
  des surlignages absents).
- Des tests lisent leurs résultats avec `shard.reader.searcher()` (`test_highlight_cap.rs`, `test_federated_search.rs`,
  `test_sfx_v3_*`, tests de `handle.rs`) : justes tant qu'ils ne commitent pas entre deux, mais le même motif.

## Ce qui est proposé

- **Un résultat garde la vue où il a été trouvé** : `ShardedSearchResult` porte le `Searcher` du shard
  (`view: Option<Searcher>`, un `Arc` partagé par tous les résultats d'un shard dans une même recherche). L'acteur rend
  sa vue avec ses adresses ; les nœuds de fusion et la passe par lots la portent.
- **Tout ce qui résout lit dans cette vue** : `ShardedHandle::view_of(&r)` (la vue du résultat ; sans vue, celle du
  moment, comme avant) et `ShardedHandle::segment_id_of(&r)` (pour les surlignages, avec une erreur au lieu d'une
  panique si l'adresse sort de la vue). `node_ids_of`, `fetch_docs`, `search_with_docs`, la passe de réparation et les
  liaisons passent par eux.
- **`Searcher::doc` vérifie son indice** et rend une erreur au lieu de paniquer.
- **Le coût** : 8 octets de plus par résultat, et les segments de la vue gardés tant qu'un résultat vit. Un segment
  remplacé par une fusion est effacé du répertoire comme avant, mais ses fichiers restent ouverts (projetés en mémoire)
  jusqu'à la fin du dernier résultat qui le cite : la place n'est rendue qu'à ce moment. Le chiffre mesuré est donné
  plus bas.

## Le témoin

Une porte de faute `ShardedHandle::before_resolving_results`, au début de chaque résolution. Le témoin y fait, une
fois, une fusion de tous les segments en un seul (`compact`), qui recharge le lecteur : l'ordre est forcé, sans
sommeil ni chance. Index à deux segments, un document effacé, une recherche qui touche les deux. Avant la correction :
une panique ou de mauvais identifiants, à chaque tour. Après : les bons identifiants, documents et surlignages.

## Le coût mesuré

*(à remplir avec la mesure)*

## Ce qui reste à décider

- Une adresse sans vue (résultat construit par un appelant, ou décodé d'octets) se résout encore dans la vue du
  moment : faut-il l'interdire (erreur) plutôt que garder l'ancien comportement ?
- La préparation et l'exécution d'une recherche dans une seule vue (voisins ci-dessus).
