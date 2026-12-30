#!/bin/bash
# build.sh <zex> [--release]: generates src/embed.zex from lib-0x/, then builds the package.
set -eu
zex=${1:?usage: build.sh <zex> [--release]}
case $zex in */*) zex=$(cd "$(dirname "$zex")" && pwd)/$(basename "$zex") ;; esac
shift
cd "$(dirname "$0")"
python3 -I tools/embed.py
"$zex" build "$@"
