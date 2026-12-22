# La recherche d'une longue chaîne (22 décembre 2026)

Une recherche de 48 lettres a fait passer un hôte de 8,9 à 24 Go en dix secondes. La voie sans positions construisait
une chaîne pour chaque façon de découper la requête en jetons du vocabulaire, un nombre exponentiel dans sa longueur.
Elle prend désormais l'union des documents des chaînes, offset par offset (`fst_walk::chain_docs_union`).

Les documents sont rangés avec les autres sessions de lucivy, dans le dépôt rag3db, sous
`docs/lucivy/22-12-2026-la-recherche-d-une-longue-chaine/` :

1. `01-l-analyse-et-les-mesures.md` : l'incident, le banc, les mesures avant et après.
2. `02-l-histoire-du-parcours.md` : le 26 mars, les 16 et 24 mai, le 23 août, le 7 novembre.
3. `03-la-conception-et-les-essais-ecartes.md` : le correctif, la preuve de parité, le témoin, les essais écartés.
4. `04-la-releve.md` : où en est le lot, ce qui reste, ce qu'il ne faut pas refaire.

La règle, écrite aussi à côté de `build_chains_from_splits` : **ne jamais énumérer les découpages d'une requête comme
des chemins indépendants.**
