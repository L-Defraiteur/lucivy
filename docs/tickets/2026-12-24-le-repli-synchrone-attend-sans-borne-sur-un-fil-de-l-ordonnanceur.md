# Le repli synchrone attend sans borne, sur un fil de l'ordonnanceur

*Ouvert le 24 décembre 2026, à la relecture de `a6d7a80`. Ne bloque pas la 4.6.7. Lu dans le code, pas prouvé.*

**État** : ouvert.

## Le défaut

Au-delà de `LUCIVY_DICT_MAX_PENDING` paires en attente (64 par défaut), `fold_new_texts` attend le repli en cours
par `fold.wait()`, sans borne. Cette attente se fait sur le fil du gestionnaire de l'acteur, qui est un fil de
l'ordonnanceur. Si tous les fils attendaient un repli encore en file sur l'ordonnanceur, plus rien n'avancerait.
`merge_permits.rs` évite ce cas pour les fusions : il fait avancer le travail pendant qu'il attend.

## Ce qu'il faudrait

- Un témoin : autant de commits au-delà du seuil que l'ordonnanceur a de fils, chacun pendant qu'un repli est en
  file.
- S'il mord, deux voies possibles :
  - une attente qui fait avancer le travail pendant qu'elle dure, comme pour les fusions ;
  - ou un repli dont le résultat revient à l'acteur par un message, au lieu d'être attendu.
