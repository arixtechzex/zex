#!/bin/bash
# build.sh <zex> [--release] [--whole]: generates src/embed.zex from lib/ and runtime/, then builds
# cmd/zex. With --whole also cmd/whole: the zex that is shipped, with the interpreter inside, and
# zex-lsp with the language server and `zex bindgen`.
set -eu
zex=${1:?usage: build.sh <zex> [--release] [--whole]}
case $zex in */*) zex=$(cd "$(dirname "$zex")" && pwd)/$(basename "$zex") ;; esac
shift
mode=debug flags='' whole=''
for a in "$@"; do
    case $a in
        --release) mode=release flags=--release ;;
        --whole) whole=yes ;;
        *) echo "build.sh: unknown option $a" >&2; exit 2 ;;
    esac
done
cd "$(dirname "$0")"
(cd .. && "$zex" run selfhost/cmd/embed)
"$zex" build $flags --bin zex cmd/zex
[ -n "$whole" ] || exit 0
# It needs `thread.spawn_sized`, which the library of zex 0.1.0 doesn't have. The zex
# just built carries the library of this repository.
"${ZEX_TARGET_DIR:-cmd/zex/target}/$mode/zex" build $flags cmd/whole
