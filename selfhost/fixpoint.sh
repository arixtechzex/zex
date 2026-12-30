#!/bin/bash
# fixpoint.sh <zex> [--release]: checks that the self-hosted compiler reproduces itself.
#
# N0 is selfhost/ built by <zex>, the Rust compiler; N1 is selfhost/ built by N0. Each then generates C for selfhost/,
# as a debug and as a release build, and the results must match byte for byte. Exits with 0 if they do.
# N0 and N1 are debug builds by default: at least 85 s each, plus about six minutes each to generate the C, on a busy
# Apple M4. With --release, generating the C takes seconds, but `clang` needs more than 3 GB of memory for each of the
# builds. If N0 generates the same C as <zex>, N1 needs no `clang` run: what was compiled for N0 is reused.
# Output goes to selfhost/target/fixpoint; delete it afterwards. $RUN, e.g. `nice`, is prefixed to each heavy step.
set -eu
zex=${1:?usage: fixpoint.sh <zex> [--release]}
kind=debug
[ "${2:-}" = --release ] && kind=release
case $zex in */*) zex=$(cd "$(dirname "$zex")" && pwd)/$(basename "$zex") ;; esac
cd "$(dirname "$0")/.."
out=$PWD/selfhost/target/fixpoint
mkdir -p "$out"
sum() { if command -v shasum > /dev/null; then shasum -a 256; else sha256sum; fi < "$1" | cut -c1-64; }
bash selfhost/lib-0x/check.sh
python3 -I selfhost/tools/embed.py
by=$zex
for n in 0 1; do
  ZEX_TARGET_DIR=$out/build ${RUN:-} "$by" build ${2:+"$2"} selfhost > "$out/build$n.txt"
  cp "$out/build/$kind/selfhost" "$out/N$n"
  by=$out/N$n
  ${RUN:-} "$by" dump-lower --c --run selfhost > "$out/C$n"
  echo "C that N$n makes: $(sum "$out/C$n"), $(wc -c < "$out/C$n" | tr -d ' ') bytes"
done
cmp "$out/C0" "$out/C1" && echo "the same"
