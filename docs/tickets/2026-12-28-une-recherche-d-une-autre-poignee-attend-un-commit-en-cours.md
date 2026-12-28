# Une recherche d'une autre poignée attend presque tout un commit en cours

**Ouvert le 28 décembre 2026**, sur une mesure faite pour la 4.6.9. Pas nouveau : la 4.6.8 fait de même. Un coût, pas un
défaut de résultat.

## Ce qui se passe

Deux poignées (`ShardedHandle`) sur le même index, dans le même processus : l'une écrit, l'autre ne fait que chercher (elle
n'a rien en attente d'écriture). Pendant un gros commit de la première, une recherche de la seconde attend presque toute la
durée du commit avant de répondre. Une recherche de la poignée qui écrit, elle, répond vite.

Mesuré sur un jeu inventé (20 000 documents, puis un commit de 200 000), trois fois à chaque version, en millisecondes :

| | durée du commit | seconde poignée, rien à écrire | poignée qui écrit |
|---|---|---|---|
| 4.6.8 | 324, 319, 357 | 231, 235, 254 | 42, 30, 50 |
| 4.6.9 | 433, 334, 337 | 337, 235, 246 | 44, 46, 39 |

## Où regarder

Ce que la seconde poignée attend n'est pas encore lu : l'attente du pli du dictionnaire de son index, le verrou de la méta
quand elle recharge sa vue, ou les fichiers du commit en cours.

## Ce qu'on propose

D'abord la cause, lue dans les piles pendant l'attente. Puis, si c'est une attente sans raison (la seconde poignée peut
répondre sur sa vue d'avant le commit), qu'elle ne l'attende plus, avec la même mesure avant et après.
