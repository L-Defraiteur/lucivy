# Un résultat se lit dans une autre vue que celle où il a été trouvé

*Ouvert le 24 décembre 2026, après trois abandons d'un témoin de charge (recherches et commits ensemble), lus dans
leurs cœurs.*

**État** : corrigé sur les branches `fix/a-result-keeps-its-view` (ligne principale), `fix/a-result-keeps-its-view-4.6` et
`fix/a-result-keeps-its-view-4.7`, avec les passes ci-dessous.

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

- La préparation et l'exécution d'une même recherche prennent des vues différentes. **Ce n'est pas un voisin sans
  conséquence, c'est une perte de résultats** : voir la section « La préparation et l'exécution dans deux vues » plus
  bas (corrigé le 25 décembre 2026). Ce ticket disait à tort « aucune adresse fausse, mais des statistiques et un
  cache d'une autre vue ».
- `ShardedHandle::export_stats` prend aussi deux vues (statistiques, préparation) : même section.
- La passe de réparation des surlignages relance une recherche : si une fusion passe entre les deux, les surlignages
  sont rangés sous les `segment_id` de la nouvelle vue, et ceux des résultats de la première manquent (rien de faux,
  des surlignages absents).
- Des tests lisent leurs résultats avec `shard.reader.searcher()` (`test_highlight_cap.rs`, `test_federated_search.rs`,
  `test_sfx_v3_*`, tests de `handle.rs`) : justes tant qu'ils ne commitent pas entre deux, mais le même motif.

## Ce qui est corrigé

Les endroits 1 à 6 et 8 à 12 ci-dessus lisent maintenant le résultat dans sa vue :

- `ShardedSearchResult` porte `view: Option<Searcher>` (champ public ajouté : une construction littérale par un
  appelant doit l'ajouter, `None` pour l'ancien comportement) ;
- `execute_weight_on_shard` rend sa vue avec ses adresses, `ShardMsg::Search` la porte, `SearchShardNode` la colle à
  chaque résultat, `MergeResultsNode` et la passe par lots (`ScoredEntry`) la gardent ;
- `ShardedHandle::view_of` et `ShardedHandle::segment_id_of` (nouveaux, publics) ; une adresse hors de la vue (segment
  ou document) est une erreur qui le dit, jamais une panique ;
- `node_ids_of`, `fetch_docs` (regroupé par shard, vue et segment), `search_with_docs`, la passe de réparation et les
  cinq liaisons passent par eux ;
- `Searcher::doc` vérifie le numéro de segment.

Non corrigés : l'endroit 7 (`LucivyHandle::search`, un shard seul, sans appelant hors des tests) et les voisins.

## Ce qui était proposé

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

`what_a_kept_view_holds_after_a_merge_and_gives_back_when_its_results_go` (`test_result_keeps_its_view.rs`, mesure
imprimée), le 24 décembre 2026, sur les trois lignes, avec les mêmes chiffres :

- **un résultat** pèse 32 octets au lieu de 24 (`size_of::<ShardedSearchResult>()`). La vue est un `Arc` partagé par
  les résultats d'un shard dans une même recherche, donc il n'y a pas de copie ;
- **les segments retenus** : 8 000 documents en 9 segments, fusionnés en 1 (`compact`) pendant que 10 résultats vivent.
  Les 117 fichiers des segments remplacés sont effacés du répertoire comme avant, mais ils restent projetés en mémoire,
  soit **2,58 Mo** (2 580 480 octets sur la ligne principale, 2 584 576 sur 4.6 et 4.7). Quand les résultats partent,
  il en reste 0. Sans la correction, il en reste 0 tout de suite, et les résultats lus après la fusion sont faux.

La place retenue est celle des segments de la vue, soit au plus la taille de l'index au moment de la recherche, tant
qu'un résultat vit. Une recherche longue, ou des résultats gardés longtemps par un appelant, retardent d'autant le
moment où le disque rend la place d'une fusion. Sur un répertoire paresseux (en mémoire ou par blocs), un segment
effacé par le ramasse-miettes pendant qu'un résultat vit n'a pas été éprouvé ici.

## Le rouge et le vert

Les deux témoins sont :

- `a_result_is_read_in_its_own_view_after_a_merge_reloads_the_reader` (`test_result_keeps_its_view.rs`), où la fusion
  se fait à la main entre deux appels ;
- `a_result_is_read_in_its_own_view_when_the_reader_reloads_at_the_door` (`test_failpoints.rs`), où la fusion se fait à
  la porte, dans l'appel.

Avant la correction, ils sont rouges à chaque tour, sur les trois lignes :

- deux segments (Spread) : `node_ids_of`, `fetch_docs` et `search_with_docs` paniquent avec « index out of bounds: the
  len is 1 but the index is 1 », à `src/core/searcher.rs:139` (`segment_reader`) ou `:89` (`doc`) ;
- un segment renuméroté (Shifted) : ils lisent **en silence le document voisin**, et `search_with_docs` le rend sans
  surlignage.

Après la correction, les dix cas lisent les bons documents, avec leurs surlignages.

## La garde du témoin de charge

`searches_and_commits_together_for_a_minute_lose_no_word_and_never_freeze` attend maintenant ses fils un par un. Il
dit « a thread panicked: <fil> panicked: <message> » pour un fil qui a paniqué. Il ne s'arrête par `abort()` que pour un
fil encore pris dans une opération 120 s après l'arrêt : c'est un fil gelé, et le témoin le nomme avec la durée de son
opération et le graphe d'attente. Ce délai est bien au-delà des 30 s de `LUCIVY_DICT_WAIT_MS`. Un fil qui finit
seulement en retard est dit « slow, not frozen ».

Une porte `stress::after_a_search`, éteinte sauf si `FAILPOINTS` l'arme, fait paniquer un chercheur après sa cinquième
recherche :

- **avec l'ancienne garde**, on a « did not end within 30 s of the stop », puis `SIGABRT`, sans le message de la
  panique ;
- **avec la nouvelle**, on a « a thread panicked: searcher 1 panicked: a searcher falls after its fifth search », sans
  `abort`.

C'est vu sur les trois lignes. Sans porte, le témoin passe sur 60 s, avant comme après la correction : en 60 s, la
course ne sort pas.

## Les autres passes (24 décembre 2026)

Sur les trois lignes :

- suite `test_failpoints` entière : verte ;
- `lucivy-core` entier, sans son banc de vitesse : aucun échec hors des 11 tests à corpus. Ceux-là sont
  **sautés**, pas verts : rejoués avec `LUCIVY_CORPUS_ABSENT_OK=1` comme en CI, ils disent « skipped, nothing is
  checked » (corpus absents de la machine de la passe) ;
- clippy `+1.100.0`, les deux commandes de `ci.yml` : vert ;
- les cinq liaisons (`lucivy_fts/rust`, `bindings/cpp`, `python`, `nodejs`, `emscripten`), vérifiées une par une
  (`cargo check --lib`) : vert.

`cargo check --workspace --all-targets` tombe sur douze benches, déjà à la base : voir le ticket
`2026-12-24-douze-benches-ne-compilent-plus`.

## La préparation et l'exécution dans deux vues : une perte de résultats

*Ajouté le 25 décembre 2026, après une relecture du code. Le défaut a d'abord été lu, puis joué par le témoin plus bas.*

Une recherche se prépare, puis elle s'exécute. La préparation fait le prescan, les statistiques et le poids (`Weight`).
Le poids garde un cache du prescan, **rangé par segment** (`segment_id`). Les deux étapes ne lisent pas la même vue :

1. `build_search_dag_with_query` (`lucivy_core/src/search_dag.rs`, vers la ligne 728) prend `shard.reader.searcher()`
   pour bâtir un nœud de prescan par segment (segments v2). Il le prend **avant** les nœuds `drain` et `flush` du
   graphe, et `flush` commite.
2. `BuildWeightNode::execute` (même fichier, vers les lignes 370, 389 et 460) reprend trois vues : une pour les
   statistiques (`AggregatedBm25StatsOwned`), une par shard pour les segments v3 à préparer
   (`Query::prescan_segments`), et une du shard 0 pour `EnableScoring`.
3. `execute_weight_on_shard` (`lucivy_core/src/sharded_handle.rs`, vers la ligne 766), dans l'acteur du shard, reprend
   `handle.reader.searcher()` pour exécuter le poids sur ses segments.
4. Pour chaque segment, `SfxWeight::scorer` (`src/query/phrase_query/sfx_scoring.rs`, lignes 158 à 175) cherche le
   segment dans son cache. S'il n'y est pas, il rend `EmptyScorer` avec le commentaire « prescan should have populated
   this. Return empty. ». `SuffixContainsWeight::scorer` (`src/query/phrase_query/suffix_contains_query.rs`, vers les
   lignes 604 à 609) fait de même pour un segment v3.

Une fusion qui recharge le lecteur entre 2 et 3 remplace des segments préparés par un segment neuf, que le cache ne
connaît pas. **Tous les documents de ce segment manquent, et rien ne le dit.** Si tout a fusionné en un seul segment,
la recherche rend zéro résultat. Un commit entre les deux ajoute un segment non préparé : ses documents manquent aussi,
mais ils sont arrivés pendant la recherche, ce qui est moins grave. Une fusion, au contraire, retire des documents que
l'index tenait déjà avant la recherche.

Ce chemin a aussi deux variantes :

- **La recherche par lots** (`search_once`, quand l'index ne tient pas en mémoire) prépare chaque lot avec un
  `searcher()` repris (vers la ligne 2431), puis exécute chaque lot dans un graphe qui reprend ses vues.
- **`export_stats`** (vers les lignes 2783 et 2792) prend une vue pour les statistiques et une autre pour le prescan.

La passe de réparation des surlignages relance aussi une recherche avec ses propres vues. Si une fusion passe entre
les deux passes, les surlignages sont rangés sous des segments que les résultats de la première passe ne citent pas.

**Le témoin.** Une porte de faute, `ShardedHandle::between_preparing_and_running_a_search`, s'ouvre à la fin de
`BuildWeightNode`, après la compilation du poids et avant l'exécution sur les shards. Le témoin
`a_search_is_run_in_the_view_it_was_prepared_in_when_a_merge_reloads_the_reader_at_the_door`
(`lucivy_core/tests/test_failpoints.rs`) y fait, une fois, une fusion de tous les segments en un seul (`compact`, sur un
fil à lui, comme un écrivain). L'ordre est forcé, sans sommeil ni chance. Il prend les deux index du témoin d'avant
(deux segments, ou un segment renuméroté par la purge d'un effacement). Aujourd'hui, on attend moins de résultats, ou
zéro, sans erreur. Après la correction, on attend tous les documents. Le contraire,
`a_search_finds_every_document_when_nothing_happens_between_its_preparation_and_its_run`, passe la même porte sans
rien y faire, et la recherche doit trouver tous les documents : le premier témoin ne peut donc pas être rouge par
hasard.

**Le témoin de charge.** `searches_and_commits_together_for_a_minute_lose_no_word_and_never_freeze` jetait ce que
rendaient ses recherches. Il exige maintenant que chaque recherche trouve son mot, qui a été commité avant le début de
la recherche. Il compte les mots manquants, les erreurs et les paniques. Il est déplacé dans un fichier à lui,
`lucivy_core/tests/test_searches_and_commits_together.rs`, qui n'utilise rien de propre à la 4.6.8 : le même fichier
se pose sur les lignes antérieures pour mesurer combien de fois le défaut sort.

**Ce qui est corrigé (25 décembre 2026)**, en deux commits qui tiennent chacun seul :

1. **La défense, provisoire** (`src/query/phrase_query/sfx_scoring.rs`, `SfxWeight::scorer`). Un poids préparé (son
   cache n'est pas vide) qui rencontre un segment v3 absent de son cache rend une erreur qui commence par « a segment
   not prepared by this search » et nomme le segment. Il ne rend plus `EmptyScorer` en silence. Un prescan v3 inscrit
   tout segment qui a un fichier de suffixes pour le champ, même sans résultat. Un segment v2 sans résultat n'est pas
   inscrit par son prescan (`PrescanShardNode`), et un poids bâti sans aucun prescan a un cache vide : ces deux cas
   gardent l'ancien comportement. Avec ce seul commit, le témoin de la porte passe de « moins de documents, sans
   erreur » à « une erreur nommée ». `SuffixContainsWeight` (le chemin v2) n'est pas touché.
2. **La réparation** : une seule vue par shard, prise une fois au début de la recherche
   (`ShardedHandle::search_views`). Le tuyau est vidé et les shards non commités sont commités d'abord, comme le
   faisaient les nœuds `drain` et `flush` du graphe, qui ne trouvent plus rien à faire ensuite. Ces vues sont portées
   par `DagOpts::views`. Les nœuds de prescan, `BuildWeightNode` (statistiques, prescan v3, `EnableScoring`), la
   recherche par lots et l'exécution sur chaque shard les lisent (`ShardMsg::Search` porte la vue du shard, et
   `execute_weight_on_shard` l'utilise). La passe de réparation des surlignages réutilise les vues de la première
   passe, et les résultats les gardent, comme avant. Dans `export_stats`, les statistiques et le prescan lisent une
   même vue.

Aucune API publique ne change : `DagOpts`, `ShardMsg`, `BuildWeightNode`, `SearchShardNode` et
`execute_weight_on_shard` sont internes au crate. Ce qui se voit : une recherche qui perdait des documents en silence
les trouve maintenant. La défense ne doit plus se déclencher avec la réparation, mais si elle se déclenche, une
recherche rend une erreur là où elle rendait moins de résultats.

## Ce qui reste à décider

- Une adresse sans vue (résultat construit par un appelant, ou décodé d'octets) se résout encore dans la vue du
  moment : faut-il l'interdire (erreur) plutôt que garder l'ancien comportement ?
- La préparation et l'exécution d'une recherche dans une seule vue : voir la section ci-dessus.
