#!/bin/bash
# An index from 4.6.3 to 4.6.9 and back, then commits and closes at once on 4 scheduler threads. Not compiled nor played yet.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
D=${1:?folder: src-4.6.7 and src-4.6.9 exported from their tags, with their .sha}; mkdir -p "$D/journaux"; J=$D/journaux; R=$J/resume.log
unset RUSTC_WRAPPER; export CARGO_TERM_COLOR=never
T=$(mktemp -d /dev/shm/lucivy-463.XXXXXX) || exit 1; export TMPDIR=$T; trap 'rm -rf "$T"' EXIT
fin() { echo "FIN $1 $(date '+%H:%M:%S')" >> $R; exit "$1"; }
echo "passe $(date '+%d/%m %H:%M:%S') ; 4.6.7 = $(cat $D/src-4.6.7.sha) ; 4.6.9 = $(cat $D/src-4.6.9.sha)" > $R
for v in 4.6.3 4.6.7 4.6.9; do
  P=$D/prog-$v; mkdir -p $P/src; rm -rf $P/src/bin; cp -r $HERE/src/bin $P/src/bin
  if [ $v = 4.6.3 ]; then dep='"=4.6.3"'; else dep="{ path = \"$D/src-$v/lucivy_core\" }"; fi
  sed "s|LUCIVY|$dep|" $HERE/Cargo.toml.template > $P/Cargo.toml
  (cd $P && CARGO_TARGET_DIR=$D/target-$v timeout 3000 cargo build --release -j 8) > $J/build-$v.log 2>&1; c=$?
  echo "compile $v : code $c ; $(grep -aE '^name = "(lucivy-core|ld-lucivy|luciole)"' -A2 $P/Cargo.lock | grep -aE 'version|source' | tr -d '\n')" >> $R
  [ $c = 0 ] || fin 2
done
b() { echo $D/target-$1/release/$2; }
p() { local nom=$1 v=$2; shift 2; timeout 600 "$(b $v passage)" "$@" > $J/$nom.log 2>&1; local c=$?
  echo "$nom [$v] code $c ; $(grep -aE '^(created|completed|read|WRONG)|panicked' -A1 $J/$nom.log | cut -c1-330 | head -6 | tr '\n' ' ')" >> $R; return $c; }
meme() { if cmp -s "$1" "$2"; then echo "  $3 : identiques, notes comprises" >> $R; elif cmp -s <(sed 's/, [0-9]*)/)/g' "$1") <(sed 's/, [0-9]*)/)/g' "$2"); then echo "  $3 : mêmes documents, notes différentes" >> $R; else echo "  $3 : DIFFÉRENT" >> $R; fi; }
for m in plain tagged; do
  echo "== passage, $m" >> $R; I=$T/$m; mkdir -p $I
  p $m-1-cree 4.6.3 create $I/origine $m || continue
  p $m-2-lu-ancien 4.6.3 read $I/origine 0 $I/r0
  cp -r $I/origine $I/neuf; cp -r $I/origine $I/temoin
  p $m-3-lu-neuf 4.6.9 read $I/neuf 0 $I/r1; meme $I/r0 $I/r1 "avant : 4.6.3 et 4.6.9"
  p $m-4-complete-neuf 4.6.9 complete $I/neuf $m 1; p $m-5-lu-neuf 4.6.9 read $I/neuf 1 $I/r2
  p $m-6-complete-temoin 4.6.3 complete $I/temoin $m 1; p $m-7-lu-temoin 4.6.3 read $I/temoin 1 $I/r3
  meme $I/r2 $I/r3 "complété en 4.6.9, et tout en 4.6.3"
  cp -r $I/neuf $I/retour
  p $m-8-retour-lu 4.6.3 read $I/retour 1 $I/r4; meme $I/r2 $I/r4 "complété en 4.6.9, lu par 4.6.9 et rouvert par 4.6.3"
  p $m-9-retour-complete 4.6.3 complete $I/retour $m 2; p $m-10-retour-relu 4.6.3 read $I/retour 2 $I/r5
  p $m-11-relu-neuf 4.6.9 read $I/retour 2 $I/r6; meme $I/r5 $I/r6 "recomplété en 4.6.3, lu par 4.6.3 et par 4.6.9"
done
echo "== gel, 4 fils, 12 index à 4 fragments" >> $R
export LUCIVY_SCHEDULER_THREADS=4
for mode in reopen pending lazy; do for v in 4.6.3 4.6.7 4.6.9; do for k in 1 2; do
  I=$T/gel; rm -rf $I; mkdir -p $I; n=gel-$mode-$v-$k
  timeout -k 10 420 "$(b $v gel)" $I $mode 12 90 $J/$n > $J/$n.log 2>&1; c=$?
  echo "$n : code $c ; $(grep -aE '^(ended|FROZEN)' $J/$n.log | cut -c1-260) ; avertissements luciole : $(grep -ac 'WARNING' $J/$n.log) ; paniques : $(grep -ac panicked $J/$n.log)" >> $R
done; done; done
fin 0
