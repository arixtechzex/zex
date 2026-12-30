#!/bin/sh
# Installs Zex for the current user. No sudo, and no file outside these two places:
#   ~/.local/share/zex/zex-<version>-<platform>/   the package
#   ~/.local/bin/zex                               a link to the program in it
#
#   curl -fsSL https://zex-lang.com/install.sh | sh
#   curl -fsSL https://zex-lang.com/install.sh | sh -s -- --help
#
# Down to the last line there are only definitions, so a download that was cut off runs nothing.

repo=https://github.com/arixtechzex/zex

usage() {
    cat << 'END'
usage: install.sh [options]
  --version <v>     the version to install or remove (default: 0.1.0)
  --dir <path>      where packages go (default: ~/.local/share/zex)
  --bin-dir <path>  where the link `zex` goes (default: ~/.local/bin)
  --from <folder>   install from an unpacked package; downloads nothing
  --uninstall       remove that version, and the link if it leads to it
  --help            print this
Environment: ZEX_VERSION, ZEX_INSTALL_DIR and ZEX_BIN_DIR stand for the first three options.
ZEX_RELEASES_URL is a mirror; the files are looked for in <url>/v<version>/.
Installing a version that is already there replaces its whole folder.
END
}

die() {
    printf 'zex install: %s\n' "$*" >&2
    exit 1
}

bad_usage() {
    printf 'zex install: %s\n' "$*" >&2
    usage >&2
    exit 2
}

have() { command -v "$1" > /dev/null 2>&1; }

# Sets $platform.
find_platform() {
    os=$(uname -s)
    cpu=$(uname -m)
    # A shell that runs under Rosetta says x86_64 on Apple silicon.
    if [ "$os/$cpu" = Darwin/x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2> /dev/null)" = 1 ]; then
        cpu=arm64
    fi
    case $os/$cpu in
        Darwin/arm64) platform=macos-arm64 ;;
        Linux/x86_64) platform=linux-x64 ;;
        Darwin/* | Linux/*) die "there is no package for $os on $cpu yet. Build Zex from source: $repo" ;;
        MINGW* | MSYS* | CYGWIN*) die "there is no package for Windows yet." ;;
        *) die "there is no package for $os on $cpu yet." ;;
    esac
}

# Zex for Linux needs glibc 2.34 or newer.
check_glibc() {
    glibc=$(getconf GNU_LIBC_VERSION 2> /dev/null) || glibc=
    glibc=${glibc#glibc }
    major=${glibc%%.*}
    minor=${glibc#*.}
    minor=${minor%%[!0-9]*}
    case $major in
        '' | *[!0-9]*) die "Zex needs glibc 2.34 or newer, and this system does not seem to have glibc. Nothing was installed." ;;
    esac
    if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "${minor:-0}" -lt 34 ]; }; then
        die "Zex needs glibc 2.34 or newer, and this system has $glibc. Nothing was installed."
    fi
}

# download <url> <file>
download() {
    case $1 in
        https://*) schemes='=https' ;;
        http://*) schemes='=http,https' ;; # only by ZEX_RELEASES_URL
        *) die "not an http or https address: $1" ;;
    esac
    if have curl; then
        curl -fsSL --proto "$schemes" --proto-redir "$schemes" -o "$2" "$1"
    elif have wget; then
        wget -q -O "$2" "$1"
    else
        die "this needs curl or wget, and neither was found."
    fi || die "could not download $1. Nothing was installed."
}

# Leaves the checked archive and the list of what is in it in $tmp.
fetch_archive() {
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/zex-install.XXXXXX")
    printf 'Downloading %s\n' "$url/$archive"
    download "$url/$archive.sha256" "$tmp/$archive.sha256"
    download "$url/$archive" "$tmp/$archive"

    # The file must have one line, about this archive and no other.
    if [ "$(sed 's/^[0-9a-f]\{64\} [ *]//' "$tmp/$archive.sha256")" != "$archive" ]; then
        die "$archive.sha256 is not a checksum of $archive. Nothing was installed."
    fi
    if have shasum; then
        (cd "$tmp" && shasum -a 256 -c "$archive.sha256" > /dev/null)
    elif have sha256sum; then
        (cd "$tmp" && sha256sum -c "$archive.sha256" > /dev/null)
    else
        die "this needs shasum or sha256sum to check the download, and neither was found. Nothing was installed."
    fi || die "the checksum of $archive is wrong: the download is damaged or was changed. Nothing was installed."

    # Only files and folders, all of them inside the one folder $name.
    tar -tzf "$tmp/$archive" > "$tmp/names" || die "cannot read $archive. Nothing was installed."
    tar -tvzf "$tmp/$archive" > "$tmp/kinds" || die "cannot read $archive. Nothing was installed."
    while IFS= read -r entry; do
        case $entry in
            *..*) die "$archive has an entry with '..': $entry. Nothing was installed." ;;
            "$name" | "$name"/*) ;;
            *) die "$archive has an entry outside $name/: $entry. Nothing was installed." ;;
        esac
    done < "$tmp/names"
    if grep -q '^[^d-]' "$tmp/kinds"; then
        die "$archive has a link or a special file in it. Nothing was installed."
    fi
}

# Runs on every exit. Each of the three names is empty until the script has made what it stands for.
cleanup() {
    [ -z "$tmp" ] || rm -rf -- "${tmp:?}"
    [ -z "$new_link" ] || rm -f -- "${new_link:?}"
    [ -n "$stage" ] || return 0
    # Stopped between the two `mv` of a replacement: put the old folder back.
    if [ -d "$stage/old" ] && [ ! -e "$dest" ] && ! mv "$stage/old" "$dest"; then
        printf 'zex install: the version that was installed before is now in %s\n' "$stage/old" >&2
        return 0
    fi
    rm -rf -- "${stage:?}"
}

# Is $dest, if it is there at all, a folder that this script may remove?
check_dest() {
    if [ -L "$dest" ] || { [ -e "$dest" ] && [ ! -f "$dest/zex" ]; }; then
        die "$dest is there, but it is not a Zex package. Move it away first."
    fi
}

uninstall() {
    check_dest
    found=
    if [ -L "$link" ] && [ "$(readlink "$link")" = "$dest/zex" ]; then
        rm -f -- "${link:?}"
        printf 'Removed %s\n' "$link"
        found=1
    fi
    if [ -d "$dest" ]; then
        rm -rf -- "${dest:?}"
        printf 'Removed %s\n' "$dest"
        found=1
    fi
    if [ -z "$found" ]; then
        printf 'Zex %s is not installed in %s\n' "$version" "$root"
        return 0
    fi
    rmdir "$root" 2> /dev/null || : # only if nothing else is in it
    if [ -n "${HOME:-}" ] && [ -d "$HOME/.zex" ]; then
        printf 'The cache of zex is still in %s; you can delete it.\n' "$HOME/.zex"
    fi
}

install_zex() {
    [ "$platform" != linux-x64 ] || check_glibc
    check_dest
    if [ -L "$link" ]; then
        case $(readlink "$link") in
            "$root"/zex-*/zex) ;;
            *) die "$link leads to another zex. Remove it first, or choose another place with --bin-dir." ;;
        esac
    elif [ -e "$link" ]; then
        die "$link is there, and this script did not make it. Remove it first, or choose another place with --bin-dir."
    fi

    [ -n "$from" ] || fetch_archive

    # Everything is made ready beside $dest, so that only `mv` is left to do.
    mkdir -p "$root" "$bin"
    stage=$(mktemp -d "$root/.install.XXXXXX")
    if [ -n "$from" ]; then
        cp -R "$from" "$stage/$name"
    else
        tar -xzof "$tmp/$archive" -C "$stage"
    fi
    # macOS marks what came from a browser, and would block this program, which is not signed with Apple.
    if [ "$platform" = macos-arm64 ] && xattr -p com.apple.quarantine "$stage/$name/zex" > /dev/null 2>&1; then
        xattr -d com.apple.quarantine "$stage/$name/zex"
        printf 'Removed the download mark of macOS (com.apple.quarantine) from the installed zex.\n'
    fi
    says=$("$stage/$name/zex" --version < /dev/null) || die "the new zex does not start on this system. Nothing was installed."
    [ "$says" = "zex $version" ] || die "the package says '$says', not 'zex $version'. Nothing was installed."

    if [ -d "$dest" ]; then
        mv "$dest" "$stage/old"
    fi
    mv "$stage/$name" "$dest"
    new_link=$bin/.zex-link.$$
    ln -s "$dest/zex" "$new_link"
    mv -f "$new_link" "$link"

    printf 'Installed %s\n' "$dest"
    printf 'Linked    %s\n' "$link"
    "$link" --version < /dev/null
    case :$PATH: in
        *:"$bin":*) ;;
        *)
            # shellcheck disable=SC2016 # $PATH is for the reader's shell
            printf '%s is not on your PATH. Add this line to ~/.zshrc or ~/.bashrc:\n  export PATH="%s:$PATH"\n' "$bin" "$bin"
            ;;
    esac
    if [ "$platform" = macos-arm64 ]; then
        # /usr/bin/cc is always there on macOS; without the tools it only opens a window.
        xcode-select -p > /dev/null 2>&1 ||
            printf 'No C compiler was found, and zex build and zex run need one. To get it: xcode-select --install\n'
    elif ! have cc && ! have gcc && ! have clang; then
        printf 'No C compiler was found, and zex build and zex run need one: install gcc or clang from your distribution.\n'
    fi
}

main() {
    set -eu
    umask 022
    export LC_ALL=C
    tmp='' stage='' new_link='' from='' action=install
    version=${ZEX_VERSION:-0.1.0}
    root=${ZEX_INSTALL_DIR:-}
    bin=${ZEX_BIN_DIR:-}

    while [ $# -gt 0 ]; do
        case $1 in
            --help)
                usage
                exit 0
                ;;
            --uninstall)
                action=uninstall
                shift
                continue
                ;;
            --version | --dir | --bin-dir | --from) [ -n "${2:-}" ] || bad_usage "$1 needs a value" ;;
            *) bad_usage "unknown option: $1" ;;
        esac
        case $1 in
            --version) version=$2 ;;
            --dir) root=$2 ;;
            --bin-dir) bin=$2 ;;
            --from) from=${2%/} ;;
        esac
        shift 2
    done
    [ -z "$from" ] || [ $action = install ] || bad_usage "--from and --uninstall do not go together"

    find_platform
    if [ -n "$from" ]; then
        # The name of the folder says which version it is.
        name=${from##*/}
        version=${name#zex-}
        version=${version%-"$platform"}
        if [ "$name" != "zex-$version-$platform" ] || [ -L "$from" ] || [ ! -f "$from/zex" ]; then
            die "$from is not an unpacked package zex-<version>-$platform."
        fi
    fi
    version=${version#v}
    case $version in
        [0-9]*) ;;
        *) die "not a version: $version" ;;
    esac
    case $version in
        *[!0-9A-Za-z.-]* | *..*) die "not a version: $version" ;;
    esac

    if [ -z "$root" ] || [ -z "$bin" ]; then
        [ -n "${HOME:-}" ] || die "HOME is not set. Set it, or give both --dir and --bin-dir."
    fi
    root=${root:-$HOME/.local/share/zex}
    bin=${bin:-$HOME/.local/bin}
    case $root in /*) ;; *) root=$PWD/$root ;; esac
    case $bin in /*) ;; *) bin=$PWD/$bin ;; esac
    root=${root%/}
    bin=${bin%/}
    name=zex-$version-$platform
    dest=$root/$name
    link=$bin/zex
    archive=$name.tar.gz
    url=${ZEX_RELEASES_URL:-$repo/releases/download}
    url=${url%/}/v$version

    trap cleanup EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    if [ $action = uninstall ]; then uninstall; else install_zex; fi
}

{ main "$@"; }
