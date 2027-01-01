#!/bin/bash
# tools/test-install.sh <zex-<version>-<platform>.tar.gz>
#
# Tests tools/install.sh with a package that has its `.sha256` beside it. A package for the system of this machine is
# needed, because its `zex` is run. Everything happens in one new folder, with a HOME in it.
# The only network is a server on 127.0.0.1. Exit code 1 when a test fails.
set -uo pipefail
export LC_ALL=C COPYFILE_DISABLE=1
PATH=/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin # python3 can be in the last one
unset ZEX_VERSION ZEX_RELEASES_URL ZEX_INSTALL_DIR ZEX_BIN_DIR CDPATH

[ $# = 1 ] && [ -f "$1" ] && [ -f "$1.sha256" ] || { echo "usage: tools/test-install.sh <package.tar.gz>" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
script=$here/install.sh
given=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
archive=$(basename "$1")
name=${archive%.tar.gz}
[[ $name =~ ^zex-(.+)-(macos-arm64|linux-x64)$ ]] || { echo "not the name of a package: $archive" >&2; exit 2; }
version=${BASH_REMATCH[1]}
platform=${BASH_REMATCH[2]}

# The versions before this command was there.
case $version in 0.1.* | 0.2.0) upgrades='' ;; *) upgrades=1 ;; esac

work=$(mktemp -d) && work=$(cd "$work" && pwd -P) && [ -n "$work" ] || exit 1
server='' secure=''
finish() {
  if [ -n "$server" ]; then kill "$server" 2> /dev/null; wait "$server" 2> /dev/null; fi
  if [ -n "$secure" ]; then kill "$secure" 2> /dev/null; wait "$secure" 2> /dev/null; fi
  rm -rf -- "${work:?}"
}
trap finish EXIT
trap 'exit 130' INT TERM

passed=0 failed=0
ok() { echo "ok    $1"; passed=$((passed + 1)); }
red() { echo "RED   $1"; failed=$((failed + 1)); sed 's/^/      /' "$work/out"; }
check() { # check <what> <command>...
  local what=$1
  shift
  if "$@"; then ok "$what"; else red "$what"; fi
}
says() { grep -qF -- "$1" "$work/out"; }
sha() { if command -v shasum > /dev/null; then shasum -a 256 "$@"; else sha256sum "$@"; fi; }
sum() { sha "$1" | cut -d' ' -f1; }

# A new empty HOME for each test.
homes=0
new_home() {
  homes=$((homes + 1))
  home=$work/home$homes
  mkdir "$home" "$work/tmp$homes"
  dest=$home/.local/share/zex/$name
  link=$home/.local/bin/zex
}
# inst [VAR=value]... -- [option]...: runs the installer in $home; its exit code is in $code.
shell=sh
inst() {
  local env=()
  while [ "$1" != -- ]; do env+=("$1"); shift; done
  shift
  env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$home" TMPDIR="$work/tmp$homes" ZEX_VERSION="$version" \
    ZEX_RELEASES_URL="$url" ${env[@]+"${env[@]}"} /bin/$shell "$script" "$@" > "$work/out" 2>&1 < /dev/null
  code=$?
}
untouched() { [ -z "$(ls -A "$home")" ] && [ -z "$(ls -A "$work/tmp$homes")" ]; }
refused() { [ "$code" = 1 ] && untouched; }
installed() {
  [ "$code" = 0 ] && [ "$("$link" --version)" = "zex $version" ] && [ "$(readlink "$link")" = "$dest/zex" ] &&
    [ "$(ls -A "$home/.local/share/zex")" = "$name" ] && [ "$(ls -A "$home/.local/bin")" = zex ] &&
    [ -z "$(ls -A "$work/tmp$homes")" ] && diff -r "$work/package/$name" "$dest" > /dev/null
}
# stub <folder> <program> <lines of sh>: a program that stands before the real one on PATH.
stub() { mkdir -p "$work/$1"; printf '#!/bin/sh\n%s\n' "$3" > "$work/$1/$2"; chmod +x "$work/$1/$2"; }
stubbed() { echo "PATH=$work/$1:/usr/bin:/bin:/usr/sbin:/sbin"; }
# only <folder> <program>...: a folder that can be the whole PATH, with these programs, where the machine has them.
only() {
  local folder=$1 x p
  shift
  for x in "$@"; do
    p=$(command -v "$x") && stub "$folder" "$x" "exec $p \"\$@\""
  done
}
needs="sh uname getconf mktemp sed grep tar gzip mkdir cp mv ln rm rmdir cat readlink xattr sysctl"

mkdir -p "$work/www/v$version" "$work/package"
cp "$given" "$given.sha256" "$work/www/v$version/"
tar -xzf "$given" -C "$work/package"
# The server takes a free port itself and writes it down.
cat > "$work/serve.py" << 'END'
import functools, http.server, sys
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
print(server.server_address[1], flush=True)
server.serve_forever()
END
python3 -I "$work/serve.py" "$work/www" > "$work/port" 2> "$work/requests" &
server=$!
for _ in $(seq 100); do [ -s "$work/port" ] && break; sleep 0.1; done
[ -s "$work/port" ] || { echo "the server did not start" >&2; cat "$work/requests" >&2; exit 1; }
base=http://127.0.0.1:$(cat "$work/port")
url=$base

# --- the script itself
: > "$work/out"
check "sh -n" sh -n "$script"
shells="sh bash"
if [ -x /bin/dash ]; then
  shells="sh bash dash"
  check "dash -n" dash -n "$script"
else
  echo "skip  dash is not on this machine"
fi
if command -v shellcheck > /dev/null; then
  shellcheck "$script" "$here/pkg-macos.sh" > "$work/out" 2>&1
  check "shellcheck" [ $? = 0 ]
else
  echo "skip  shellcheck is not on this machine"
fi

# --- installing
for shell in $shells; do
  new_home
  inst --
  check "$shell: a new install" installed
done
shell=sh
check "it says what to add to PATH" says "export PATH=\"$home/.local/bin:\$PATH\""
printf 'fc main() {\n    print("hello")\n}\n' > "$home/hello.zex"
(cd "$home" && HOME=$home "$link" run --interp hello.zex) > "$work/out" 2>&1
check "the installed zex runs a program" [ "$(cat "$work/out")" = hello ]

new_home
inst --
echo old > "$dest/mark"
inst "PATH=$home/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin" --
check "a second install replaces the first" installed
check "with the folder on PATH there is no advice about it" eval '! says "export PATH"'
inst -- --uninstall
check "--uninstall leaves nothing" eval '[ "$code" = 0 ] && [ -z "$(find "$home" ! -type d)" ] && [ ! -e "$home/.local/share/zex" ]'
inst -- --uninstall
check "--uninstall with nothing installed" eval '[ "$code" = 0 ] && says "is not installed"'

new_home
other=$home/.local/share/zex/zex-9.9.9-$platform
inst --
mkdir -p "$other"
ln -sfn "$other/zex" "$link"
inst -- --uninstall
check "--uninstall keeps another version and its link" eval '[ "$code" = 0 ] && [ -L "$link" ] && [ ! -e "$dest" ] && [ -d "$other" ]'

new_home
inst -- --dir "$home/a b" --bin-dir "$home/c d"
check "--dir and --bin-dir, with spaces" eval '[ "$code" = 0 ] && [ "$("$home/c d/zex" --version)" = "zex $version" ] && [ -f "$home/a b/$name/zex" ] && [ ! -e "$home/.local" ]'

new_home
env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$home" TMPDIR="$work/tmp$homes" ZEX_RELEASES_URL="$url" \
  sh -s -- --version "$version" < <(cat "$script") > "$work/out" 2>&1
code=$?
check "from a pipe, as with curl | sh" installed

new_home
# shellcheck disable=SC2086 # a list of names
only nocc $needs curl wget shasum sha256sum perl
stub nocc xcode-select 'exit 2'
inst "PATH=$work/nocc" --
check "it says when there is no C compiler" eval 'installed && says "No C compiler"'

if [ "$platform" = macos-arm64 ]; then
  # Stand-ins for the tools of Apple: `xcode-select --install` leaves a file, and `cc` runs once `sleep` was called
  # three times after that. `sleep` does not wait.
  # shellcheck disable=SC2086
  only notools $needs curl shasum perl
  # tools <lines of sh for sleep>: new stand-ins.
  tools() {
    rm -f -- "$work/asked" "$work/slept"
    stub notools xcode-select "[ \"\$1\" = --install ] || exit 2; echo x >> '$work/asked'"
    stub notools cc "[ -f '$work/asked' ] && [ \"\$(grep -c . '$work/slept')\" -ge 3 ]"
    stub notools sleep "echo x >> '$work/slept'; $1"
  }
  # at_terminal [VAR=value]... -- [option]...: like inst, but with a terminal on both ends, as for a person.
  at_terminal() {
    local env=()
    while [ "$1" != -- ]; do env+=("$1"); shift; done
    shift
    env -i PATH="$work/notools" HOME="$home" TMPDIR="$work/tmp$homes" ZEX_VERSION="$version" ZEX_RELEASES_URL="$url" \
      ${env[@]+"${env[@]}"} "$(command -v python3)" -c '
import os, pty, signal, sys
pid, fd = pty.fork()
if pid == 0:
    # A job in the background ignores Ctrl-C, and so would all that it starts.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    os.execv(sys.argv[1], sys.argv[1:])
while True:
    try:
        said = os.read(fd, 4096)
    except OSError:
        said = b""
    if not said:
        break
    os.write(1, said)
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
' /bin/$shell "$script" "$@" > "$work/out" 2>&1 < /dev/null
    code=$?
  }
  new_home
  tools :
  at_terminal --
  check "without the tools it asks for them and waits" eval \
    'installed && says "A window of Apple" && says "The C compiler is ready." && [ "$(grep -c . "$work/asked")" = 1 ]'

  new_home
  tools "rm -f -- '$work/asked'"
  at_terminal --
  check "it gives up after 30 minutes" eval \
    'installed && says "There is still no C compiler" && says "xcode-select --install" && [ "$(grep -c . "$work/slept")" = 360 ]'

  new_home
  tools 'kill -INT $PPID'
  at_terminal --
  check "Ctrl-C stops the waiting and leaves zex installed" eval \
    '[ "$code" = 130 ] && says "Stopped waiting" && code=0 && installed'

  for who in SSH_CONNECTION=1 CI=true --no-tools; do
    new_home
    tools :
    case $who in --*) at_terminal -- $who ;; *) at_terminal "$who" -- ;; esac
    check "no window with $who" eval 'installed && says "To get it: xcode-select --install" && [ ! -e "$work/asked" ]'
  done
  new_home
  tools :
  inst "PATH=$work/notools" --
  check "no window without a terminal" eval 'installed && says "To get it: xcode-select --install" && [ ! -e "$work/asked" ]'
fi

# shellcheck disable=SC2086
only nocurl $needs shasum sha256sum perl xcode-select
new_home
inst "PATH=$work/nocurl" --
check "neither curl nor wget: refused" eval 'refused && says "curl or wget"'
if curl=$(command -v curl); then
  # A wget that takes just the options that install.sh gives it, and calls curl.
  stub nocurl wget "[ \"\$1 \$2\" = '-q -O' ] && exec $curl -fsS -o \"\$3\" \"\$4\""
  new_home
  inst "PATH=$work/nocurl" --
  check "wget when there is no curl" installed
fi
# shellcheck disable=SC2086
only nosum $needs curl wget
new_home
inst "PATH=$work/nosum" --
check "neither shasum nor sha256sum: refused" eval 'refused && says "neither was found"'

# --- what must be refused, with nothing left in HOME or in the temporary folder
# bad <name>: from here on the server has another folder, with the archive and the `.sha256` that the test puts there.
bad() {
  url=$base/$1
  bad=$work/www/$1/v$version
  mkdir -p "$bad"
}
bad flipped
cp "$given.sha256" "$bad/"
python3 -I - "$given" "$bad/$archive" << 'END'
import sys
data = bytearray(open(sys.argv[1], "rb").read())
data[len(data) // 2] ^= 1
open(sys.argv[2], "wb").write(data)
END
new_home
inst --
check "one bit of the archive is wrong: refused" eval 'refused && says "checksum"'

bad nosum
cp "$given" "$bad/"
new_home
inst --
check "no .sha256: refused" eval 'refused && says "could not download"'
: > "$bad/$archive.sha256"
new_home
inst --
check "an empty .sha256: refused" eval 'refused && says "is not a checksum of"'
sed "s/$archive/other.tar.gz/" "$given.sha256" > "$bad/$archive.sha256"
new_home
inst --
check "a .sha256 about another file: refused" eval 'refused && says "is not a checksum of"'

# odd <kind>: an archive with a right checksum and something in it that must not be there.
odd() {
  bad "$1"
  python3 -I - "$bad/$archive" "$name" "$version" "$1" << 'END'
import io, sys, tarfile
out, top, version, kind = sys.argv[1:]
with tarfile.open(out, "w:gz") as t:
    def add(name, text="", **more):
        e = tarfile.TarInfo(name)
        e.size, e.mode = len(text), 0o755
        for k, v in more.items():
            setattr(e, k, v)
        t.addfile(e, io.BytesIO(text.encode()))
    add(top, type=tarfile.DIRTYPE)
    if kind == "start":
        add(top + "/zex", "#!/bin/sh\nexit 1\n")
    else:
        add(top + "/zex", "#!/bin/sh\necho zex %s\n" % ("7.7.7" if kind == "version" else version))
    if kind == "up": add("../evil", "x")
    if kind == "inner": add(top + "/../../evil", "x")
    if kind == "absolute": add("/tmp/zex-test-evil", "x")
    if kind == "beside": add("evil", "x")
    if kind == "symlink": add(top + "/evil", type=tarfile.SYMTYPE, linkname="/tmp")
    if kind == "hardlink": add(top + "/evil", type=tarfile.LNKTYPE, linkname=top + "/zex")
    def link(name, to="zex"): add(top + "/" + name, type=tarfile.SYMTYPE, linkname=to)
    if not version.startswith("0.1.") and kind not in ("no-lsp", "lsp-link"): add(top + "/zex-lsp", "#!/bin/sh\necho zex-lsp\n")
    if kind == "lsp-link": link("zex-lsp")
    if kind in ("four", "three", "more"):
        for x in ("fmt", "pkg"): link("zex-" + x)
        link("zex-bindgen", "zex-lsp")
    if kind in ("four", "more"): link("zex-interp")
    if kind == "more": link("zex-more")
    if kind == "other-program": link("zex-fmt", "zex-lsp")
    if kind == "bindgen-zex": link("zex-bindgen")
    if kind == "away": link("zex-fmt", "/tmp")
    if kind == "above": link("zex-fmt", "../zex")
    if kind == "deeper": link("bin/zex-fmt")
    if kind == "hard": add(top + "/zex-fmt", type=tarfile.LNKTYPE, linkname=top + "/zex")
    if kind == "program": add(top + "/zex-fmt", "x")
    # Their lines in `tar -tv` end like that of a good link.
    if kind == "arrow": link("zex-fmt", "/tmp " + top + "/zex-fmt -> zex")
    if kind == "blank": link("evil " + top + "/zex-fmt")
    if kind == "twice":
        link("zex-fmt")
        add(top + "/zex-fmt", "x")
END
  (cd "$bad" && sha "$archive" > "$archive.sha256")
}
for kind in up:"'..'" inner:"'..'" absolute:outside beside:outside symlink:"a link" hardlink:"a link"; do
  odd "${kind%%:*}"
  want=${kind#*:}
  new_home
  inst --
  check "an archive with a bad entry (${kind%%:*}): refused" eval 'refused && says "$want" && [ ! -e "$work/evil" ]'
done
# The same archive with nothing bad in it is taken: the tests above are refused for the entry alone.
odd plain
new_home
inst --
check "an archive made like those, with no bad entry: installed" eval '[ "$code" = 0 ] && [ -f "$dest/zex" ]'
# These two are found after the folders were made: no package and no link may be left.
none() { [ "$code" = 1 ] && [ -z "$(find "$home" ! -type d)" ] && [ -z "$(ls -A "$home/.local/share/zex")" ]; }
for kind in version:"not 'zex" start:"does not start"; do
  odd "${kind%%:*}"
  want=${kind#*:}
  new_home
  inst --
  check "a zex that is wrong (${kind%%:*}): refused" eval 'none && says "$want"'
done
# From 0.2 on there is a second program, zex-lsp, and the other commands are links: these four, and no other link.
older=("$version" "$name" "$archive")
version=9.9.9 name=zex-9.9.9-$platform archive=zex-9.9.9-$platform.tar.gz
linked() {
  [ "$code" = 0 ] && [ "$(find "$dest" -type l | grep -c .)" = 4 ] || return 1
  local x
  for x in interp fmt pkg; do
    [ "$(readlink "$dest/zex-$x")" = zex ] && [ "$("$dest/zex-$x")" = "zex $version" ] || return 1
  done
  [ "$(readlink "$dest/zex-bindgen")" = zex-lsp ] && [ "$("$dest/zex-bindgen")" = zex-lsp ]
}
for kind in four three plain; do
  odd $kind
  new_home
  inst --
  check "the links of a package ($kind in the archive): all four are installed" linked
done
for kind in more away above deeper hard arrow blank lsp-link other-program bindgen-zex; do
  odd $kind
  new_home
  inst --
  check "a link that is not one of those ($kind): refused" eval 'refused && says "a link"'
done
for kind in program twice; do
  odd $kind
  new_home
  inst --
  check "something else with the name of a link ($kind): refused" eval 'none && says "is not a link to zex"'
done
odd no-lsp
new_home
inst --
check "a package without zex-lsp: refused" eval 'none && says "has no zex-lsp"'
version=${older[0]} name=${older[1]} archive=${older[2]}
odd plain
new_home
inst --
case $version in
  0.1.*) check "zex 0.1 gets no links" eval '[ "$code" = 0 ] && [ -z "$(find "$dest" -type l)" ]' ;;
  *)
    new_home
    url=$base
    inst --
    "$dest/zex-fmt" --version > "$work/out" 2>&1
    check "zex-fmt is the formatter" says "unknown option"
    ;;
esac
url=$base

for system in "Darwin x86_64" "Linux aarch64" "MINGW64_NT-10.0 x86_64" "MSYS_NT-10.0 x86_64" "CYGWIN_NT-10.0 x86_64" "FreeBSD amd64"; do
  stub system uname "case \$1 in -s) echo '${system% *}' ;; -m) echo '${system#* }' ;; esac"
  stub system sysctl 'exit 1'
  new_home
  inst "$(stubbed system)" --
  check "$system: no package" eval 'refused && says "there is no package for"'
done
stub glibc uname 'case $1 in -s) echo Linux ;; -m) echo x86_64 ;; esac'
for libc in "glibc 2.31" "glibc 2.9" "no glibc"; do
  if [ "$libc" = "no glibc" ]; then stub glibc getconf 'exit 1'; else stub glibc getconf "echo '$libc'"; fi
  new_home
  inst "$(stubbed glibc)" --
  check "Linux with $libc: refused" eval 'refused && says "glibc 2.34 or newer" && ! says Downloading'
done

new_home
inst -- --frobnicate
check "an unknown option: usage, exit 2" eval '[ "$code" = 2 ] && says usage: && untouched'
inst -- --dir
check "an option without its value: exit 2" eval '[ "$code" = 2 ] && untouched'
inst -- --help
check "--help" eval '[ "$code" = 0 ] && says usage: && untouched'
inst -- --version ../../evil
check "a version that is a path: refused" eval 'refused && says "not a version"'
inst "ZEX_RELEASES_URL=file://$work/www" --
check "an address that is not http: refused" eval 'refused && says "not an http"'

# --- what is not from this script stays
new_home
mkdir -p "$home/.local/bin"
echo mine > "$link"
inst --
check "a file named zex is there already: kept" eval '[ "$code" = 1 ] && [ "$(cat "$link")" = mine ] && [ ! -e "$home/.local/share" ]'
new_home
mkdir -p "$home/.local/bin"
ln -s /somewhere/else/zex "$link"
inst --
check "a link to another zex: kept" eval '[ "$code" = 1 ] && [ "$(readlink "$link")" = /somewhere/else/zex ] && [ ! -e "$home/.local/share" ]'
new_home
mkdir -p "$dest"
echo mine > "$dest/file"
inst --
check "a folder that is no package: kept" eval '[ "$code" = 1 ] && [ "$(cat "$dest/file")" = mine ]'
inst -- --uninstall
check "--uninstall keeps it too" eval '[ "$code" = 1 ] && [ "$(cat "$dest/file")" = mine ]'

# The second `mv` of a replacement fails: the old folder must come back.
new_home
inst --
echo old > "$dest/mark"
stub mv mv "case \$1 in */.install.*/zex-*) exit 1 ;; esac; exec $(command -v mv) \"\$@\""
inst "$(stubbed mv)" --
check "a replacement that fails half way: the old one is back" eval '[ "$code" != 0 ] && [ "$(cat "$dest/mark")" = old ] && [ "$("$link" --version)" = "zex $version" ] && [ "$(ls -A "$home/.local/share/zex")" = "$name" ]'

# --- versions and lines, from a mirror with a newer version in the line of this one, and one in a line after it. The
# programs of both are scripts.
mine=${version%"${version#*.*.}"} && mine=${mine%.}
fix=$mine.900
up=$work/www/up
older=("$version" "$name" "$archive")
for version in "$fix" 9.9.9; do
  name=zex-$version-$platform archive=zex-$version-$platform.tar.gz
  odd plain
  mkdir -p "$up/v$version"
  cp "$bad/$archive" "$bad/$archive.sha256" "$up/v$version/"
done
version=${older[0]} name=${older[1]} archive=${older[2]}
url=$base
# serves <folder> <version>...: the install script, and a list of these versions.
serves() {
  local folder=$1
  shift
  mkdir -p "$folder" && cp "$script" "$folder/install.sh" && printf '%s\n' "$@" > "$folder/versions.txt"
}
serves "$up" 9.9.9 "$fix" "$mine.99" "$version"
has() { [ "$code" = 0 ] && [ "$("$link" --version)" = "zex $1" ] && [ "$(readlink "$link")" = "$home/.local/share/zex/zex-$1-$platform/zex" ]; }

new_home
inst ZEX_RELEASES_URL="$base/up" -- --print-versions
check "--print-versions" eval '[ "$code" = 0 ] && untouched && cmp -s "$work/out" "$up/versions.txt"'
inst ZEX_RELEASES_URL="$base/up/" -- --line "$mine"
check "--line: the newest of the line, by its numbers" has "$fix"
inst ZEX_RELEASES_URL="$base/up" -- --line 9.9
check "--line: another line, and the version before stays" eval 'has 9.9.9 && [ -d "$home/.local/share/zex/zex-$fix-$platform" ]'
new_home
inst ZEX_RELEASES_URL="$base/up" -- --line 9.8
check "--line: a line without a version" eval 'refused && says "no version of 9.8"'
for x in 9 9.9.9 9. .9 '9*.9' "9.9
9.9" v9.9; do
  inst ZEX_RELEASES_URL="$base/up" -- --line "$x"
  check "--line '$x': exit 2" eval '[ "$code" = 2 ] && untouched'
done
printf '9.9.9\0\n' > "$work/www/v0"
mkdir -p "$work/www/nul" && mv "$work/www/v0" "$work/www/nul/versions.txt"
inst ZEX_RELEASES_URL="$base/nul" -- --line 9.9
check "--line: a list with a zero byte" eval 'refused && says "not a list of versions"'
inst -- --print-versions --uninstall
check "--print-versions with --uninstall: exit 2" eval '[ "$code" = 2 ] && untouched'
inst -- --uninstall --print-versions
check "--uninstall with --print-versions: exit 2" eval '[ "$code" = 2 ] && untouched'
for x in "--version 9.9.9" --uninstall --print-versions; do
  # shellcheck disable=SC2086
  inst ZEX_RELEASES_URL="$base/up" -- --line 9.9 $x
  check "--line with $x: exit 2" eval '[ "$code" = 2 ] && untouched'
done
# What a list may not be.
odd_lists=(
  '<html>'
  '9.9.9 # new'
  "9.9.9

$version"
  '9.9.9;id'
  'v9.9.9'
  '9'
  ''
)
for x in "${odd_lists[@]}"; do
  serves "$work/www/list" "$x"
  inst ZEX_RELEASES_URL="$base/list" -- --line 9.9
  check "--line: a list with '$x'" eval 'refused && says "not a list of versions"'
done
printf '9.9.9' > "$work/www/list/versions.txt"
inst ZEX_RELEASES_URL="$base/list" -- --line 9.9
check "--line: the last line of the list has no newline, and the version no package" eval 'refused && says "could not download" && says 9.9.9'

# --- zex upgrade, versions and use
if [ -n "$upgrades" ]; then
  # upgrade [VAR=value]... -- [option]...: the installed zex in $home, which is on PATH.
  upgrade() {
    local env=()
    while [ "$1" != -- ]; do env+=("$1"); shift; done
    shift
    env -i PATH="$home/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin" HOME="$home" TMPDIR="$work/tmp$homes" \
      ${env[@]+"${env[@]}"} "${zex:-$link}" upgrade "$@" > "$work/out" 2>&1 < /dev/null
    code=$?
  }
  # The version that was there still is, and nothing else.
  stayed() {
    [ "$("$link" --version)" = "zex $version" ] && [ "$(readlink "$link")" = "$dest/zex" ] &&
      [ "$(ls -A "$home/.local/share/zex")" = "$name" ] && [ -z "$(ls -A "$work/tmp$homes")" ]
  }
  kept() { [ "$code" = 1 ] && stayed && says "To install the newest version of $mine: curl"; }
  ready() { new_home; inst --; }
  has_link() { [ "$(readlink "$link")" = "$home/.local/share/zex/zex-$1-$platform/zex" ]; }

  ready
  upgrade -- --check --mirror "$base/up"
  check "upgrade --check: says what there is, and changes nothing" eval '[ "$code" = 0 ] && stayed && says "zex $fix is there"'
  check "upgrade --check: and that there is a newer line" says "There is a newer line, 9.9, with zex 9.9.9."
  check "upgrade --check: names the same mirror" eval 'says "To go to it: zex upgrade --mirror '"'"'$base/up'"'"'" && says "zex upgrade --line 9.9 --mirror '"'"'$base/up'"'"'"'
  env -i PATH="$home/.local/bin:/usr/bin:/bin" HOME="$home" TMPDIR="$work/tmp$homes" "$link" upgrade --check --mirror "$base/up" 2> "$work/out" | true
  check "upgrade --check: nothing is left when nobody reads" stayed
  upgrade ZEX_VERSION=1.2.3 ZEX_INSTALL_DIR="$home/x" ZEX_BIN_DIR="$home/y" ZEX_RELEASES_URL=none: -- --mirror "$base/up"
  check "upgrade: the newest of its line, whatever the variables of the script say" eval 'has "$fix" && [ ! -e "$home/x" ] && [ ! -e "$home/y" ]'
  check "upgrade: the version before is still there, and it says so" eval '[ -f "$dest/zex" ] && says "$dest" && says "To go back to zex $version: zex use $version" && [ -z "$(ls -A "$work/tmp$homes")" ]'
  # From here on `zex` is a script, so the real one is started where it is.
  zex=$dest/zex
  installed_zex() { # installed_zex <command>...
    env -i PATH="$home/.local/bin:/usr/bin:/bin" HOME="$home" TMPDIR="$work/tmp$homes" "$dest/zex" "$@" > "$work/out" 2>&1 < /dev/null
    code=$?
  }
  upgrade -- --mirror "$base/up"
  check "upgrade: started where it is, while another version is in use" eval '[ "$code" = 1 ] && has_link "$fix" && says "the zex in use is $fix" && says "--line $mine --dir $home/.local/share/zex"'
  zex=''
  installed_zex versions
  check "versions: all of them, with a mark" eval '[ "$code" = 0 ] && [ "$(cat "$work/out")" = "  $version
* $fix" ]'
  installed_zex use "$version"
  check "use: back to the version before" eval 'has "$version" && says "is zex $version now" && says "To go back to zex $fix: zex use $fix" && [ "$(ls -A "$home/.local/bin")" = zex ]'
  installed_zex versions
  check "versions: the mark moves" eval '[ "$(cat "$work/out")" = "* $version
  $fix" ]'
  installed_zex use "$version"
  check "use: what is in use already" says "in use already"
  installed_zex use "$mine"
  check "use: a line is the newest installed version of it" has "$fix"
  installed_zex use "$version"
  requests=$(wc -l < "$work/requests")
  upgrade -- --mirror "$base/up"
  check "upgrade: to a version that is installed already, without its package" eval 'has "$fix" && ! tail -n +$((requests + 1)) "$work/requests" | grep -q tar.gz'
  installed_zex use "$version"
  upgrade -- --line 9.9 --mirror "$base/up"
  check "upgrade --line: another line beside this one" eval 'has 9.9.9 && [ -d "$dest" ]'
  installed_zex use "$version"
  upgrade -- --line 9.8 --mirror "$base/up"
  check "upgrade --line: a line without a version" eval '[ "$code" = 1 ] && has_link "$version" && says "no version of 9.8 to install; the lines are $mine, 9.9"'
  for x in 9.8 9.9.8; do
    installed_zex use "$x"
    check "use $x: it is not installed" eval '[ "$code" = 1 ] && has_link "$version"'
  done
  check "use: how to get that version" says "sh -s -- --version 9.9.8 --dir $home/.local/share/zex --bin-dir $home/.local/bin"
  installed_zex use 9.8
  check "use: how to get a version of that line" says "zex upgrade --line 9.8"
  for x in "" 9 x ../evil "9.9 9.9" --help; do
    # shellcheck disable=SC2086
    installed_zex use $x
    check "use '$x': exit 2" eval '[ "$code" = 2 ] && has_link "$version"'
  done
  there=$home/.local/share/zex/zex-9.9.9-$platform
  for x in "$there" "$there/zex" "$home/.local/share/zex" "$home/.local/bin" "$home/.local/share" "$home/.local"; do
    chmod o+w "$x"
    installed_zex use 9.9
    check "use: others can change ${x#"$home/"}" eval '[ "$code" = 1 ] && has_link "$version" && says "chmod go-w"'
    chmod o-w "$x"
  done
  cp "$there/zex" "$home/kept"
  printf '#!/bin/sh\necho zex 9.9.8\n' > "$there/zex"
  installed_zex use 9.9
  check "use: a version that says it is another one" eval '[ "$code" = 1 ] && has_link "$version" && says "does not say that it is zex 9.9.9"'
  rm "$there/zex"
  ln -s "$home/kept" "$there/zex"
  installed_zex use 9.9
  check "use: a program that is a link is not an installed version" eval '[ "$code" = 1 ] && has_link "$version" && says "no version of 9.9 is installed"'
  rm "$there/zex"
  ln -sfn "$there/zex" "$link"
  installed_zex use "$version"
  check "use: when the link leads to nothing" has "$version"

  ready
  upgrade -- --latest --mirror "$base/up"
  check "upgrade --latest" eval 'has 9.9.9 && says "zex use $version"'
  # A version from before this command.
  ready
  mkdir -p "$home/.local/share/zex/zex-0.1.7-$platform"
  printf '#!/bin/sh\necho zex 0.1.7\n' > "$home/.local/share/zex/zex-0.1.7-$platform/zex"
  chmod +x "$home/.local/share/zex/zex-0.1.7-$platform/zex"
  installed_zex use 0.1
  check "use: a version without the command, and how to go back" eval 'has 0.1.7 && says "To go back to zex $version: $dest/zex use $version"'
  installed_zex use 9.9
  check "use: how to get a line when the one in use has no upgrade" eval '[ "$code" = 1 ] && has_link 0.1.7 && says "sh -s -- --line 9.9 --dir"'

  ready
  mkdir "$home/first"
  ln -s "$link" "$home/first/zex"
  upgrade "PATH=$home/first:$home/.local/bin/:/usr/bin:/bin" -- --mirror "$base/up"
  check "upgrade: a link to the link comes first in PATH" eval 'has "$fix" && ! says "not on your PATH"'

  new_home
  inst -- --dir "$home/a b" --bin-dir "$home/c d"
  zex="$home/c d/zex"
  upgrade "PATH=$home/c d:/usr/bin:/bin" -- --mirror "$base/nothing"
  check "upgrade: what it says to do instead names the directories" eval '[ "$code" = 1 ] && says "sh -s -- --line $mine --dir '"'"'$home/a b'"'"' --bin-dir '"'"'$home/c d'"'"'"'
  upgrade "PATH=$home/c d:/usr/bin:/bin" -- --mirror "$base/up"
  check "upgrade: other directories, with spaces" eval '[ "$code" = 0 ] && [ "$("$home/c d/zex" --version)" = "zex $fix" ] && [ -f "$home/a b/zex-$fix-$platform/zex" ] && [ ! -e "$home/.local" ]'
  zex=''

  for v in "$version" "$mine.0"; do
    serves "$work/www/v-$v" "$v" 0.0.1
    ready
    for x in '' "--line $mine" --latest; do
      # shellcheck disable=SC2086
      upgrade -- $x --mirror "$base/v-$v"
      check "upgrade $x: $v is not newer, so nothing is done" eval '[ "$code" = 0 ] && stayed && says "newest version" && ! says "newer line"'
    done
  done
  for x in "${odd_lists[@]}"; do
    serves "$work/www/list" "$x"
    upgrade -- --mirror "$base/list"
    check "upgrade: a list with '$x'" eval 'kept && says "not a list of versions"'
  done
  serves "$work/www/list" "$mine.901" "$version"
  upgrade -- --mirror "$base/list"
  check "upgrade: a version in the list without a package" eval '[ "$code" = 1 ] && stayed && says "could not download" && says "$mine.901"'
  printf '#!/bin/sh\ntouch "$HOME/evil"\n' > "$work/www/list/install.sh"
  upgrade -- --check --mirror "$base/list"
  check "upgrade --check runs nothing" eval '[ "$code" = 0 ] && stayed && [ ! -e "$home/evil" ]'
  serves "$work/www/list" 0.0.1 0.1.9
  for x in '' --latest --check; do
    # shellcheck disable=SC2086
    upgrade -- $x --mirror "$base/list"
    check "upgrade $x: a list with older lines only" eval 'stayed && ! says "To go to it"'
  done
  upgrade -- --latest --mirror "$base/list"
  check "upgrade --latest: it says that this one is newer" eval '[ "$code" = 0 ] && says "this is zex $version, and the newest version to install is 0.1.9"'
  upgrade -- --line 9.9 --mirror "$base/nothing"
  check "upgrade --line: what to do instead is for that line" eval '[ "$code" = 1 ] && stayed && says "sh -s -- --line 9.9 --dir"'
  for x in "--check --latest" "--check --line 9.9" "--latest --line 9.9" "--line" "--line 9" "--line 9.9.9"; do
    # shellcheck disable=SC2086
    upgrade -- $x
    check "upgrade $x: exit 2" eval '[ "$code" = 2 ] && stayed'
  done

  serves "$work/www/sum" "$fix"
  mkdir -p "$work/www/sum/v$fix"
  cp "$up/v$fix/"* "$work/www/sum/v$fix/"
  echo x >> "$work/www/sum/v$fix/zex-$fix-$platform.tar.gz"
  ready
  upgrade -- --mirror "$base/sum"
  check "upgrade: a wrong checksum" eval '[ "$code" = 1 ] && stayed && says "checksum"'
  upgrade -- --mirror "$base/nothing"
  check "upgrade: no list there" eval 'kept && says "could not download"'
  serves "$work/www/large" "$fix"
  rm "$work/www/large/install.sh"
  upgrade -- --mirror "$base/large"
  check "upgrade: no script there" eval 'kept && says "could not download" && says install.sh'
  { cat "$up/install.sh"; head -c 1100000 /dev/zero | tr '\0' '#'; } > "$work/www/large/install.sh"
  upgrade -- --mirror "$base/large"
  check "upgrade: a script that is too large" eval 'kept && says "could not download"'
  upgrade -- --mirror file:///tmp
  check "upgrade: a mirror that is not http or https" eval '[ "$code" = 2 ] && stayed'
  upgrade -- --mirror "http://me:word@127.0.0.1/up"
  check "upgrade: a mirror with a password is refused and not shown" eval '[ "$code" = 2 ] && stayed && ! says word@'
  mkdir "$work/open"
  chmod 777 "$work/open"
  upgrade TMPDIR="$work/open" -- --mirror "$base/up"
  check "upgrade: a temporary directory that is open to all" eval 'kept && says "no place for the install script" && [ -z "$(ls -A "$work/open")" ]'
  # shellcheck disable=SC2086
  only nocurl $needs wget
  upgrade "PATH=$home/.local/bin:$work/nocurl" -- --mirror "$base/up"
  check "upgrade: without curl" eval 'kept && says "needs curl"'
  upgrade "PATH=/usr/bin:/bin" -- --mirror "$base/up"
  check "upgrade: no link in PATH" eval 'kept && says "no directory in PATH"'
  upgrade "PATH=/usr/bin:/bin" -- --check --mirror "$base/up"
  check "upgrade --check: no link in PATH" eval '[ "$code" = 0 ] && stayed && says "cannot go to it" && says "There is a newer line, 9.9" && ! says "To go to it"'
  for x in "$dest" "$dest/zex" "$home/.local/share/zex" "$home/.local/bin" "$home/.local/share" "$home/.local" "$home"; do
    chmod o+w "$x"
    upgrade -- --mirror "$base/up"
    check "upgrade: others can change ${x#"$home/"}" eval 'kept && says "can be changed by other users" && says "chmod go-w" && says "sh -s -- --line $mine --dir "'
    chmod o-w "$x"
  done
  # With umask 002 the group can write to what is made, and on Linux it is often the user's own.
  ready
  chmod g+w "$home/.local" "$home/.local/share" "$home/.local/bin"
  upgrade -- --mirror "$base/up"
  if [ "$platform" = macos-arm64 ]; then
    check "upgrade: the group can change the directories" eval 'kept && says "chmod go-w"'
  else
    check "upgrade: the group can change the directories above" has "$fix"
  fi
  ready
  mv "$dest" "$home/moved"
  ln -sfn "$home/moved/zex" "$link"
  upgrade -- --mirror "$base/up"
  check "upgrade: a zex that the script did not install" eval '[ "$code" = 1 ] && says "was not installed by install.sh" && [ "$(ls -A "$home/.local/share/zex")" = "" ]'
  (cd "$home" && env -i PATH=/usr/bin:/bin HOME="$home" "$home/moved/zex" update) > "$work/out" 2>&1
  check "update where there is no package names upgrade" says "zex upgrade"

  # A server with https that sends the script itself, or sends on to the one without.
  if openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=127.0.0.1 -addext subjectAltName=IP:127.0.0.1 \
    -keyout "$work/key.pem" -out "$work/cert.pem" > "$work/out" 2>&1; then
    cat > "$work/secure.py" << 'END'
import http.server, ssl, sys
top, to, cert, key = sys.argv[1:]
class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a): super().__init__(*a, directory=top)
    def do_GET(self):
        if not self.path.startswith("/on/"): return super().do_GET()
        self.send_response(302)
        self.send_header("Location", to + self.path[3:])
        self.end_headers()
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with_keys = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
with_keys.load_cert_chain(cert, key)
server.socket = with_keys.wrap_socket(server.socket, server_side=True)
print(server.server_address[1], flush=True)
server.serve_forever()
END
    python3 -I "$work/secure.py" "$work/www" "$base" "$work/cert.pem" "$work/key.pem" > "$work/port2" 2> "$work/requests2" &
    secure=$!
    for _ in $(seq 100); do [ -s "$work/port2" ] && break; sleep 0.1; done
    safe=https://127.0.0.1:$(cat "$work/port2")
    ready
    upgrade CURL_CA_BUNDLE="$work/cert.pem" -- --check --mirror "$safe/up"
    check "upgrade: https" eval '[ "$code" = 0 ] && stayed && says "zex $fix is there"'
    upgrade -- --check --mirror "$safe/up"
    check "upgrade: https with a certificate that nobody knows" kept
    requests=$(wc -l < "$work/requests")
    upgrade CURL_CA_BUNDLE="$work/cert.pem" -- --mirror "$safe/on/up"
    check "upgrade: sent on from https to http" eval 'kept && [ "$(wc -l < "$work/requests")" = "$requests" ] && grep -q "/on/up/versions.txt" "$work/requests2"'
  else
    red "a certificate for the server"
  fi
else
  echo "skip  zex upgrade: not in zex $version"
fi

# --- the script cut off: after each line, and at each byte of the last two lines
new_home
size=$(($(wc -c < "$script")))
last=$(($(tail -n 2 "$script" | wc -c)))
awk '{ n += length($0) + 1; print n }' "$script" > "$work/cuts"
seq $((size - last)) $((size - 2)) >> "$work/cuts"
cuts=0 ran=''
requests=$(wc -l < "$work/requests")
while read -r cut; do
  [ "$cut" -lt $((size - 1)) ] || continue # the whole script, with or without its last newline
  cuts=$((cuts + 1))
  env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$home" TMPDIR="$work/tmp$homes" ZEX_VERSION="$version" \
    ZEX_RELEASES_URL="$url" sh < <(head -c "$cut" "$script") > "$work/out" 2>&1
  untouched || ran="$ran $cut"
done < "$work/cuts"
check "cut off at $cuts places: nothing runs$ran" eval '[ -z "$ran" ] && [ $cuts -gt 100 ] && [ "$(wc -l < "$work/requests")" = "$requests" ]'

# --- the download mark of macOS
if [ "$platform" = macos-arm64 ]; then
  # The download mark goes from what is installed alone, but from each program there: one that zex starts, too.
  new_home
  mkdir "$work/marked"
  cp -R "$work/package/$name" "$work/marked/$name"
  cp "$work/marked/$name/zex" "$work/marked/$name/zex-other"
  cp "$work/marked/$name/zex" "$work/marked/$name/zex-unmarked"
  xattr -w com.apple.quarantine "0081;00000000;Test;" "$work/marked/$name/zex" "$work/marked/$name/zex-other"
  # Of the programs alone: for a link, xattr shows the mark of the program it leads to.
  marks() { find "$1" -type f -name 'zex*' -exec xattr {} + | grep -c com.apple.quarantine; }
  inst -- --from "$work/marked/$name"
  check "the download mark is gone from each installed program" eval \
    '[ "$code" = 0 ] && diff -r "$work/marked/$name" "$dest" > /dev/null && says "Removed the download mark" && [ "$(marks "$dest")" = 0 ]'
  check "and still on those that were given" eval '[ "$(marks "$work/marked/$name")" = 2 ]'
else
  echo "skip  the download mark: only for the package of macOS"
fi

echo "$passed passed, $failed failed"
[ $failed = 0 ]
