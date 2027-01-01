#!/usr/bin/env bash
# tools/package.sh <zex> [<out dir>]: builds Zex for this machine and packs it. <zex> is the released Zex that builds it.
#
# Makes <out dir>/zex-<version>-<os>-<arch>.tar.gz and the same name with `.sha256` (default: target/package).
# In the archive, one folder: `zex`, links to it with its other names (`zex-interp`, `zex-fmt`, `zex-pkg`),
# `zex-lsp` (the language server and `zex bindgen`) with its link `zex-bindgen`, `GETTING-STARTED.md` (and `.vi.md` if there is one), `examples/`, `LICENSE` and `THIRD-PARTY.md` (which is
# tools/package-notices.md). Only committed files are packed, and the tree must be clean. It downloads and publishes nothing.
# Try the result with `python3 tools/test-package.py <archive>`. tools/pkg-macos.sh makes the installer of macOS from it.
#
# It builds `zex` twice and `zex-lsp` once, each as one C file, so that takes one processor and about 1.5 GB of memory.
#
# Steps on Linux:
#   1. Use a system with the processor that the package is for. The package must start on Ubuntu 22.04, Debian 12
#      and RHEL 9, which have glibc 2.34 or newer. The build system may have a newer glibc, as long as the programs use
#      nothing that is new in it; otherwise this script stops. The limit is GLIBC_MAX in
#      tools/test-package.py, and docs/GETTING-STARTED.md names it. The check reads the symbols of the programs.
#      Only a run on such a system (step 4) shows that they work there. Ubuntu 24.04 can build them.
#   2. Install git, clang (with the C library headers) and python3.
#   3. Clone the repository into a folder in the home directory. Then, not as root:
#        tools/package.sh <zex> && python3 tools/test-package.py target/package/zex-*.tar.gz
#   4. Run the same test with the same archive on the other systems that the guide names. If the SQLite development
#      package is installed, it also runs examples/sqlite_demo.
set -euo pipefail
umask 022 # nobody else may write what is packed, whatever the umask of the user is
export LC_ALL=C COPYFILE_DISABLE=1 # no `._` files from macOS's tar
unset ZEX_CFLAGS ZEX_LIB_DIRS

die() { echo "package: $1" >&2; exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
[ $# -gt 0 ] || die "usage: tools/package.sh <zex> [<out dir>]"
builder=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
[ -x "$builder" ] || die "there is no program $1"
mkdir -p "${2:-$root/target/package}"
out=$(cd "${2:-$root/target/package}" && pwd)
cd "$root"

[ -z "$(git status --porcelain)" ] || die "the tree has changes or new files: commit them first"
case $(uname -s) in
  Darwin) os=macos ;;
  Linux) os=linux ;;
  *) die "no package for $(uname -s)" ;;
esac
case $(uname -m) in
  arm64 | aarch64) arch=arm64 ;;
  x86_64) arch=x64 ;;
  *) die "no package for $(uname -m)" ;;
esac

for f in LICENSE tools/package-notices.md; do
  [ -s "$f" ] || die "there is no $f: a package must have it"
done
cc=$(command -v "${CC:-clang}") || die "there is no ${CC:-clang}: a C compiler is needed"
built=$root/target/programs
mkdir -p "$built/home"
if [ $os = linux ]; then
  command -v python3 > /dev/null || die "there is no python3: it reads which glibc the programs need"
  # The linker takes the newest version of a function that the glibc of this system has, and a program with one from
  # glibc 2.38 does not start where that is older. These three were in glibc long before, and Zex uses nothing that is new
  # in them: `0b1` as a number, and an `fmod` that sets no `errno`. So the programs ask for the old ones.
  if [ $arch = x64 ]; then old=2.2.5; else old=2.17; fi
  for f in "fmod fmod" "__isoc23_strtol strtol" "__isoc23_strtoll strtoll"; do
    echo "__asm__(\".symver ${f% *},${f#* }@GLIBC_$old\");"
  done > "$built/glibc.h"
  printf '#!/bin/sh\nexec "%s" -include "%s" "$@"\n' "$cc" "$built/glibc.h" > "$built/cc"
  chmod 755 "$built/cc"
  cc=$built/cc
else
  # The programs start on this macOS and newer ones, and the C compiler refuses a function of the system that came later.
  # MACOS_MIN in tools/test-package.py is the same number.
  export MACOSX_DEPLOYMENT_TARGET=11.0
  printf '#!/bin/sh\nexec "%s" "$@" -Werror=unguarded-availability -Werror=unguarded-availability-new\n' "$cc" > "$built/cc"
  chmod 755 "$built/cc"
  cc=$built/cc
fi
export CC=$cc ZEX_HOME=$built/home ZEX_TARGET_DIR=$built

programs=(zex zex-lsp)
links=(zex-interp=zex zex-fmt=zex zex-pkg=zex zex-bindgen=zex-lsp)

# The released Zex builds a `zex` without the interpreter. What is packed needs `thread.spawn_sized`, which came later,
# so that `zex` builds it.
one() { # <the zex that builds> <package> <program>
  rm -f "$built/release/$3"
  "$1" build --release --bin "$3" "selfhost/cmd/$2" > "$built/$2-$3.txt" 2>&1 || { cat "$built/$2-$3.txt" >&2; die "$3 was not built"; }
}
"$builder" run selfhost/cmd/embed
one "$builder" zex zex
mv "$built/release/zex" "$built/first"
for p in "${programs[@]}"; do one "$built/first" whole "$p"; done
version=$("$built/release/zex" --version)
version=${version#zex }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "odd version: $version"
for p in "${programs[@]}"; do
  # A binary must not reveal where or by whom it was built.
  for private in "$root" "$HOME"; do
    if grep -qF -- "$private" "$built/release/$p"; then die "$p holds the path $private"; fi
  done
  # It must start on the systems that docs/GETTING-STARTED.md names.
  if [ $os = linux ]; then
    python3 tools/test-package.py --elf "$built/release/$p" $arch || die "this $p is not for a package, see above"
  else
    python3 tools/test-package.py --macho "$built/release/$p" $arch || die "this $p is not for a package, see above"
  fi
done

name=zex-$version-$os-$arch
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/$name"
git -c tar.umask=022 archive HEAD examples | tar -xf - -C "$work/$name"
for p in "${programs[@]}"; do install -m 755 "$built/release/$p" "$work/$name/$p"; done
for l in "${links[@]}"; do ln -s "${l#*=}" "$work/$name/${l%=*}"; done
install -m 644 docs/GETTING-STARTED.md "$work/$name/"
[ ! -f docs/GETTING-STARTED.vi.md ] || install -m 644 docs/GETTING-STARTED.vi.md "$work/$name/"
install -m 644 LICENSE "$work/$name/"
install -m 644 tools/package-notices.md "$work/$name/THIRD-PARTY.md"

# The same commit and the same programs give the same archive: sorted names, the commit time, no owner.
cd "$work"
stamp=$(TZ=UTC0 git -C "$root" log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S)
find "$name" -exec env TZ=UTC0 touch -h -t "$stamp" {} +
find "$name" | sort > files
if tar --version | grep -q 'GNU tar'; then
  owner=(--owner=0 --group=0 --numeric-owner --format=ustar)
else
  owner=(--uid 0 --gid 0 --uname "" --gname "" --format ustar)
fi
tar -cf "$name.tar" "${owner[@]}" --no-recursion -T files
gzip -9n "$name.tar"
if command -v sha256sum > /dev/null; then sum=(sha256sum); else sum=(shasum -a 256); fi
"${sum[@]}" "$name.tar.gz" > "$name.tar.gz.sha256"
mv "$name.tar.gz" "$name.tar.gz.sha256" "$out/"
echo "$out/$name.tar.gz"
cat "$out/$name.tar.gz.sha256"
