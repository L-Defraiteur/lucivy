# Un pli raté ne reprend qu'au prochain commit qui apporte des textes

**Ouvert le 27 décembre 2026**, sur la relecture de la réparation de l'attente du pli (branche
`fix/a-wait-for-the-dictionary-fold-keeps-no-scheduler-thread-4.6`). Non bloquant pour cette réparation.

## Ce qui se passe

Le pli du dictionnaire d'un index (`sfx_version` 4) qui échoue (`fold_once` rend une erreur) ou panique laisse ses
paires en attente dans `meta.json` : rien n'est perdu, les recherches lisent les paires. Mais rien ne le relance tant
qu'un commit n'apporte pas de **nouveaux textes**. Un index qui ne reçoit plus que des suppressions, ou plus rien,
garde ses paires en attente pour toujours, et ses recherches marchent sur les paires au lieu des générations.

## Où est la cause

`src/indexer/dictionary_commit.rs`, `fold_new_texts` : la fonction sort sur « nothing new »
(`if new_pending.is_empty() { … return Ok(()); }`) avant tout pli, même quand `meta.json` nomme encore des paires en
attente (`pending_segments` non vide).

## Comment le voir

Un index à dictionnaire, un commit avec un document dont le pli échoue (porte `fold_once::start`, `1*return`), puis un
commit qui ne fait que supprimer ce document. Attendu : les paires du premier commit repliées. Aujourd'hui :
`pending_segments` en garde une.

## Ce qu'on propose

Lancer le pli dès que `pending_segments` n'est pas vide, que le commit apporte des textes ou non. Témoin : celui
ci-dessus, rouge avant, vert après.

## Ce qui reste à décider

Si un pli qui échoue à chaque fois doit être relancé à chaque commit (coût), ou après un délai.
