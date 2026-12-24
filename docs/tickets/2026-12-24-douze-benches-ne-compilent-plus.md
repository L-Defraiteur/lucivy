# Douze benches de l'espace de travail ne compilent plus

*Ouvert le 24 décembre 2026, en vérifiant un lot par `cargo check --workspace --all-targets`.*

**État** : ouvert. Ce n'est pas corrigé. C'est déjà là à la base des trois lignes.

## Le défaut

`cargo check --workspace --all-targets` échoue sur douze cibles de benches, toutes hors du code livré :

- `ld-lucivy` (bench `agg_bench`) : « expected identifier, found reserved keyword `gen` ». La crate est en édition 2024,
  où `gen` est réservé, et le bench appelle `rng.gen::<u64>()`.
- `ld-lucivy-columnar` (benches `bench_access`, `bench_column_values_get`, `bench_create_column_values`,
  `bench_first_vals`, `bench_merge`, `bench_optional_index`, `bench_values_u128`, `bench_values_u64`, `common`) :
  « can't find crate for `lucivy_columnar` » ou « unresolved import `lucivy_columnar` ». La crate s'appelle
  `ld-lucivy-columnar` (`ld_lucivy_columnar`), mais les benches importent encore l'ancien nom.
- `ld-lucivy-common` (bench `bench`) : « unresolved import `lucivy_common` », même cause.
- `ld-lucivy-bitpacker` (bench `bench`) : il importe `lucivy_bitpacker` (même cause) et demande `#![feature(test)]`,
  qui ne compile qu'avec une chaîne nightly.

Comme le `check` s'arrête à la première cible qui tombe, un `cargo check --workspace --all-targets` sans
`--keep-going` peut ne pas atteindre d'autres crates (les liaisons par exemple). Il faut alors les vérifier une par
une (`--manifest-path <crate>/Cargo.toml --lib`).

## Ce qu'on a vu

Les mêmes douze cibles tombent, avec les mêmes erreurs, sur la base de chaque ligne et sur sa tête après le lot du
ticket `2026-12-24-un-resultat-se-lit-dans-une-autre-vue-que-la-sienne` (`cargo check -j 8 --workspace --all-targets
--keep-going`, 24 décembre 2026) :

| ligne | base | tête |
|---|---|---|
| principale | `54b7c0c` | `fbf7b83` |
| 4.6 | `v4.6.7` (`7fc5793`) | `3b83527` |
| 4.7 | `v4.7.3` (`1109e7f`) | `64af084` |

La CI ne le voit pas : ses étapes ne vérifient pas les benches (`clippy --lib`, `test`).

## Ce qui est proposé

- Renommer les imports des benches vers les noms des crates (`ld_lucivy_columnar`, `ld_lucivy_common`,
  `ld_lucivy_bitpacker`).
- Dans `agg_bench`, remplacer `rng.gen::<u64>()` par `rng.r#gen::<u64>()`, ou par l'appel de la version de `rand`
  en usage (`random`).
- Pour le bench de `bitpacker`, qui dépend de nightly : le porter vers le harnais des autres benches, ou le marquer
  comme réservé à nightly.
- Ajouter à la CI un `cargo check --workspace --all-targets`, pour qu'un bench cassé se voie.
