# Un commit refusé laisse un fichier de suppressions en travers du suivant

*Ouvert le 27 décembre 2026, sur un défaut vu chez un appelant.*

**État** : **fermé** le 27 décembre 2026.
- L'écriture d'un fichier de suppressions ôte d'abord un fichier du même nom qu'aucune meta ne nomme
  (`remove_orphan_delete_file`, dans `advance_deletes`).
- Un fichier qu'une meta nomme n'est jamais remplacé : l'écriture refuse, comme avant.

## Le défaut

Un commit refusé à `save_metas` a déjà passé sa préparation : le nœud `prepare` du DAG de commit appelle
`purge_deletes`, et `advance_deletes` écrit le fichier des suppressions de chaque segment touché,
`<segment>.<opstamp>.del`, où `<opstamp>` est celui du commit. Aucun `meta.json` ne le nomme, puisque le commit n'a pas
écrit le sien.

L'appelant revient ensuite au dernier commit : un `rollback`, ou, sur un index étiqueté, `discard_uncommitted` puis
`revert_to`. Le compteur d'opérations de l'écrivain revient à celui du dernier commit. La même mise à jour, rejouée,
reprend donc les mêmes opstamps, et son commit veut écrire le même `<segment>.<opstamp>.del`. L'écriture échoue :

```
purge_deletes: Failed to open file for write: FileAlreadyExists("<segment>.<opstamp>.del")
```

Et elle échoue à chaque commit suivant qui porte une suppression dans ce segment au même opstamp : l'index ne commite
plus de suppression dans ce segment. Le ramassage (`garbage_collect_files`) ne l'ôte pas : `list_files` garde vivant
tout fichier dont le nom commence par l'identifiant d'un segment encore dans l'inventaire.

Un `revert_to` vers une génération étiquetée plus ancienne y mène aussi, sans commit refusé : les metas des générations
au-dessus sont effacées, leurs fichiers de suppressions restent, et les opstamps reviennent en arrière.

## Comment le reproduire

Un index, un document commité ; une mise à jour de ce document (une suppression par sa clé, puis un ajout) ; la porte
`save_metas` refuse le commit une fois ; un `rollback` ; la même mise à jour rejouée, puis commitée. Le commit échoue
sur `FileAlreadyExists`.

Les témoins :
- `tests/failpoints/mod.rs` : `test_failpoints_an_update_replayed_after_a_refused_commit_commits_in_files`
  (`MmapDirectory`) et `…_in_ram` ;
- `lucivy_core/tests/test_failpoints.rs` : `an_update_replayed_after_a_refused_tagged_commit_commits_in_files` et
  `…_in_blobs` (`BlobShardStorage` sur `MemBlobStore`), par `discard_uncommitted` puis `revert_to` ;
- `src/indexer/index_writer.rs` : `a_delete_file_a_meta_names_is_never_removed_one_no_meta_names_is`, pour la règle
  « jamais un fichier qu'une meta nomme ».

## La réparation, et pourquoi celle-ci

Deux voies étaient possibles :
- (a) un commit refusé ôte les fichiers que sa préparation a écrits et qu'aucune meta ne nomme ;
- (b) l'écriture d'un `.del` remplace un fichier du même nom qu'aucune meta ne nomme, au lieu d'échouer.

La voie (b) est retenue :
- **Elle couvre toutes les causes**, là où (a) ne couvre que le commit refusé qui a encore la main. Un processus tué
  entre `prepare` et `save_metas` laisse le même fichier, et aucun nettoyage ne tourne. Le `revert_to` vers une
  génération plus ancienne en laisse un aussi. La fusion hors commit (`merge_entries_outside_commit`) passe par la même
  `advance_deletes`.
- **Elle se tient en un seul endroit**, juste avant l'écriture. (a) demande de suivre chaque fichier écrit par la
  préparation, à travers toutes les étapes qui peuvent échouer après elle (le repli du dictionnaire, la vérification
  des textes, `save_metas`), et de nettoyer sur chaque chemin d'échec.
- **Elle ne coûte rien d'ordinaire** : les metas ne sont lues que si le fichier existe déjà, ce qui n'arrive qu'après
  un tel refus.

« Nommé par une meta » se mesure comme le ramassage mesure les fichiers vivants : le `meta.json` vivant, et la meta de
chaque génération étiquetée gardée (`generations.json`) qui en a une. Une génération listée sans fichier de meta ne nomme
rien par elle-même : un `commit_tagged` liste sa génération avant son commit et n'écrit sa meta qu'après, et depuis 4.6
un shard sans changement dans une génération n'en a pas de meta (son plancher, lu à son tour, en tient lieu). La
première version de la correction comptait une telle génération comme nommant le fichier : la reprise d'un
`commit_tagged` refusé restait rouge en `lucivy_core`. Une meta qui existe et ne se lit pas compte comme nommant le
fichier : l'écriture refuse alors, comme avant. En mémoire, seule l'entrée qu'on avance pourrait nommer ce fichier ; son opstamp de
suppressions n'est pas celui-ci, sinon `advance_deletes` serait déjà sortie. Le gestionnaire de segments ne tient qu'une
entrée par segment.

## Ce qui reste

- Un `rollback` ne nettoie toujours pas le fichier orphelin : il reste sur le disque jusqu'à la suppression suivante au
  même opstamp dans ce segment, ou jusqu'à la fusion du segment. Le ramassage ne le voit pas, pour la raison dite plus
  haut. C'est peu de place, un bitset par segment ; on ne l'a pas traité.
- Sous Windows, ôter un fichier qu'un lecteur tient en mmap échoue. L'écriture refuse alors avec un message qui le
  dit, au lieu de `FileAlreadyExists`. Aucun lecteur n'ouvre un fichier qu'aucune meta ne nomme ; seule une fusion
  partie des entrées en mémoire du commit refusé le pourrait, et une fusion est refusée après un commit refusé.
