# Un lecteur d'un autre processus pendant un retour en arrière (D4a)

*Ouvert le 24 décembre 2026, à la relecture des corrections du dictionnaire de shard
(`fix/dictionary-pairs-deleted-under-the-meta-lock`). Prévu après la 4.6.7.*

**État** : ouvert. La 4.6.7 et la 4.7.3 ne le corrigent pas. Leurs corrections couvrent le même processus seulement.

## Le défaut

`revert_to` remet `meta.json` à une génération gardée. Le `next_generation` et les `next_ids` du dictionnaire
reculent alors avec elle.

- **Dans le même processus**, rien ne se perd. Une poignée sans écrivain prend toujours le dictionnaire du disque
  (`refresh_sfx_dictionary`). Le retour écrit et recharge sous `META_LOCK` (`set_shard_meta`). Un numéro de
  génération n'est jamais écrit deux fois dans un processus (`DictionaryFold::first_free_generation`), et
  `MmapDirectory::delete` retire du cache la projection d'un fichier effacé.
- **Dans un autre processus**, deux choses restent ouvertes :
  - un lecteur qui ne recharge pas garde son dictionnaire d'avant. Les identifiants que le retour libère sont redonnés
    ensuite à d'autres mots, et ce lecteur rend alors de mauvais documents, sans erreur ;
  - le cache de projections de cet autre processus n'est pas vidé : un fichier de génération réécrit sous le même nom
    peut y être lu dans ses anciens octets.

## Ce qu'il faut tenir d'ici là

**Aucun autre processus ne doit lire un index pendant un `revert_to`.** Un hôte qui ouvre toujours un écrivain tient
cette règle sans rien faire de plus. Les lignes qui le montrent, dans ce dépôt :

- `LucivyHandle::open` (`lucivy_core/src/handle.rs`, vers les lignes 250 à 280) crée toujours un écrivain, sauf avec
  `lazy_writer`. Dans ce cas, l'écrivain naît à la première écriture.
- L'écrivain prend `INDEX_WRITER_LOCK`, un verrou du système (`flock` dans `MmapDirectory::acquire_lock`). Un second
  processus qui ouvrirait le même index avec un écrivain échoue donc, au lieu de lire pendant le retour.
- Les seules entrées en lecture seule sont `LucivyHandle::open_read_only` (`lucivy_core/src/handle.rs:374`) et
  `ShardedHandle::open_read_only_at` (`lucivy_core/src/tagged.rs:499`). Un hôte qui ne les appelle pas n'a pas de
  lecteur dans un autre processus.

## La réparation

Ne jamais redonner un numéro de génération ni un identifiant déjà servi, d'un processus à l'autre aussi. Il faut pour
cela un plancher écrit sur le disque, que le retour garde : le plus haut `next_generation` et les plus hauts
`next_ids` jamais écrits. Vider le cache ne suffit pas, puisque celui d'un autre processus est hors d'atteinte.

Le plancher change la forme de l'index (un champ de `meta.json`, ou un fichier à part que le ramassage garde). C'est
pour cela qu'il n'entre pas dans une version de maintenance.
