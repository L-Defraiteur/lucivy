# La borne de l'attente du repli vaut par shard, l'un après l'autre

*Ouvert le 24 décembre 2026, à la relecture de `a6d7a80`. Ne bloque pas la 4.6.7.*

**État** : ouvert.

## Le défaut

Une recherche attend le repli de chaque shard l'un après l'autre (`ShardedHandle::try_wait_dictionary_folds`).
Chaque attente est bornée par `LUCIVY_DICT_WAIT_MS`, 30 s par défaut. Si quatre replis restent coincés, chaque
recherche attend donc deux minutes avant de répondre sur les paires en attente.

## La réparation

Une échéance commune à toute la recherche : on la calcule une fois au début, et chaque shard n'attend que le temps
qu'il en reste. Il faut aussi un témoin : quatre places de repli tenues, et une recherche qui répond dans une seule
borne.
