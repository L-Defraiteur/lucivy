# Le second essai d'`Index::open` se fait hors de `META_LOCK`

*Ouvert le 24 décembre 2026, à la relecture des corrections du dictionnaire de shard. Non bloquant.*

**État** : ouvert, non corrigé à dessein.

## Ce qui se passe

`Index::open` lit `meta.json`, puis ouvre le dictionnaire qu'il nomme, hors de `META_LOCK`. S'il manque une pièce,
il relit `meta.json` une fois et réessaie, toujours hors du verrou. Si la pièce manque encore, il rend une erreur qui
la nomme.

**Rien ne se perd en silence.** Dans le pire des cas, un écrivain d'un autre processus consomme et efface une pièce
entre les deux lectures, deux fois de suite, et l'ouverture échoue en nommant la pièce. L'appelant peut alors
rouvrir.

## Pourquoi ne pas prendre le verrou

`META_LOCK` est un verrou bloquant. Si `Index::open` est appelé depuis un fil du planificateur, il peut y attendre un
lecteur qui tient le verrou, alors que ce lecteur attend lui-même ses tâches sur ces mêmes fils. C'est le gel de la
4.6.1 (voir le commentaire de `ManagedDirectory::garbage_collect`). Un essai non bloquant ne servirait à rien ici :
pris, il ne pourrait que se remettre à plus tard, ce que fait déjà la relecture.

## Ce qu'il faudrait, si un cas réel le demande

Un troisième essai, avec une courte attente entre les essais, avant l'erreur. Pas de verrou bloquant.
