# Un dictionnaire ouvert pendant un repli peut perdre des paires en silence

*Ouvert le 24 décembre 2026, sur une question venue d'un hôte : des lecteurs en lecture seule, dans un autre
processus, lisent le plein texte pendant que l'écrivain valide et ramasse.*

**État** : **atteint, corrigé** sur `fix/dictionary-pairs-deleted-under-the-meta-lock`. Le vert de la branche entière
est à lire plus bas. La 4.6.7 et la 4.7.3 reprennent ces corrections. Restent ouverts les tickets voisins :
`2026-12-24-un-lecteur-d-un-autre-processus-pendant-un-retour-en-arriere.md` (D4a),
`2026-12-24-le-second-essai-d-index-open-hors-du-verrou.md`,
`2026-12-24-la-borne-de-l-attente-du-repli-vaut-par-shard.md`,
`2026-12-24-le-repli-synchrone-attend-sans-borne-sur-un-fil-de-l-ordonnanceur.md`,
`2026-12-24-fold-slot-appelle-persisted-sans-l-avoir-demande.md` et
`2026-12-24-l-arret-d-un-ouvrier-attend-dans-son-gestionnaire.md`. Celui de l'écrivain lâché pendant son repli est
fermé.

## Les fenêtres, et ce qui les a prouvées

1. **`Index::open` hors de `META_LOCK`** (témoin A). Le dictionnaire ouvert est amputé (11 identifiants sur 11 sans
   texte), mais `reader()` le rouvre avant la première recherche : aucune recherche n'en a souffert. Le témoin B (deux
   vrais processus, 3 111 ouvertures, 139 181 recherches) n'a perdu aucun mot.
2. **Des paires effacées sans `META_LOCK`.** `delete_consumed_pairs` effaçait les paires juste après `save_metas`,
   sans le verrou qu'un lecteur tient de sa lecture de `meta.json` jusqu'à l'ouverture du dictionnaire. Rouge à
   `d78565045` :
   ```
   reader held at the door; the meta lock is held
   while the reader holds the meta lock: meta.json names SfxDictionaryMeta { generations: [1], next_generation: 2, next_ids: {0: 23}, field_ids: [0], pending_segments: [], reprieve_generation: None }, the consumed pair is deleted
   dictionary of the reader: 11 of 11 minted ids without a text; its meta: Some(SfxDictionaryMeta { generations: [], next_generation: 1, next_ids: {0: 11}, field_ids: [0], pending_segments: ["19c2567334d643d0b9c76bfd42021cb7"], reprieve_generation: None })
   first search, no second reload: 0 document(s) found
   assertion `left == right` failed: the reader finds the word of the consumed pair, with no second reload
   ```
3. **Un rechargement de la même poignée entre l'échange d'un commit et sa meta.** `fold_new_texts` met en mémoire un
   dictionnaire qui nomme la paire Q, sans bouger `next_generation`. Un rechargement le rouvrait depuis l'ancienne
   meta, puis le commit écrivait une meta sans Q et effaçait Q. La perte est durable. Rouge à `549f75b` :
   ```
   same index, after the commit and a reload: 0 document(s) found; dictionary 0 of 12 minted ids without a text
   index reopened: 0 document(s) found; dictionary 11 of 23 minted ids without a text; meta Some(SfxDictionaryMeta { generations: [1], next_generation: 2, next_ids: {0: 23}, field_ids: [0], pending_segments: [], reprieve_generation: None })
   ```
   Chaque `ShardedHandle::search` passe aussi par là : `residency`, puis `searchable_segment_metas`, puis
   `Index::load_metas`.

## Les corrections

- **La règle de l'écrivain** (`refresh_sfx_dictionary`, seul point de passage de tous les rechargements) : seul un
  écrivain peut être en avance sur le disque.
  - Quand un `WriterMark` vit, un rechargement ne touche jamais au dictionnaire.
  - Sans écrivain, c'est toujours celui du disque, ouvert à neuf.
  - Le contrôle et la pose se font sous `lock_meta`.
  - La marque est posée avant que l'écrivain ouvre son dictionnaire.
- **`delete_consumed_pairs`** essaie `META_LOCK` sans attendre. S'il est pris, il remet l'effacement au prochain
  appel.
- **Une pièce que la meta nomme et que le disque n'a pas** n'est plus sautée en silence. La meta est relue une fois,
  puis l'erreur nomme la pièce (`missing_parts`). Seul « le fichier n'existe pas » se saute. Toute autre erreur de
  lecture arrête le repli, la compaction ou le commit, et la paire reste en attente.
- **Un écrivain neuf** attend l'ancien repli, puis rouvre le dictionnaire à neuf.
- **Un rollback** arrête d'abord l'acteur, puis attend le repli. Après un commit refusé, aucune meta n'est écrite hors
  d'un commit (repli, fusion, compaction) tant qu'un commit n'a pas réussi.
- **Un numéro de génération** n'est jamais réécrit dans un même processus, et `MmapDirectory::delete` retire la
  projection du cache.
- **Un retour en arrière** (`set_shard_meta`) écrit et recharge sous `META_LOCK`.
- **La forme des index ne change pas** : aucun changement dans `index_meta.rs`, `lib.rs`
  (`INDEX_FORMAT_VERSION`), `footer.rs` ni `segment_component.rs`.

## Les témoins rouges de la relecture, à `965eda4`, avant leurs corrections

```
the handle without a writer holds SfxDictionaryMeta { generations: [1, 2, 3], next_generation: 4, next_ids: {0: 28}, ... } — meta.json went back to { generations: [1], next_generation: 2, next_ids: {0: 10} }
its pair unreadable ...: the pair is out of meta.json and no longer on disk
Error: ... save_metas: meta.json about to name segment 632a254c... whose .gmap cites 1 id(s) of field 0 that no part of the live dictionary ... holds a text for: their words would be lost
ids with two texts: 9 [(6, "sorrelwi", "quillber"), ...]; found [1, 1, 0]
after the rollback: meta.json has 2 segment(s), 1 before; the rolled back word: 1 found after a reopen
after the revert: meta.json names { generations: [1], next_generation: 2, ... }; the shard holds { generations: [1, 2], next_generation: 3, ... }
```

## Le vert

Chaque passe compile d'abord toutes ses étapes, puis les joue une à une. Chaque étape a une borne, au-delà de
laquelle les piles des processus sont prises. Le banc de vitesse `bench_rag3db_contains` est laissé hors de la passe.

- **Branche principale, à `dce0355`** (journal `24-12-2026-passe-unique-3.log`) : 106 séries, 4 862 tests passés,
  0 tombé, toutes les étapes à 0. La minute où recherches et commits se mêlent a écrit 11 985 mots, sans perte ni
  gel.
- **4.6.7, à `3c5f923`** (pid 350592, journal `24-12-2026-passe-4.6.7.log`, étapes dans
  `24-12-2026-passe-4.6.7.etapes/`) : tout compile, et toutes les étapes sortent à 0.
  - failpoints (ld-lucivy) : 36 passés.
  - lucivy-core failpoints : 12 passés.
  - Deux processus réels : 2 passés. Sur 190 ouvertures et 8 571 mots cherchés, aucun n'est perdu, ni à la
    première recherche ni après un rechargement.
  - ld-lucivy : `all` 1 584 passés en 11 séries ; `default` 1 483 passés ; `minimal` 1 449 passés.
  - lucivy-core : 293 passés en 88 séries.
  - Témoin de charge : 2 233 commits et 7 045 recherches en 60 s, 11 165 mots écrits, 0 introuvable après
    réouverture, 0 identifiant cité sans texte.
- **Les témoins resserrés, à `aa7537a`** (journal `24-12-2026-h.log`) :
  - failpoints : 32 passés ;
  - les deux recherches pendant un commit tenu : 2 passés ;
  - témoin de charge : 2 577 commits et 8 084 recherches, 0 identifiant cité sans texte.

  Sous la règle du seuil, jouée sur une variante non commitée, le témoin de l'ouvrier qui frappe pendant le commit
  est rouge : le commit passe, puis on trouve 0 document et 9 identifiants cités sans texte.
