# Une pièce de dictionnaire manque pour un seul champ, et l'index s'ouvre sans un mot

*Ouvert le 24 décembre 2026, en éprouvant l'outil `examples/check_index_files.rs` sur une copie abîmée exprès.*

**État** : ouvert. Ce n'est pas corrigé en 4.6.7, dont la liste est close. Cela relève de la vérification à l'ouverture, prévue après.

## Le défaut

`SfxDictionary::open_with` (`src/suffix_fst/dictionary.rs`) ne compte une partie comme manquante (`missing_parts`) que si
**aucun** de ses champs ne s'ouvre. Il tolère qu'un champ manque, parce qu'une paire en attente peut ne rien avoir frappé
dans un champ, ou qu'une génération peut être plus ancienne que le champ. Ce qui suit est donc accepté sans un mot :

- une **génération** nommée par `meta.json` ;
- à qui il manque `dict-<g>.<f>.termtexts`, ou `.sfx`, **pour un seul champ `f`** de `field_ids` ;
- alors que les autres champs de la même génération sont là.

Dans ce cas, l'ouverture réussit, `missing_parts` reste vide, et les mots de ce champ que cette génération porte n'ont
plus de texte. Les documents qui les citent ne les retrouvent plus, sans aucune erreur.

## Ce qu'on a vu

Sur une copie d'un index à quatre shards :
- on retire seulement `dict-<g>.1.termtexts` d'un shard, en laissant les fichiers des autres champs ;
- `Index::open` réussit, et `missing_parts` ne dit rien ;
- l'outil `check_index_files` (règle stricte : le `.sfx` et le `.termtexts` de chaque génération pour chaque champ) nomme
  le fichier, avec le code de sortie 3.

Quand on retire tous les champs de la génération, l'ouverture échoue bien, avec « the shard dictionary named by meta.json
cannot be opened: generation … not found, even after reading meta.json again ».

## Ce qui est proposé

- **Distinguer les deux cas que la tolérance mélange** :
  - pour une **paire en attente**, un champ peut légitimement manquer : le segment n'y a rien frappé. On garde la règle
    actuelle ;
  - pour une **génération**, la règle stricte s'applique : chaque champ que la génération connaît a son `.sfx` et son
    `.termtexts`.
- **Le cas d'une génération plus ancienne que le champ** : savoir quels champs une génération connaît, soit par ce que
  `meta.json` sait déjà (`next_ids` au moment de la génération, ou un champ ajouté depuis), soit en écrivant cette
  liste. Écrire cette liste change la forme : ce serait pour une ligne qui le permet.
- **Le témoin** : un index de quelques documents sur deux champs, un `termtexts` d'un seul champ retiré, puis
  l'ouverture. Aujourd'hui elle réussit sans un mot ; elle devra échouer en nommant le fichier. Il faut aussi une
  contre-épreuve : une paire en attente qui n'a rien frappé dans un champ s'ouvre toujours.

## En attendant

`examples/check_index_files.rs` (branche `tool/count-dictionary-ids-without-text`) applique la règle stricte aux générations, à côté de celle de lucivy. Il se lance hôte
arrêté, ou sur une copie, avant de poser une version.
