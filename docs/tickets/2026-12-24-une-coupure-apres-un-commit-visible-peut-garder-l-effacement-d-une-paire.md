# Une coupure de courant après un `commit_visible` peut garder l'effacement d'une paire et perdre sa meta

*Ouvert le 24 décembre 2026, à la relecture de la 4.7.3. Cas lu dans le code, pas encore prouvé par un témoin.*

**État** : ouvert. Propre à la ligne 4.7, qui a `commit_visible`. Il ne bloque pas la 4.7.3.

## Le cas

1. Un `commit_visible` écrit sa `meta.json` **sans la synchroniser** sur le disque : c'est ce qui le rend rapide. Le
   point durable vient plus tard.
2. Le ménage qui suit efface la paire en attente que le repli a consommée, puisque la nouvelle meta ne la nomme plus.
3. Une coupure de courant tombe avant le point durable. Le système de fichiers peut alors garder l'effacement de la
   paire, qui est une opération de répertoire, et perdre la nouvelle meta, qui n'était pas synchronisée. Au
   redémarrage, c'est l'ancienne meta qui est sur le disque, et elle nomme une paire absente.
4. La suite dépend de l'index :
   - **avec des générations étiquetées**, l'ouverture échoue, puis revient à la génération gardée. Cela paraît juste ;
   - **sans génération étiquetée**, rien n'est gardé, et l'index refuse de s'ouvrir, en nommant la paire absente.

## Ce qui est proposé

- **Le témoin**, par simple copie de fichiers, sans vraie coupure :
  - on garde une copie de l'ancienne `meta.json` ;
  - on fait un `commit_visible` qui consomme une paire, puis on laisse le ménage l'effacer ;
  - on remet l'ancienne meta, la paire restant absente ;
  - on rouvre une fois **avec** des générations étiquetées (doit revenir à la génération gardée), et une fois **sans**.
    Aujourd'hui, ce second cas refuse l'ouverture.
- **La correction**, à choisir après le rouge :
  - n'effacer une paire consommée qu'après le point durable qui synchronise la meta qui ne la nomme plus. La paire
    reste alors sur le disque jusque-là ;
  - ou synchroniser la meta avant d'effacer, ce qui retire une partie du gain de `commit_visible`.
  La première garde la vitesse : une paire de trop sur le disque ne coûte que de la place, et le ramassage suivant
  l'efface.
