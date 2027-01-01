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
site=https://zex-lang.com

usage() {
    cat << 'END'
usage: install.sh [options]
  --version <v>     the version to install or remove (default: 0.2.1)
  --line <x.y>      install the newest version that starts with these two numbers
  --dir <path>      where packages go (default: ~/.local/share/zex)
  --bin-dir <path>  where the link `zex` goes (default: ~/.local/bin)
  --from <folder>   install from an unpacked package; downloads nothing
  --no-tools        on macOS: do not offer to install the Command Line Tools if they are missing
  --uninstall       remove that version, and the link if it leads to it
  --print-versions  print the versions there are
  --help            print this
Environment: ZEX_VERSION, ZEX_INSTALL_DIR and ZEX_BIN_DIR stand for the first three options.
ZEX_RELEASES_URL is a mirror; the files are looked for in <url>/v<version>/, and the list of versions is
<url>/versions.txt.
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

# Leaves the list of versions in $tmp/versions: one a line, and nothing else.
fetch_versions() {
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/zex-install.XXXXXX")
    from_list=${ZEX_RELEASES_URL:-$site}
    from_list=${from_list%/}/versions.txt
    download "$from_list" "$tmp/versions"
    if [ ! -s "$tmp/versions" ] || [ "$(tr -d '0-9.\n' < "$tmp/versions" | wc -c)" -ne 0 ] ||
        grep -Eqv '^[0-9]{1,9}([.][0-9]{1,9}){1,7}$' "$tmp/versions"; then
        die "$from_list is not a list of versions. Nothing was installed."
    fi
}

# newest_of <line>: the newest version in the list that starts with these two numbers, or nothing.
newest_of() {
    grep -E "^${1%.*}[.]${1#*.}([.]|\$)" "$tmp/versions" |
        sort -t . -k 1,1n -k 2,2n -k 3,3n -k 4,4n -k 5,5n -k 6,6n -k 7,7n -k 8,8n | tail -n 1
}

# Leaves the checked archive and the list of what is in it in $tmp.
fetch_archive() {
    [ -n "$tmp" ] || tmp=$(mktemp -d "${TMPDIR:-/tmp}/zex-install.XXXXXX")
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

    # Only files and folders, all of them inside the one folder $name, and the links of $links.
    tar -tzf "$tmp/$archive" > "$tmp/names" || die "cannot read $archive. Nothing was installed."
    tar -tvzf "$tmp/$archive" > "$tmp/kinds" || die "cannot read $archive. Nothing was installed."
    while IFS= read -r entry; do
        case $entry in
            *..*) die "$archive has an entry with '..': $entry. Nothing was installed." ;;
            "$name" | "$name"/*) ;;
            *) die "$archive has an entry outside $name/: $entry. Nothing was installed." ;;
        esac
    done < "$tmp/names"
    # The two lists name the same entries in the same order. A line about a link ends with its name and its target, and
    # either can be made to look like the end of another line, so the name is taken from the other list, and there may be
    # one arrow only.
    while IFS= read -r entry <&3 && IFS= read -r line <&4; do
        case $line in
            [d-]*) continue ;;
            l*) to=$(target_of "$entry") ;;
            *) to= ;;
        esac
        before=${line%" $entry -> $to"}
        case $to:$before in
            :* | *:"$line" | *' -> '*)
                die "$archive has a link or a special file in it that does not belong there. Nothing was installed."
                ;;
        esac
    done 3< "$tmp/names" 4< "$tmp/kinds"
    [ "$(grep -c '' "$tmp/names")" = "$(grep -c '' "$tmp/kinds")" ] || die "cannot read $archive. Nothing was installed."
}

# The other commands of a package are links to one of its two programs, which looks at the name it was started by.
links='zex-interp=zex zex-fmt=zex zex-pkg=zex zex-bindgen=zex-lsp'

# target_of <entry of the archive>: where it must lead, if it is one of those links.
target_of() {
    for other in $links; do
        [ "$1" != "$name/${other%=*}" ] || printf '%s' "${other#*=}"
    done
}

# Makes the links that the unpacked package lacks. zex 0.1 is one program and does not know those names.
make_links() {
    case $version in 0.[01] | 0.[01].*) return 0 ;; esac
    if [ -L "$stage/$name/zex-lsp" ] || [ ! -f "$stage/$name/zex-lsp" ]; then
        die "the package has no zex-lsp. Nothing was installed."
    fi
    for other in $links; do
        to=${other#*=}
        other=$stage/$name/${other%=*}
        if [ -L "$other" ] && [ "$(readlink "$other")" = "$to" ]; then
            continue
        elif [ -L "$other" ] || [ -e "$other" ]; then
            die "${other##*/} in the package is not a link to $to. Nothing was installed."
        fi
        ln -s "$to" "$other"
    done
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

# Is there a C compiler on this Mac? /usr/bin/cc is always there: without the tools it only opens a window.
cc_runs() {
    case $(command -v cc) in
        '') return 1 ;;
        /usr/bin/cc) xcode-select -p > /dev/null 2>&1 || return 1 ;;
    esac
    cc --version > /dev/null 2>&1
}

# Is someone at this Mac to answer a window? With `curl | sh` the input is this script, so ask for the terminal.
someone_here() {
    [ -t 1 ] && [ -t 2 ] && [ -z "${CI:-}${SSH_CONNECTION:-}${SSH_TTY:-}" ] && (: < /dev/tty) 2> /dev/null
}

# The C compiler of macOS comes with the Command Line Tools, which only Apple may hand out. Zex is installed by now
# and stays, whatever happens here.
get_tools() {
    how='To get it: xcode-select --install'
    if [ -n "$no_tools" ] || ! someone_here; then
        printf 'No C compiler was found, and zex build and zex run need one. %s\n' "$how"
        return 0
    fi
    printf 'Zex needs a C compiler to build programs. It comes with the Command Line Tools of Apple, which are not installed.\n'
    printf 'A window of Apple that offers to install them opens now. Choose Install there.\n'
    if ! xcode-select --install > /dev/null 2>&1; then
        printf 'The window could not be opened. %s\n' "$how"
        return 0
    fi
    printf 'Waiting until they are installed, for 30 minutes at most. Press Ctrl-C to stop waiting; Zex stays installed.\n'
    trap 'printf "\nStopped waiting. Zex is installed; zex build works once the Command Line Tools are, too.\n"; exit 130' INT
    left=360
    until cc_runs; do
        if [ "$left" -eq 0 ]; then
            printf 'There is still no C compiler. Zex is installed; zex build works once the Command Line Tools are, too.\n%s\n' "$how"
            return 0
        fi
        left=$((left - 1))
        sleep 5
    done
    printf 'The C compiler is ready.\n'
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
    make_links
    # macOS marks what came from a browser, and would block these programs, which are not signed with Apple. One that
    # zex starts would wait for the answer to a window.
    if [ "$platform" = macos-arm64 ]; then
        marked=
        for program in "$stage/$name"/zex*; do
            if xattr -p com.apple.quarantine "$program" > /dev/null 2>&1; then
                xattr -d com.apple.quarantine "$program"
                marked=yes
            fi
        done
        [ -z "$marked" ] || printf 'Removed the download mark of macOS (com.apple.quarantine) from the installed zex.\n'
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
        *:"$bin":* | *:"$bin/":*) ;;
        *)
            # shellcheck disable=SC2016 # $PATH is for the reader's shell
            printf '%s is not on your PATH. Add this line to ~/.zshrc or ~/.bashrc:\n  export PATH="%s:$PATH"\n' "$bin" "$bin"
            ;;
    esac
    if [ "$platform" = macos-arm64 ]; then
        cc_runs || get_tools
    elif ! have cc && ! have gcc && ! have clang; then
        printf 'No C compiler was found, and zex build and zex run need one: install gcc or clang from your distribution.\n'
    fi
}

main() {
    set -eu
    umask 022
    export LC_ALL=C
    tmp='' stage='' new_link='' from='' no_tools='' action=install of_line='' given=''
    version=${ZEX_VERSION:-0.2.1}
    root=${ZEX_INSTALL_DIR:-}
    bin=${ZEX_BIN_DIR:-}

    while [ $# -gt 0 ]; do
        case $1 in
            --help)
                usage
                exit 0
                ;;
            --uninstall)
                [ $action != print ] || bad_usage "--uninstall and --print-versions do not go together"
                action=uninstall
                shift
                continue
                ;;
            --print-versions)
                [ $action != uninstall ] || bad_usage "--uninstall and --print-versions do not go together"
                action=print
                shift
                continue
                ;;
            --no-tools)
                no_tools=1
                shift
                continue
                ;;
            --version | --line | --dir | --bin-dir | --from) [ -n "${2:-}" ] || bad_usage "$1 needs a value" ;;
            *) bad_usage "unknown option: $1" ;;
        esac
        case $1 in
            --version) version=$2 given=1 ;;
            --line) of_line=$2 ;;
            --dir) root=$2 ;;
            --bin-dir) bin=$2 ;;
            --from) from=${2%/} ;;
        esac
        shift 2
    done
    [ -z "$from" ] || [ $action != uninstall ] || bad_usage "--from and --uninstall do not go together"
    if [ -n "$of_line" ]; then
        [ -z "$given$from" ] && [ $action = install ] || bad_usage "--line goes with none of --version, --from, --uninstall and --print-versions"
        case $of_line in
            *[!0-9.]* | .* | *. | *.*.*) bad_usage "--line takes two numbers, such as 0.2" ;;
            *.*) ;;
            *) bad_usage "--line takes two numbers, such as 0.2" ;;
        esac
    fi

    trap cleanup EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    if [ $action = print ]; then
        fetch_versions
        cat "$tmp/versions"
        exit 0
    fi
    find_platform
    if [ -n "$of_line" ]; then
        fetch_versions
        version=$(newest_of "$of_line")
        [ -n "$version" ] || die "there is no version of $of_line. Nothing was installed."
    fi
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

    if [ $action = uninstall ]; then uninstall; else install_zex; fi
}

{ main "$@"; }
