# `FoldSlot` appelle `persisted()` même quand il n'a rien demandé

*Ouvert le 24 décembre 2026, à la relecture de `a6d7a80`. Ne bloque pas la 4.6.7.*

**État** : ouvert. La relecture n'y a trouvé aucune perte.

## Le défaut

En sortant, la garde `FoldSlot` appelle `persisted()`, sauf si elle a confié une écriture de `meta.json` à
l'acteur (`persist_sent`). Elle l'appelle donc aussi quand son propre repli n'a rien demandé.

Si l'écriture demandée par un repli **précédent** attend encore chez l'acteur, ce `persisted()` remet son drapeau
à faux trop tôt. `wait_settled` peut alors rendre la main avant cette écriture. Un écrivain fermé ou rouvert juste
après verrait l'ancienne meta, qui nomme encore les paires. Ces paires restent sur le disque tant qu'une meta les
nomme : on ne perd rien, mais on relit un état moins avancé.

## La réparation

`FoldSlot` n'appelle `persisted()` que s'il a lui-même posé `set_persist_pending` sans l'envoyer. Il faut aussi un
témoin : deux replis de suite, l'écriture du premier qui attend chez l'acteur, et `wait_settled` qui l'attend
bien.
