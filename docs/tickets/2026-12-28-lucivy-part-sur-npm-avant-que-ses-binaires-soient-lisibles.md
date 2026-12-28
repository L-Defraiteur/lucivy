# `lucivy` part sur npm avant que ses binaires soient lisibles

**Ouvert le 28 décembre 2026**, à la publication de la 4.6.9. Rien n'est perdu ; une installation faite au mauvais moment
échoue.

## Ce qui se passe

Le travail `publish to npm` de `release.yml` publie les paquets de plateforme (`lucivy-linux-x64-gnu`,
`lucivy-darwin-arm64`, …), puis `lucivy`, qui les déclare en dépendances optionnelles à la même version. npm accepte un
paquet avant de le rendre lisible : à la 4.6.9, `lucivy` était lisible au registre alors que `lucivy-linux-x64-gnu` et
`lucivy-darwin-arm64` ne l'étaient pas encore (quelques minutes). Une installation faite dans cet intervalle prend `lucivy`
sans trouver son binaire, et échoue au premier appel. Le paquet complet d'un paquet (`/<nom>`) se met à jour plus tard
encore que sa version (`/<nom>/<version>`).

## Où est la cause

`.github/workflows/release.yml`, travail `publish to npm` : `publish_if_missing` envoie chaque paquet de plateforme, puis
`lucivy`, sans attendre que les premiers soient lisibles.

## Ce qu'on propose

Après les paquets de plateforme, et avant `lucivy`, attendre que chacun réponde à `npm view <nom>@<version> version`
(borné, comme `wait_for` le fait déjà pour crates.io), et s'arrêter sans publier `lucivy` si l'un ne répond pas.
