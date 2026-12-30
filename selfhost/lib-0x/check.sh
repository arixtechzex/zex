#!/bin/bash
# check.sh: whether the files here are those of the commit they were taken from. Exit 0: they are.
set -eu
cd "$(dirname "$0")"
from=1b6e5cf
sums=$(cut -c67- SHA256SUMS)
[ "$sums" = "$(find lib runtime docs -type f | LC_ALL=C sort)" ] || { echo "SHA256SUMS does not name the files that are here"; exit 1; }
if command -v shasum > /dev/null; then shasum -a 256 -c --quiet SHA256SUMS; else sha256sum -c --quiet SHA256SUMS; fi
if git cat-file -e "$from^{commit}" 2> /dev/null; then
  for f in $sums; do git show "$from:$f" | cmp - "$f"; done
  echo "$(echo "$sums" | wc -l | tr -d ' ') files, the same as in $from"
else
  echo "$(echo "$sums" | wc -l | tr -d ' ') files with the sums of SHA256SUMS; this copy of the repository does not have $from"
fi
