#!/bin/sh
# PawShell for Linux (X11): an installer that is also a zip archive.
# This script, then the archive: `unzip` and archive managers open the file
# as it is. Built by `cargo xtask dist`.
#
#   sh @NAME@.run                    install to /usr/local (asks sudo) as an
#                                    X11 session for the display manager
#   PREFIX=$HOME/.local sh @NAME@.run --no-session
#                                    binaries only, no root
#   sh @NAME@.run --uninstall
#   sh @NAME@.run --extract [DIR]    only unpack (to ./@NAME@)
#   unzip @NAME@.run                 the same, without this script
#
# Inside: the prebuilt `pawshell` and `packaging/`, whose install.sh does
# the installing (what `cargo xtask install` runs from the sources).
set -eu

self=$0
unpack() {
    if command -v unzip >/dev/null 2>&1; then
        unzip -qo "$self" -d "$1"
    elif command -v bsdtar >/dev/null 2>&1; then
        bsdtar -xf "$self" -C "$1"
    elif command -v python3 >/dev/null 2>&1; then
        python3 -m zipfile -e "$self" "$1"
    else
        echo "Needs unzip, bsdtar or python3 to unpack." >&2
        exit 1
    fi
}

case "${1:-}" in
    --extract)
        dir=${2:-@NAME@}
        mkdir -p "$dir"
        unpack "$dir"
        echo "Unpacked to $dir."
        exit 0
        ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
unpack "$tmp"
sh "$tmp/packaging/install.sh" --prebuilt "$@"
exit 0
# The zip archive follows.
