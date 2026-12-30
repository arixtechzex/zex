#!/usr/bin/env bash
# tools/package.sh [<out dir>]: builds `zex` for this machine and packs it.
#
# Makes <out dir>/zex-<version>-<os>-<arch>.tar.gz and the same name with `.sha256` (default: target/package).
# In the archive, one folder: `zex`, `GETTING-STARTED.md` (and `.vi.md` if there is one), `examples/`, `LICENSE`, `THIRD-PARTY.md` (which is tools/package-notices.md), and
# `licenses/` with the notices of the Rust standard library, which is inside `zex`. Only committed files are packed, and the tree must be clean. It downloads and publishes nothing.
# Try the result with `python3 tools/test-package.py <archive>`.
#
# Steps on Linux:
#   1. Use a system with the processor that the package is for. The package must start on Ubuntu 22.04, Debian 12
#      and RHEL 9, which have glibc 2.34 or newer. The build system may have a newer glibc, as long as `zex` uses
#      nothing that is new in it; otherwise this script stops. The limit is GLIBC_MAX in
#      tools/test-package.py, and docs/GETTING-STARTED.md names it. The check reads the
#      symbols of `zex`. Only a run on such a system (step 5) shows that it works there. Ubuntu 24.04 can build it.
#   2. Install git, gcc (with the C library headers) and python3.
#   3. Install Rust. The official one has the notices of its standard library in the component `rustc`, as
#      share/doc/rust/COPYRIGHT-library.html. Debian and Ubuntu have them in the `copyright` file of their library
#      package. The notices must come from the same Rust that builds `zex`.
#   4. Clone the repository into a folder in the home directory. Then, not as root:
#        tools/package.sh && python3 tools/test-package.py target/package/zex-*.tar.gz
#   5. Run the same test with the same archive on the other systems that the guide names. If the SQLite development
#      package is installed, it also runs examples/sqlite_demo.
set -euo pipefail
umask 022 # nobody else may write what is packed, whatever the umask of the user is
export LC_ALL=C COPYFILE_DISABLE=1 # no `._` files from macOS's tar
unset CARGO_TARGET_DIR RUSTFLAGS CARGO_ENCODED_RUSTFLAGS

die() { echo "package: $1" >&2; exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "${1:-$root/target/package}"
out=$(cd "${1:-$root/target/package}" && pwd)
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
# The notices must come from the Rust that builds `zex`.
rust=$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html
kind=html
apache=
if [ ! -s "$rust" ] && command -v dpkg > /dev/null; then
  # Rust from Debian or Ubuntu: use the copyright file of the package that owns the library.
  for lib in "$(rustc --print target-libdir)"/libstd-*.rlib; do
    owner=$(dpkg -S "$(readlink -f "$lib")" 2> /dev/null | sed -n '1s/:.*//p' || true)
    if [ -n "$owner" ] && [ -s "/usr/share/doc/$owner/copyright" ]; then
      rust=/usr/share/doc/$owner/copyright
      kind=txt
    fi
  done
  if [ $kind = txt ]; then
    head -n 1 "$rust" | grep -q '^Format: .*/copyright-format/1\.0/*$' || die "$rust has another form than Debian's 1.0"
    # It refers to the Apache license by its path on Debian, which other systems do not have, so pack that text too.
    apache=/usr/share/common-licenses/Apache-2.0
    [ -s "$apache" ] || die "there is no $apache, which $rust names"
  fi
fi
[ -s "$rust" ] || die "this Rust has no $rust
The package must have it: the notices of the Rust standard library, which is inside zex. The Rust of a distribution
can lack it; that of Debian and Ubuntu has its own file, which is taken. The official Rust has it, in its component
rustc: install that (https://rustup.rs, the profile minimal is enough), see that \`rustc --print sysroot\` names its
folder, and run this again. No other file will do."
if [ $os = linux ]; then
  command -v python3 > /dev/null || die "there is no python3: it reads which glibc zex needs"
fi

# The notices must name every library that Rust links into a program, even if `zex` shows no trace of it. Libraries
# that the file leaves out are in tools/package-notices.md, with their notices.
libraries=0
for lib in "$(rustc --print target-libdir)"/lib*.rlib; do
  lib=${lib##*/lib}
  lib=${lib%-*}
  case $lib in
    # Parts of the Rust project itself. The file lists them under "In-tree files".
    alloc | compiler_builtins | core | panic_abort | panic_unwind | proc_macro | profiler_builtins) continue ;;
    rustc_std_workspace_* | std | std_detect | sysroot | test | unwind) continue ;;
  esac
  if [ $kind = html ]; then named="<h3>[^<]* (${lib}|${lib//_/-})-[0-9]"; else named="^(Files:)? +vendor/(${lib}|${lib//_/-})-[0-9*]"; fi
  grep -qE "$named" "$rust" || grep -qxE "### (${lib}|${lib//_/-})" tools/package-notices.md ||
    die "no notice for $lib, a library inside the Rust library: put it in tools/package-notices.md"
  libraries=$((libraries + 1))
done
[ $libraries -gt 0 ] || die "found no library of Rust in $(rustc --print target-libdir)"

# The Rust library uses these two functions of glibc 2.39 if they exist and works without them otherwise. On a system
# that has them, the linker records that version in `zex`, which then does not start on older systems. So `zex` never
# uses them: `--defsym` sets the two symbols to 0 in `zex` itself. They are also in its dynamic symbol table, so a
# library that `zex` loads and that calls them would find 0. But `zex` loads only libraries of glibc and gcc, which
# tools/test-package.py checks, and glibc does not look up its own functions there.
flags=
[ $os != linux ] || flags="-Clink-arg=-Wl,--defsym=pidfd_spawnp=0 -Clink-arg=-Wl,--defsym=pidfd_getpid=0"
RUSTFLAGS=$flags cargo build --release --locked --offline -p zex_cli
version=$(target/release/zex --version)
version=${version#zex }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "odd version: $version"
# The binary must not reveal where or by whom it was built.
for private in "$root" "$HOME"; do
  if grep -qF -- "$private" target/release/zex; then die "the binary holds the path $private"; fi
done
# It must start on the systems that docs/GETTING-STARTED.md names.
if [ $os = linux ]; then
  python3 tools/test-package.py --elf target/release/zex $arch || die "this zex is not for a package, see above"
fi

name=zex-$version-$os-$arch
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/$name"
git -c tar.umask=022 archive HEAD examples | tar -xf - -C "$work/$name"
install -m 755 target/release/zex "$work/$name/zex"
install -m 644 docs/GETTING-STARTED.md "$work/$name/"
[ ! -f docs/GETTING-STARTED.vi.md ] || install -m 644 docs/GETTING-STARTED.vi.md "$work/$name/"
install -m 644 LICENSE "$work/$name/"
install -m 644 tools/package-notices.md "$work/$name/THIRD-PARTY.md"
install -d -m 755 "$work/$name/licenses"
install -m 644 "$rust" "$work/$name/licenses/rust-standard-library.$kind"
[ -z "$apache" ] || install -m 644 "$apache" "$work/$name/licenses/Apache-2.0.txt"

# The same commit and the same `zex` give the same archive: sorted names, the commit time, no owner.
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
