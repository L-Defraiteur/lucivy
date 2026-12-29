# `search_views` tait l'échec du commit qu'il fait

**Ouvert le 28 décembre 2026**, sur une relecture de la 4.6.9 (la vue unique d'une recherche). Non bloquant pour la 4.6.9.

## Ce qui se passe

Une recherche prend ses vues une fois, à son départ (`ShardedHandle::search_views`) : elle vide le pipeline, puis commite
chaque shard qui a des écritures non commitées, pour que ses vues tiennent tout document ajouté avant elle. Le résultat de
ce commit est jeté (`let _ = self.shard_pool.worker(i).request(…)`). Si ce commit échoue, la recherche prend la vue d'avant,
sans les documents tout juste ajoutés, et ne le dit pas. Le nœud `flush` du DAG de recherche, qui refait ce commit plus
loin, jette sa réponse de la même façon.

## Où est la cause

`lucivy_core/src/sharded_handle.rs`, `search_views`, et `lucivy_core/src/search_dag.rs`, `FlushNode` : `let _ =` sur la
réponse de `ShardMsg::Commit`.

## Comment le voir

Une porte qui fait échouer le premier commit d'un shard (une fois), un document ajouté, puis une recherche de son mot :
aujourd'hui, la recherche répond sans erreur et ne trouve pas le document.

## Ce qu'on propose

Propager l'erreur du commit, aux deux endroits : la recherche échoue en disant quel shard n'a pas pu commiter. Témoin :
celui ci-dessus, rouge avant (aucune erreur, document absent), vert après (une erreur qui nomme le shard). En cours sur la
branche `fix/a-search-says-the-commit-it-could-not-make`, pour la 4.7.4.

## Pourquoi ce n'est pas encore réparé (29 décembre 2026)

Une première réparation (propager l'erreur aux deux endroits) a été retirée de la 4.7.4 avant sa sortie : la CI l'a fait
tomber sur `blob_store_save_failure_surfaces_in_commit_without_hanging` (liaison C++). Après un commit refusé par une panne
du stockage, le morceau garde ses écritures « en attente » ; chaque recherche refaisait alors le commit, qui échouait tant
que la panne durait, et **l'index ne répondait plus en lecture pendant une panne d'écriture**. La réparation doit distinguer :
une recherche ne doit pas échouer pour un commit qui ne peut rien lui apporter (rien de neuf depuis le commit refusé), et
doit dire, sans échouer, qu'elle a lu sans des écritures qu'elle n'a pas pu rendre visibles (un avertissement de la
recherche, plutôt qu'une erreur).
