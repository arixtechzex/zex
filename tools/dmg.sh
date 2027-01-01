#!/bin/bash
# tools/dmg.sh <zex-<version>-macos-arm64.tar.gz> <out.dmg>
#
# Makes the disk image of macOS from a package that tools/package.sh made, and <out.dmg>.sha256 beside it. The
# package is checked against its own `.sha256` first and is not changed. In the image: the folder of the package as it
# is in the archive, install.sh, `Install Zex.command` (which runs install.sh on that folder) and `READ ME.txt`.
# It signs nothing, asks Apple for nothing and opens no window. Two runs give the same files in the image, but not the
# same image: hdiutil writes times and identifiers of its own into it.
set -euo pipefail
umask 022
export LC_ALL=C COPYFILE_DISABLE=1
PATH=/usr/bin:/bin:/usr/sbin:/sbin # the tools of the system, not others of the same name

die() { echo "dmg: $1" >&2; exit 1; }
[ $# = 2 ] || { echo "usage: tools/dmg.sh <zex-<version>-macos-arm64.tar.gz> <out.dmg>" >&2; exit 2; }
[ "$(uname -s)" = Darwin ] || die "only macOS has hdiutil"
here=$(cd "$(dirname "$0")" && pwd)
archive=$(basename "$1")
from=$(cd "$(dirname "$1")" && pwd)
image=$(basename "$2")
out=$(cd "$(dirname "$2")" && pwd)

[[ $archive =~ ^zex-([0-9][0-9A-Za-z.-]*)-macos-arm64\.tar\.gz$ ]] || die "not the name of a package for macOS: $archive"
version=${BASH_REMATCH[1]}
name=${archive%.tar.gz}
volume="Zex $version"
[[ $image == *.dmg ]] || die "the name of the image must end in .dmg: $image"
[ -f "$from/$archive.sha256" ] || die "there is no $archive.sha256 beside the package"
[ "$(sed 's/^[0-9a-f]\{64\} [ *]//' "$from/$archive.sha256")" = "$archive" ] || die "$archive.sha256 is not about $archive"
(cd "$from" && shasum -a 256 -c "$archive.sha256") || die "the package does not match its .sha256"

work=$(mktemp -d)
trap 'rm -rf -- "${work:?}"' EXIT
root=$work/root
mkdir "$root"
tar -xzf "$from/$archive" -C "$root"
[ "$(ls "$root")" = "$name" ] && [ -f "$root/$name/zex" ] || die "$archive does not hold one folder $name with zex in it"

install -m 755 "$here/install.sh" "$root/install.sh"
cat > "$root/Install Zex.command" << END
#!/bin/sh
# Installs Zex from this disk image for the current user. It needs no network and no administrator.
here=\$(cd "\$(dirname "\$0")" && pwd) || exit 1
exec sh "\$here/install.sh" --from "\$here/$name"
END
chmod 755 "$root/Install Zex.command"
cat > "$root/READ ME.txt" << END
Zex $version, a preview, for macOS on Apple silicon

"Install Zex.command" installs Zex for you alone, without a password:
  ~/.local/share/zex/$name/   the package
  ~/.local/bin/zex   a link to the program in it
It prints what to add to your PATH, if that is needed. To build programs you also need the Command Line Tools
of Apple. If they are missing, it opens the window of macOS that installs them, and waits. By hand:
  xcode-select --install

This build is not signed with Apple, so macOS blocks it at first. If you trust the place where you got it, do one of
these:
  - Right-click "Install Zex.command", choose Open, and confirm.
  - If macOS offers no Open there (macOS 15 and newer): try to open it once, then go to System Settings, Privacy &
    Security, and choose Open Anyway.
  - Or open Terminal and run
      sh "/Volumes/$volume/install.sh" --from "/Volumes/$volume/$name"
  - Or remove the download mark from the disk image before you open it:
      xattr -d com.apple.quarantine ~/Downloads/$image
The installer removes that mark from the programs that it installs, and from nothing else.

To remove Zex, run
  sh "/Volumes/$volume/install.sh" --version $version --uninstall
or delete the two things named above. The folder ~/.zex is the cache of zex; delete it too if you want.

The guide is GETTING-STARTED.md in the folder $name.
END
# One time for all that is not from the archive: that of the package.
touch -r "$root/$name" "$root/install.sh" "$root/Install Zex.command" "$root/READ ME.txt" "$root"

hdiutil create -quiet -srcfolder "$root" -volname "$volume" -fs HFS+ -format UDZO "$work/$image"
hdiutil verify -quiet "$work/$image"
(cd "$work" && shasum -a 256 "$image" > "$image.sha256")
mv "$work/$image" "$work/$image.sha256" "$out/"
echo "$out/$image"
cat "$out/$image.sha256"
