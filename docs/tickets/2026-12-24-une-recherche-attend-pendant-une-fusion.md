# Une recherche lancée pendant une maintenance attend jusqu'à vingt secondes

*Ouvert le 24 décembre 2026, en mesurant la 4.6.5 (`6f727c5`) à luciepc. À traiter après la 4.6.7.*

**État** : ouvert, cause non cherchée.

## Ce qui se passe

Pendant un `ShardedHandle::maintain` (purge puis compaction), une recherche `contains` lancée sur la même poignée
rend d'habitude en 0,3 à 0,5 s, mais certaines attendent **jusqu'à 24 s**. Au repos, la même recherche prend 0,6 s.
Aucun verrou de l'appelant n'est en jeu : c'est lucivy seule, une recherche toutes les 100 ms dans un second fil.

| Maintenance | Durée totale | Purge | Compaction | Recherches | Médiane | Pire |
|---|---|---|---|---|---|---|
| 1 (9 201 purgés sur 92 010) | 42 449 ms | 2 298 ms | 39 614 ms (4 tours de fusion) | 44 | 326 ms | **24 440 ms** |
| 2 (8 281 sur 82 809) | 32 988 ms | 1 464 ms | 30 992 ms (4 tours) | 27 | 538 ms | **19 250 ms** |
| 3 (7 453 sur 74 528) | 29 909 ms | 1 448 ms | 28 007 ms (4 tours) | 29 | 463 ms | 4 600 ms |

Une recherche qui tombe sur un moment de la compaction attend donc une bonne part de celle-ci, alors que les autres
passent. On ne sait pas encore lequel : remplacement des lecteurs à la fin d'un tour de fusion, attente d'un pliage du
dictionnaire partagé (`wait_dictionary_folds`), ou attente d'un acteur d'éclat occupé par la fusion.

## Comment le reproduire

Le banc est dans `lucivy_core/examples/banc_commit_fusion/` (README à côté) :

```bash
cargo run --release -p lucivy-core --example banc_commit_fusion -- /tmp/banc-neuf 70000 0
```

L'index est **inventé** : 70 000 documents de 40 à 440 mots faits de syllabes tirées au hasard (graine fixe), dans la
forme d'un index de code (4 éclats, `sfx_version` 4, sans positions, champs texte `content`/`docstring`/`name`,
chaînes `_org`/`_project`), bâti par lots de 2 000 avec un commit par lot, puis 22 010 documents ajoutés par des
commits de 1, 200 et 2 000. Chaque maintenance purge un document vivant sur dix, avec `compact: true`. Ce corpus
sans redites pèse 1,55 Go pour 70 000 documents, soit environ deux fois et demie un vrai index de code de même taille :
les durées absolues sont plutôt des bornes hautes, mais l'écart entre médiane et pire est l'objet du ticket.

## Les autres chiffres du même banc (même jour, même machine)

- **Commit**, dix fois chacun : 1 document ajouté, médiane 477 ms, pire 774 ms (brut : 766 499 349 335 409 472 483 488
  431 774) ; 200 documents, médiane 1 977 ms, pire 5 951 ms (1851 2102 2600 1802 1634 2555 2479 1636 5951 1455) ;
  2 000 documents, médiane 5 196 ms, pire 6 387 ms (6322 4965 5712 6387 3684 4978 3410 5414 3995 5765).
- **Rebâti entier**, 70 000 documents par lots de 2 000 dans un dossier neuf, trois fois : 160,7 s, 156,7 s, 163,3 s
  (commit de lot médian 4,1 à 4,5 s, pire 17,1 s). Un relevé antérieur sur un vrai index de code donnait 16 s pour
  68 758 documents : l'écart n'est pas expliqué, la taille du corpus inventé en est sans doute une part.
- La machine faisait tourner d'autres passes en même temps (verrou de poste partagé) : les pires valeurs peuvent en
  porter une part. Un rejeu sur machine calme dira laquelle.

## Ce qu'on propose

1. Rejouer le banc sur machine calme, avec une trace du fil de recherche (`perf` ou des horodatages autour de
   `search_internal`) pour voir où il attend.
2. Si c'est le remplacement des lecteurs ou un acteur d'éclat occupé, laisser la recherche lire la génération
   précédente pendant la fusion plutôt que d'attendre.

## Ce qui reste à décider

Si une recherche peut attendre une fusion, ou si elle doit toujours lire la génération précédente, quel qu'en soit le coût.
