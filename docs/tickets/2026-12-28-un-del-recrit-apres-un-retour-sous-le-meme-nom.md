# Un fichier de suppressions réécrit après un retour en arrière, sous le même nom

**Ouvert le 28 décembre 2026**, sur une relecture de la 4.6.9 (le fichier de suppressions orphelin). Non vérifié ; non
bloquant pour la 4.6.9 : des lectures fausses possibles, aucune donnée perdue.

## Ce qui se passe

Depuis la 4.6.9, l'écriture d'un fichier de suppressions (`<segment>.<opstamp>.del`) retire d'abord un fichier du même nom
qu'aucune méta vivante ne nomme. Après un `revert_to` ou un `rollback`, un `.del` qu'une génération retirée avait publié
n'est plus nommé : le commit suivant, au même opstamp, peut l'écrire de nouveau sous le même nom, avec un autre contenu.
Un autre processus qui lit l'index par un `BlobDirectory` et garde ce fichier dans son cache local pourrait alors lire les
anciennes suppressions sous le nouveau nom.

Les générations gardées plus basses ont des opstamps plus petits : leurs `.del` restent hors d'atteinte. Une méta
illisible fait refuser l'écriture. Un `generations.json` illisible donne une liste vide, et le même argument d'opstamps tient.

## Où regarder

`src/indexer/index_writer.rs` (le retrait d'un `.del` qu'aucune méta ne nomme) ; le cache local du `BlobDirectory` de
`lucivy_core`, et ce qui l'invalide.

## Ce qu'on propose

D'abord le vérifier : deux processus, l'un qui lit par un `BlobDirectory` et garde son cache, l'autre qui fait un commit avec
suppression, un `revert_to`, puis un commit qui réécrit le même `.del`. Si la lecture fausse se voit, invalider dans le cache
le nom qu'un retrait retire, ou ne jamais réutiliser un nom publié.
