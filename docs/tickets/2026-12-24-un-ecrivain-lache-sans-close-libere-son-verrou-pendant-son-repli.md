# Un écrivain lâché sans `close` libère son verrou pendant que son repli écrit encore

*Ouvert le 24 décembre 2026, à la relecture des corrections du dictionnaire de shard.*

**État** : **fermé** le 24 décembre 2026.
- Le `Drop` d'`IndexWriter` attend la fin du repli dans la même borne que ses ouvriers (`IndexWriterOptions::drop_wait`,
  `DictionaryFold::wait_idle_for`).
- Au-delà de cette borne, il le dit dans le journal et rend le verrou.
- Dans un même processus, un numéro de génération déjà écrit n'est jamais repris (`first_free_generation`).

## Le défaut

Le `Drop` d'`IndexWriter` arrête l'acteur et les ouvriers, puis rend `INDEX_WRITER_LOCK`, **sans attendre le repli
du dictionnaire** qui tourne encore en tâche de fond. Ce repli continue d'écrire sa génération `dict-<g>.*`.

Un écrivain d'un autre processus peut prendre le verrou à ce moment-là. Il lit `meta.json`, dont le
`next_generation` vaut toujours `g`, puis écrit lui aussi la génération `g` : deux écrivains écrivent alors les mêmes
fichiers. Dans le même processus, `IndexWriter::new` attend le repli (`wait_idle`), et le numéro `g` n'est pas
repris (`first_free_generation`). D'un processus à l'autre, rien ne l'empêche.

## La réparation

Le `Drop` d'`IndexWriter` attend la fin du repli (`wait_idle`) avant de rendre le verrou, comme le fait déjà
`wait_merging_threads` (`wait_settled`). C'est une attente bornée par la durée d'un repli. Un témoin la montre : deux processus, le premier lâche son
écrivain pendant un repli tenu à `fold_once::before_swap`, le second prend le verrou et écrit. Aucun fichier de
génération ne doit être écrit deux fois.
