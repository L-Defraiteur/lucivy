# Deux rechargements concurrents peuvent ranger l'ancienne vue après la neuve

*Ouvert le 25 décembre 2026, à la relecture de la correction « une recherche se prépare et s'exécute dans une seule
vue ». Lu, pas joué : rien ne prouve encore que le cas arrive.*

**État** : ouvert, non corrigé, non prouvé.

## Le défaut

`IndexReader::reload` (`src/reader/mod.rs`, la fonction `reload` du lecteur interne, vers la ligne 292) fait deux
choses l'une après l'autre :

1. `create_searcher` ouvre les segments du moment. Seule cette ouverture est sous le `META_LOCK`
   (`open_segment_readers`, vers la ligne 194) : il empêche le ramasse-miettes d'effacer des fichiers pendant qu'on
   les ouvre ;
2. `self.searcher.store(searcher)` range la vue neuve. Ce rangement se fait **hors du verrou**.

Deux rechargements concurrents peuvent donc se croiser :

- A ouvre les segments (vue ancienne), puis rend le verrou ;
- un commit publie un segment neuf ;
- B ouvre les segments (vue neuve, avec le segment du commit), puis range sa vue ;
- A range sa vue, **ancienne, par-dessus la neuve**.

Le lecteur sert alors une vue sans le dernier commit. Un mot déjà commité devient invisible aux recherches suivantes,
jusqu'au prochain rechargement.

Les deux rechargements qui peuvent se croiser aujourd'hui :

- celui du commit (le shard recharge son lecteur après avoir commité) ;
- celui d'une recherche, par `try_wait_dictionary_fold` (`lucivy_core/src/handle.rs`, vers la ligne 614, branche
  `Ok(true) => { let _ = self.reader.reload(); }`), appelé par `ShardedHandle::try_wait_dictionary_folds` au début
  d'une recherche, quand le pliage du dictionnaire vient de finir.

## Ce que ça touche

Le témoin de charge `test_searches_and_commits_together` exige que chaque recherche trouve son mot, commité avant
qu'elle commence. S'il compte des manquants après la correction de la vue unique, une partie peut venir d'ici, et non
d'un défaut de la recherche elle-même.

## L'essai qui le prouverait ou l'écarterait

Pas écrit. Ce qu'il ferait :

- **une porte de test** entre l'ouverture et le rangement, dans `reload` : après `create_searcher`, avant
  `self.searcher.store` (une porte `failpoints`, comme celles de `ShardedHandle`). Sans porte, le croisement dépend
  du hasard de l'ordonnanceur, et un essai vert ne prouverait rien ;
- **le premier rechargement** : celui d'une recherche, par `try_wait_dictionary_fold`. À la porte, il s'arrête une
  fois, sa vue ancienne déjà ouverte ;
- **pendant ce temps, le second** : un commit d'un document au mot neuf, qui recharge le lecteur et passe la porte
  sans s'arrêter ; on attend la fin du commit ;
- puis on libère le premier, qui range sa vue.

Ce qu'on mesurerait, après les deux rechargements :

- les identifiants de segments de `reader.searcher()` : contiennent-ils le segment du commit ?
- une recherche du mot neuf, sans autre commit ni rechargement entre : le trouve-t-elle ?
- la génération de la vue servie, comparée à celles des deux vues ouvertes (`Searcher::generation()`).

Attendu si le défaut est réel : la vue servie est celle du premier rechargement, sans le segment du commit, et le mot
neuf n'est pas trouvé. Le contraire, sans rien à la porte, doit trouver le mot : sinon l'essai ne prouve rien.

Pour écarter le défaut en charge, on compterait aussi, dans `test_searches_and_commits_together`, les manquants dont
le mot est absent de la vue servie au moment de la recherche, et non seulement des résultats.

## Ce qui est proposé, si l'essai le prouve

Ranger une vue seulement si elle n'est pas plus ancienne que celle qui est rangée : comparer les générations, ou les
opstamps des métadonnées ouvertes, sous un même verrou court qui couvre ouverture et rangement, ou par un
`compare_and_swap` sur l'`ArcSwap` qui garde la plus récente.
