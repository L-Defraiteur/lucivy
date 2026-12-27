# Les nœuds `drain` et `flush` restent dans le DAG après `search_views`

*Ouvert le 25 décembre 2026, à la relecture de la correction « une recherche se prépare et s'exécute dans une seule
vue ». Lu, pas joué.*

**État** : ouvert, non corrigé.

## Le constat

`ShardedHandle::search_views` (`lucivy_core/src/sharded_handle.rs`) vide la file d'écriture et commite les shards qui
ont des documents en attente, puis prend une vue par shard. La recherche se prépare et s'exécute ensuite dans ces
vues.

Le DAG de recherche garde pourtant ses nœuds `drain` et `flush` (`lucivy_core/src/search_dag.rs`, la construction du
DAG, `dag.add_node("drain", …)` et `dag.add_node("flush", …)`). Le commentaire de `search_views` dit qu'ils « then find
nothing left ». **C'est faux sous écriture concurrente** : un document ajouté entre `search_views` et le passage du
DAG est encore dans la file, et ces nœuds le vident et commitent son shard.

## Ce que ça fait

- Le résultat reste juste : la recherche s'exécute dans les vues prises au début, et un commit fait par `flush`
  n'y entre pas.
- Mais une recherche paie un drain et un commit qui ne lui servent à rien, au milieu de sa préparation. Ce commit
  recharge le lecteur du shard (voir aussi le ticket des deux rechargements concurrents, du même jour).
- Et le commentaire trompe le lecteur du code.

## Ce qui est proposé

Retirer `drain` et `flush` du DAG de recherche, et relier `needs_prescan` directement au départ, puisque
`search_views` fait déjà ce travail. À défaut, corriger le commentaire : ces nœuds peuvent trouver un document arrivé
après `search_views`, et le commiter sans qu'il entre dans la recherche.
