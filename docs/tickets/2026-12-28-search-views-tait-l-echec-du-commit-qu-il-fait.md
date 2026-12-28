# `search_views` tait l'échec du commit qu'il fait

**Ouvert le 28 décembre 2026**, sur une relecture de la 4.6.9 (la vue unique d'une recherche). Non bloquant pour la 4.6.9.

## Ce qui se passe

Une recherche prend ses vues une fois, à son départ (`ShardedHandle::search_views`) : elle vide le pipeline, puis commite
chaque shard qui a des écritures non commitées, pour que ses vues tiennent tout document ajouté avant elle. Le résultat de
ce commit est jeté (`let _ = self.shard_pool.worker(i).request(…)`). Si ce commit échoue, la recherche prend la vue d'avant,
sans les documents tout juste ajoutés, et ne le dit pas ; si le nœud `flush` du DAG de recherche, plus loin, réussit ce même
commit, les documents existent bien, mais cette recherche-là ne les a pas vus, et rien ne l'a signalé.

## Où est la cause

`lucivy_core/src/sharded_handle.rs`, `search_views` : `let _ =` sur la réponse de `ShardMsg::Commit`.

## Comment le voir

Une porte qui fait échouer le premier commit d'un shard (une fois), un document ajouté, puis une recherche de son mot :
aujourd'hui, la recherche répond sans erreur et ne trouve pas le document.

## Ce qu'on propose

Propager l'erreur du commit : la recherche échoue en disant quel shard n'a pas pu commiter, comme le fait déjà le nœud
`flush`. Témoin : celui ci-dessus, rouge avant (aucune erreur, document absent), vert après (une erreur qui nomme le shard).
