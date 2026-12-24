# Un dictionnaire ouvert pendant un repli peut perdre des paires en silence

*Ouvert le 24 décembre 2026 par la session lucivy. La question venait de cœur c++ : dans rag3db, des lecteurs en
lecture seule d'un autre processus lisent le plein texte pendant que l'écrivain valide et ramasse.*

**État** : **ouvert, non atteint par les témoins**. Les deux témoins de la branche
`test/dictionary-opened-outside-the-meta-lock` (`e08426d`) sont verts. Ce ticket garde deux fenêtres que la lecture
du code montre et qu'aucun témoin n'a fait mordre sur une recherche.

## Ce que les témoins ont montré

- **Témoin A** (`tests/failpoints/mod.rs`, point d'arrêt `Index::open#before_dictionary`). `Index::open` lit
  `meta.json` puis ouvre le dictionnaire **sans `META_LOCK`**. Un repli qui tombe entre les deux laisse un
  dictionnaire **sans aucune pièce** : 11 identifiants sur 11 sans texte, et aucune erreur. Le terme est quand même
  trouvé, car `reader()` passe par `open_segment_readers` : il prend `META_LOCK`, relit `meta.json`, et
  `refresh_sfx_dictionary` rouvre le dictionnaire, puisque `same_parts` compare avec la meta **sur disque**, qui a
  changé.
- **Témoin B** (`tests/dictionary_open_across_processes.rs`, deux vrais processus, 400 commits avec repli, compaction
  et ramassage). Sur 3 111 ouvertures et 139 181 recherches, aucun mot n'est perdu, ni à la première recherche ni
  après `reload()`.

## Les deux fenêtres qui restent

1. **Un dictionnaire amputé, en silence, entre `Index::open` et le premier lecteur.** Seul un appelant qui lit
   `index.sfx_dictionary()` sans lecteur le voit. `SfxDictionary::open_with` (`src/suffix_fst/dictionary.rs`, vers
   les lignes 715-725) **saute** une pièce introuvable : `continue`, avec un `eprintln` en mode verbeux seulement.
2. **Des paires effacées sans `META_LOCK`.** `delete_consumed_pairs` (`src/indexer/dictionary_commit.rs:438`) efface
   les paires consommées juste après `save_metas`, **sans le verrou**. Le ramassage (`garbage_collect`) est le seul à
   le prendre, et encore en mode non bloquant. Un rechargement peut donc lire, sous le verrou, la meta d'avant, qui
   nomme encore la paire, puis ne plus trouver ses fichiers. Son dictionnaire perd alors ces mots **sans erreur**,
   jusqu'au rechargement suivant. Avec `ReloadPolicy::Manual` (les poignées de lucivy-core), ce rechargement peut ne
   jamais venir pour un lecteur qui garde sa vue, comme `readOnlyKeepsItsSnapshot` dans rag3db.
   **Non prouvé** : aucun témoin ne vise cette fenêtre, et le témoin B ne l'a pas fait mordre.

## Ce qu'il faudrait

- **Un témoin rouge de la fenêtre 2** : un point d'arrêt dans `open_segment_readers`, entre `load_metas` et
  l'ouverture du dictionnaire. L'écrivain y replie, valide et efface les paires. On vérifie ensuite que le lecteur,
  **sans second rechargement**, trouve le mot d'une paire consommée.
- **Si le témoin mord**, deux corrections possibles :
  - une pièce **nommée par la meta et introuvable** n'est plus sautée : l'ouverture relit `meta.json` et réessaie
    une fois, puis échoue avec une erreur qui nomme la pièce ;
  - ou bien `delete_consumed_pairs` tente `META_LOCK` **sans attendre**, comme `garbage_collect`, et remet
    l'effacement au commit suivant si le verrou est pris. **Jamais un verrou bloquant** : la 4.6.1 a gelé six heures
    la CI pour un ramassage bloqué derrière un lecteur (voir le commentaire de `ManagedDirectory::garbage_collect`).
- **La fenêtre 1** se ferme avec la première correction.
