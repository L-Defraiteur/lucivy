# banc_commit_fusion

Mesure le commit (1, 200 et 2 000 documents ajoutés), le rebâti entier par lots de 2 000 et la maintenance (purge d'un document sur dix puis compaction, avec des recherches pendant), sur un index de documents inventés.
Relancer : `cargo run --release -p lucivy-core --example banc_commit_fusion -- /chemin/neuf 70000 3` (dossier neuf, effacé à la fin ; troisième nombre : les rebâtis, 0 pour s'en passer).
Les chiffres du 24 décembre 2026 (lucivy 4.6.5, `6f727c5`) sont dans `docs/tickets/2026-12-24-une-recherche-attend-pendant-une-fusion.md`.
