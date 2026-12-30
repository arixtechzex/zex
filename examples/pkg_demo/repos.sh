#!/bin/sh
# Creates git repositories for the two packages of this example in a directory,
# and a git configuration that redirects https://example.com to them.
# Files, author and dates are fixed, so the commits are the same on every
# machine and match app/zex.lock. Nothing is downloaded.
#
#   sh repos.sh /tmp/demo
#   export GIT_CONFIG_GLOBAL=/tmp/demo/gitconfig ZEX_HOME=/tmp/demo/home
#   cd app && zex run
set -eu
[ $# = 1 ] || { echo "usage: sh repos.sh <directory>" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"
to=$(cd "$1" && pwd)

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=zex GIT_AUTHOR_EMAIL=zex@example.com GIT_AUTHOR_DATE='2026-12-01T00:00:00Z'
export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE

for p in tabular checksum; do
    r=$to/zex/$p
    mkdir -p "$r"
    cp -R "$here/packages/$p/." "$r/"
    v=$(sed -n 's/^version = "\(.*\)"/\1/p' "$r/zex.toml")
    git -C "$r" -c init.defaultBranch=main init -q --object-format=sha1
    git -C "$r" -c core.autocrlf=false add zex.toml src
    [ ! -d "$r/c" ] || git -C "$r" -c core.autocrlf=false add c
    git -C "$r" -c commit.gpgsign=false commit -q -m "$p $v"
    git -C "$r" tag "v$v"
done
printf '[url "file://%s/"]\n\tinsteadOf = https://example.com/\n' "$to" > "$to/gitconfig"
