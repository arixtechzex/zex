#!/bin/bash
# fixpoint.sh <zex> [--release]: checks that the self-hosted compiler reproduces itself.
#
# A is selfhost/cmd/zex built by <zex>, another compiler. B is selfhost/cmd/whole, the program that is shipped, built by A;
# C is the same built by B, each in empty directories of its own. Each then generates C for selfhost/cmd/whole, as a debug
# and as a release build, and the results must match byte for byte. Exits with 0 if they do. Also says whether the programs
# B and C match; a C compiler may embed paths.
# With --release, A, B and C are release builds: two minutes each on an Apple M4, but `clang` needs more than 3 GB of
# memory for each. Output goes to selfhost/target/fixpoint; delete it afterwards. $RUN, e.g. `nice`, is prefixed to each
# heavy step; $CC picks the C compiler, as usual.
set -eu
zex=${1:?usage: fixpoint.sh <zex> [--release]}
kind=debug
[ "${2:-}" = --release ] && kind=release
case $zex in */*) zex=$(cd "$(dirname "$zex")" && pwd)/$(basename "$zex") ;; esac
cd "$(dirname "$0")/.."
out=$PWD/selfhost/target/fixpoint
[ ! -e "$out" ] || { echo "$out is there already" >&2; exit 1; }
mkdir -p "$out"
sum() { if command -v shasum > /dev/null; then shasum -a 256; else sha256sum; fi < "$1" | cut -c1-64; }
ZEX_HOME=$out/A.home ZEX_TARGET_DIR=$out/embed.build "$zex" run selfhost/cmd/embed
by=$zex
for n in A B C; do
  what=selfhost/cmd/whole
  [ $n != A ] || what=selfhost/cmd/zex
  t=$SECONDS
  ZEX_HOME=$out/$n.home ZEX_TARGET_DIR=$out/$n.build ${RUN:-} "$by" build ${2:+"$2"} --bin zex $what > "$out/$n.txt"
  cp "$out/$n.build/$kind/zex" "$out/$n"
  by=$out/$n
  echo "$n: built in $((SECONDS - t)) s, $(sum "$by"), $(wc -c < "$by" | tr -d ' ') bytes"
  t=$SECONDS
  : > "$out/$n.c"
  for r in "" --release; do
    ZEX_HOME=$out/$n.home ZEX_TARGET_DIR=$out/$n.build ${RUN:-} "$by" build --emit c $r --bin zex selfhost/cmd/whole >> "$out/$n.c"
  done
  echo "C that $n makes: in $((SECONDS - t)) s, $(sum "$out/$n.c"), $(wc -c < "$out/$n.c" | tr -d ' ') bytes"
done
cmp -s "$out/B" "$out/C" && echo "programs B and C: the same" || echo "programs B and C: not the same"
cmp "$out/A.c" "$out/B.c" && cmp "$out/B.c" "$out/C.c" && echo "the C of all three: the same"
