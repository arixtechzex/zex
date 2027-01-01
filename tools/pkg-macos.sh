#!/bin/bash
# tools/pkg-macos.sh <zex-<version>-macos-arm64.tar.gz> [<out dir>]
#
# Makes the installer of macOS, zex-<version>-macos-arm64.pkg, from a package that tools/package.sh made, and its
# `.sha256` beside it (default: in the folder of the package). The package is checked against its own `.sha256` first and
# is not changed. The installer puts the folder of the package into /usr/local/zex and a link to zex into /usr/local/bin.
# It has no scripts of its own, so it does nothing else. Its texts are in tools/pkg-macos/.
#
# It is made on the macOS on which the package was tested: its first page names that version. It signs nothing and asks
# Apple for nothing. Two runs give the same files with the same times in the installer, but not the same installer:
# productbuild writes the time into it. At the end `tools/test-package.py --pkg` compares it with the package.
set -euo pipefail
umask 022
export LC_ALL=C COPYFILE_DISABLE=1 # no `._` files from macOS's tar
PATH=/usr/bin:/bin:/usr/sbin:/sbin # the tools of the system, not others of the same name

die() { echo "pkg-macos: $1" >&2; exit 1; }
[ $# = 1 ] || [ $# = 2 ] || { echo "usage: tools/pkg-macos.sh <zex-<version>-macos-arm64.tar.gz> [<out dir>]" >&2; exit 2; }
[ "$(uname -s)" = Darwin ] || die "only macOS has productbuild"
here=$(cd "$(dirname "$0")" && pwd)
archive=$(basename "$1")
from=$(cd "$(dirname "$1")" && pwd)
out=$(cd "${2:-$from}" && pwd)

[[ $archive =~ ^zex-([0-9][0-9A-Za-z.-]*)-macos-arm64\.tar\.gz$ ]] || die "not the name of a package for macOS: $archive"
version=${BASH_REMATCH[1]}
name=${archive%.tar.gz}
[ -f "$from/$archive.sha256" ] || die "there is no $archive.sha256 beside the package"
[ "$(sed 's/^[0-9a-f]\{64\} [ *]//' "$from/$archive.sha256")" = "$archive" ] || die "$archive.sha256 is not about $archive"
(cd "$from" && shasum -a 256 -c "$archive.sha256") || die "the package does not match its .sha256"

work=$(mktemp -d)
trap 'rm -rf -- "${work:?}"' EXIT
mkdir -p "$work/unpacked" "$work/root/usr/local/bin" "$work/made" "$work/part/zex.pkg" "$work/texts"
tar -xzf "$from/$archive" -C "$work/unpacked"
[ "$(ls "$work/unpacked")" = "$name" ] && [ -f "$work/unpacked/$name/zex" ] || die "$archive does not hold one folder $name with zex in it"
mv "$work/unpacked/$name" "$work/root/usr/local/zex"
ln -s ../zex/zex "$work/root/usr/local/bin/zex"
find "$work/root" -exec touch -h -r "$work/root/usr/local/zex/zex" {} +
minos=$(otool -l "$work/root/usr/local/zex/zex" | awk '$1 == "minos" { print $2; exit }')
[[ $minos =~ ^[0-9]+\.[0-9]+$ ]] || die "zex does not say from which macOS on it runs: $minos"

# pkgbuild would do the next four steps too, but it adds a `._` file for each file with a mark of macOS, and it would set
# the rights of a /usr/local that is there already.
cd "$work/root"
find . | sort > "$work/files"
tar -cf - --no-mac-metadata --no-xattrs --no-acls --format odc --uid 0 --gid 0 --no-recursion -T "$work/files" |
  gzip -9n > "$work/part/zex.pkg/Payload"
cd "$work"
# What the system keeps about the installed files: the same list, and root owns them.
mkbom root own.bom
lsbom own.bom | awk -F '\t' 'BEGIN { OFS = "\t" } $1 !~ /\/\._/ { $3 = "0/0"; print }' > bom.txt
mkbom -i bom.txt part/zex.pkg/Bom
cat > part/zex.pkg/PackageInfo << END
<?xml version="1.0" encoding="utf-8"?>
<pkg-info format-version="2" identifier="com.zex-lang.zex" version="$version" install-location="/" auth="root">
    <payload numberOfFiles="$(($(wc -l < files)))" installKBytes="$(du -sk root | cut -f 1)"/>
</pkg-info>
END
pkgutil --flatten part/zex.pkg made/zex.pkg

tested=$(sw_vers -productVersion)
fill() { sed -e "s/@VERSION@/$version/g" -e "s/@MINOS@/$minos/g" -e "s/@TESTED@/$tested/g" "$here/pkg-macos/$1" > "$2"; }
fill distribution.xml distribution.xml
for f in welcome.html conclusion.html; do fill "$f" "texts/$f"; done
cp root/usr/local/zex/LICENSE texts/LICENSE.txt
productbuild --quiet --distribution distribution.xml --resources texts --package-path made "$name.pkg"
shasum -a 256 "$name.pkg" > "$name.pkg.sha256"
python3 "$here/test-package.py" --pkg "$name.pkg" "$from/$archive" || die "this is not an installer of $archive, see above"
mv "$name.pkg" "$name.pkg.sha256" "$out/"
echo "$out/$name.pkg"
cat "$out/$name.pkg.sha256"
