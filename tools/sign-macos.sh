#!/bin/bash
# tools/sign-macos.sh <package.tar.gz> <identity> <profile> [<out dir>]
# tools/sign-macos.sh --trial <package.tar.gz> [<out dir>]
#
# Signs a package that tools/package.sh made on macOS, has Apple notarize it, and packs it again under the same name,
# with its `.sha256`, in <out dir> (default: `signed/` next to the package). The original package is not changed.
#   <identity>  the name of the certificate in the keychain: "Developer ID Application: ..."
#   <profile>   the name under which `xcrun notarytool store-credentials` saved the account in the keychain
# It takes no password, key or Apple ID, and prints neither of the two names.
# `--trial` signs without a certificate and sends nothing (default out dir: `trial/`). It tests the other steps and the
# hardened runtime. The result must not be given to users.
#
# The ticket from Apple cannot be stapled: `stapler` accepts disk images, installer packages and bundles, but not a
# `.tar.gz` or a single program. macOS asks Apple for it when `zex` first runs, which needs a network connection.
set -euo pipefail
export LC_ALL=C COPYFILE_DISABLE=1
PATH=/usr/bin:/bin:/usr/sbin:/sbin # the tools of the system, not others of the same name

die() { echo "sign-macos: $1" >&2; exit 1; }
usage() {
  cat >&2 <<'U'
usage: tools/sign-macos.sh <package.tar.gz> <identity> <profile> [<out dir>]
       tools/sign-macos.sh --trial <package.tar.gz> [<out dir>]
Once on this Mac, with an account of the Apple Developer Program:
  1. Make a certificate of the kind "Developer ID Application" and put it in the keychain.
     `security find-identity -v -p codesigning` then shows its name: that is <identity>.
  2. xcrun notarytool store-credentials <profile>
     It asks for the account and a password (an app-specific one) and keeps them in the keychain.
U
  exit 2
}

trial=
if [ "${1:-}" = --trial ]; then trial=1; shift; fi
if [ "$trial" ]; then
  [ $# -ge 1 ] && [ $# -le 2 ] || usage
  package=$1 identity=- profile='' out=${2:-}
else
  [ $# -ge 3 ] && [ $# -le 4 ] || usage
  package=$1 identity=$2 profile=$3 out=${4:-}
  case $identity in
    "Developer ID Application: "?*) ;;
    *) die "the identity must begin with \"Developer ID Application: \"" ;;
  esac
  case $profile in '' | -*) die "the name of the profile is empty or begins with \`-\`" ;; esac
fi
[ "$(uname -s)" = Darwin ] || die "this runs on macOS only"
[ -f "$package" ] && [ -f "$package.sha256" ] || die "there is no such package, or no .sha256 beside it"
dir=$(cd "$(dirname "$package")" && pwd)
file=$(basename "$package")
[[ $file =~ ^zex-[0-9A-Za-z.-]+-macos-(arm64|x64)\.tar\.gz$ ]] || die "not the name of a package for macOS: $file"
name=${file%.tar.gz}
(cd "$dir" && shasum -a 256 -c "$file.sha256" > /dev/null) || die "the package does not match its .sha256"
if [ ! "$trial" ]; then
  # Do not print the name: it belongs to a person or a company.
  n=$(security find-identity -v -p codesigning | grep -cF -- "\"$identity\"") || true
  [ "$n" = 1 ] || die "the keychain has $n valid certificates of that name, not 1"
fi
if [ "$trial" ]; then out=${out:-$dir/trial}; else out=${out:-$dir/signed}; fi
mkdir -p "$out"
out=$(cd "$out" && pwd)
[ ! -e "$out/$file" ] && [ ! -e "$out/$file.sha256" ] || die "$out already has $file"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -tzf "$dir/$file" > "$work/files"
if grep -vE "^$name(/|\$)" "$work/files" || grep -E '(^|/)\.\.(/|$)' "$work/files"; then
  die "the package has files outside of $name/"
fi
tar -xzf "$dir/$file" -C "$work"
[ -z "$(find "$work/$name" ! -type f ! -type d)" ] ||
  die "the package has something that is neither a file nor a folder"

# Prints every program in a folder, whatever its name or mode.
programs() {
  find "$1" -type f -print | while IFS= read -r f; do
    case $(file -b "$f") in *Mach-O*) printf '%s\n' "$f" ;; esac
  done
}
# Every program must have a valid signature with the hardened runtime.
verify() {
  local f=$1 said
  codesign --verify --strict "$f" || die "the signature of ${f#"$work"/} does not hold"
  said=$(codesign --display -vv "$f" 2>&1)
  [[ $said =~ flags=0x[0-9a-f]+\([a-z,-]*runtime ]] ||
    die "${f#"$work"/} has no hardened runtime"
  [ ! "$trial" ] || return 0
  [[ $said == *$'\nTimestamp='* ]] || die "${f#"$work"/} has no secure timestamp"
}

programs "$work/$name" > "$work/programs"
grep -qxF "$work/$name/zex" "$work/programs" || die "the package has no program zex"
if [ "$trial" ]; then stamp=--timestamp=none; else stamp=--timestamp; fi
while IFS= read -r f; do
  touch -r "$f" "$work/time"
  codesign --force --sign "$identity" --options runtime "$stamp" "$f" 2> "$work/said" ||
    die "codesign refused ${f#"$work"/}: run it by hand to see why"
  touch -r "$work/time" "$f"
  verify "$f"
  echo "signed: ${f#"$work"/}"
done < "$work/programs"

if [ ! "$trial" ]; then
  # The notary service takes a zip, not a .tar.gz, and only reads it. It records the signatures inside.
  ditto -c -k --keepParent "$work/$name" "$work/$name.zip"
  echo "sending to Apple, and waiting for at most 1 hour"
  xcrun notarytool submit "$work/$name.zip" --keychain-profile "$profile" --wait --timeout 1h \
    --output-format json > "$work/answer.json" || die "notarytool failed: see its message above"
  id=$(plutil -extract id raw -o - "$work/answer.json") || id=
  status=$(plutil -extract status raw -o - "$work/answer.json") || status=unknown
  echo "notary service: $status, submission $id"
  if [ "$status" != Accepted ]; then
    [ -z "$id" ] || xcrun notarytool log "$id" --keychain-profile "$profile" >&2 || true
    die "Apple did not accept the package: nothing was written"
  fi
fi

cd "$work"
# Pack it like tools/package.sh: sorted names, no owner.
find "$name" | sort > sorted
tar -cf "$name.tar" --uid 0 --gid 0 --uname "" --gname "" --format ustar --no-recursion -T sorted
gzip -9n "$name.tar"
shasum -a 256 "$file" > "$file.sha256"

# Unpack the new archive and check that, because it is what users get.
mkdir again
tar -xzf "$file" -C again
diff -r "$name" "again/$name" > /dev/null || die "the archive does not have what was signed"
programs "$work/again/$name" > again.programs
while IFS= read -r f; do
  verify "$f"
  [ "$trial" ] && continue
  codesign --verify --strict --check-notarization -R=notarized "$f" || die "${f#"$work"/again/} is not notarized"
  # `--type execute` is for apps and rejects any single program, even a notarized one.
  spctl --assess --type install "$f" || die "Gatekeeper refuses ${f#"$work"/again/}"
done < again.programs
"again/$name/zex" --version
mv "$file" "$file.sha256" "$out/"
echo "$out/$file"
cat "$out/$file.sha256"
[ ! "$trial" ] || echo "a trial: signed with no certificate, not notarized, not to be given to anybody"
