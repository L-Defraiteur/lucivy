# Le numéro de génération d'une vue repart de zéro à chaque ouverture

*Ouvert le 25 décembre 2026, à la lecture du code, pendant la correction « une recherche se prépare et s'exécute dans
une seule vue ». Lu, pas joué.*

**État** : ouvert, non corrigé.

## Le défaut

`ShardedHandle::fetch_docs` lit en parallèle, à partir de `PARALLEL_FETCH_MIN_HITS` résultats (64). Il range alors les
résultats par groupe `(shard, génération de la vue, numéro de segment)`, et chaque groupe lit **tous** ses documents
dans la vue de son premier résultat (`views[idx[0]]`).

La génération est `Searcher::generation().generation_id()`. Elle vient d'un compteur propre à chaque `IndexReader`
(`searcher_generation_counter`, `src/reader/mod.rs`), qui part de 0 à la création du lecteur. Une poignée neuve,
après une fermeture et une réouverture, ou une autre poignée du même index, renumérote donc ses vues à partir de 0.

Si un appelant passe à un même `fetch_docs` des résultats de deux poignées, par exemple des résultats gardés d'une
poignée fermée, mêlés à ceux d'une poignée neuve, deux vues différentes peuvent porter le même numéro. Leurs résultats
d'un même shard et d'un même numéro de segment tombent alors dans le même groupe, et ils sont lus dans une seule vue.
Selon le cas :

- une erreur « result read outside the view it was found in », si l'adresse sort de la vue ;
- ou, pire, **le document d'un autre, sans erreur**, si l'adresse tombe dans la vue.

Sous 64 résultats, chaque résultat est lu dans sa propre vue, et le défaut ne se montre pas.

## Ce qui est sûr aujourd'hui

Une poignée seule, dont les résultats viennent de ses propres recherches, numérote ses vues sans doublon : un compteur
par lecteur, et un lecteur par shard pour la vie de la poignée. Le défaut demande que des résultats de deux lecteurs
différents soient mêlés dans un même appel.

## Ce qui est proposé

Ranger les groupes par **identité de la vue**, et non par son numéro. Deux pistes :

- l'adresse de l'`Arc` interne du `Searcher`, s'il en expose une. Deux résultats d'une même vue partagent le même
  `Arc` (c'est déjà le cas des résultats d'un shard dans une même recherche) ;
- ou une génération unique au processus : un compteur global, et non par lecteur.

## Le témoin à écrire

Deux poignées du même index, ou une poignée fermée puis rouverte. Chacune fait une recherche qui rend au moins 64
résultats. On s'arrange pour que les deux vues aient le même numéro, puis on passe les deux listes mêlées à un seul
`fetch_docs`. Attendu : chaque résultat lu dans sa vue, les bons textes. Les textes du témoin sont inventés.
