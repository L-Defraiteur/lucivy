# `contains` travaille davantage sur un index sans positions, entre la 4.6.3 et la 4.6.7

**Ouvert le 2 janvier 2027.** Le commit en cause n'est pas encore cherché ; rien n'est réparé.

## Ce qui est mesuré

Cent mille textes inventés (code et prose, 92 Mo), `sfx_version` 4, `positions: false`, 4 fragments, 12 segments. Le même
index lu par les deux versions, les mêmes requêtes, les mêmes documents trouvés. Dix passes après une première, 4 fils.
Rapport 4.6.7 / 4.6.3 :

| Requête | Instructions | Temps de processeur |
|---|---|---|
| `term` | × 0,98 | × 0,9 à 1,0 |
| `contains`, mot entier | × 1,72 | × 1,5 |
| `contains`, mot rare | × 2,67 | × 2,0 |
| `contains`, identifiant long | × 1,83 | × 1,5 |
| `contains`, trois lettres | × 1,34 | × 1,25 |
| `contains`, deux lettres | × 1,09 | × 1,05 |
| `contains`, distance 1 | × 1,23 | × 1,13 |
| booléen de douze `should` | × 1,31 | × 1,2 |
| le même avec un `must_not` | × 1,29 | × 1,2 |

- Les comptes d'instructions sont les mêmes, à 1 % près, sur un index bâti par la 4.6.3 et sur un index bâti par la 4.6.7.
- **Avec positions, rien** : × 1,00 à × 1,07 (mesuré sur cinq mille textes seulement).
- **Ce qui manque** : un seul tour par version et par index, sur une machine chargée. Les durées sont donc moins sûres que les
  instructions. La 4.6.8, la 4.6.9 et la ligne 4.7 ne sont pas mesurées.

## Ce qui est soupçonné, lu et non prouvé

Entre les deux, le chemin sans positions ne construit plus les chaînes de mots : il prend l'union de leurs documents
(`chain_docs_union`), parce que l'énumération des coupes d'une longue requête prenait toute la mémoire. Les commits à
départager : `215fc93`, `e137076`, `2f5e0e3`, `ff354eb` (une branche par longueur consommée, plus l'ancien groupe).

## Ce qui reste à faire

1. Lire le même index à chacun de ces commits, en comptant les instructions.
2. Réparer **sans reperdre** ce que ces commits ont gagné : aucune énumération exponentielle sur une longue requête, et aucun
   passage perdu à côté d'un mot plus long. Leurs témoins restent verts.
3. Mesurer la 4.7 et la 4.6.9 de la même façon.
