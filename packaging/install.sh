#!/bin/sh
# Builds PawShell and installs it as an X11 session for the display
# manager (GDM, LightDM, SDDM): PawShell appears in the login screen's
# session list (GDM: the gear button).
#
#   packaging/install.sh             build, then install to /usr/local (asks
#                                    for root through sudo, doas or su)
#   PREFIX=$HOME/.local packaging/install.sh --no-session
#                                    binaries only, no root (start with
#                                    `startx ~/.local/bin/pawshell-session`)
#   packaging/install.sh --uninstall
#   packaging/install.sh --prebuilt  no build: target/release/pawshell is
#                                    there (the Linux installer's archive)
#   DESTDIR=/tmp/stage packaging/install.sh --prebuilt
#                                    into a staging root, for a package
#
# Portable sh and POSIX tools only: the same script on Linux and the BSDs
# (whose install(1) has no GNU -D, and whose sed -i takes an argument).
set -eu

# --prebuilt, wherever it is; the other option stays first.
prebuilt=
for arg in "$@"; do
    shift
    if [ "$arg" = --prebuilt ]; then
        prebuilt=1
    else
        set -- "$@" "$arg"
    fi
done

cd "$(dirname "$0")/.."
os=$(uname -s)
PREFIX=${PREFIX:-/usr/local}
DESTDIR=${DESTDIR:-}
# Display managers look for sessions here: under /usr on Linux (not under
# /usr/local), under the packages' /usr/local on the BSDs.
case "$os" in
    Linux) SESSIONS=${SESSIONS:-/usr/share/xsessions} ;;
    *) SESSIONS=${SESSIONS:-/usr/local/share/xsessions} ;;
esac
# The user's systemd looks for units in $PREFIX/lib/systemd/user for /usr
# and /usr/local, in ~/.local/share/systemd/user for a home prefix. Only
# where there is systemd.
units=
if [ "$os" = Linux ]; then
    case "$PREFIX" in
        "$HOME"/*) units=${UNITS:-$PREFIX/share/systemd/user} ;;
        *) units=${UNITS:-$PREFIX/lib/systemd/user} ;;
    esac
fi

# Root for what the user cannot write: sudo, doas (the BSDs' usual), or su.
as_root() {
    if [ "$(id -u)" = 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    elif command -v doas >/dev/null 2>&1; then
        doas "$@"
    else
        # One command line for su, each word quoted.
        line=
        for word in "$@"; do
            line="$line '$(printf '%s' "$word" | sed "s/'/'\\\\''/g")'"
        done
        echo "Root password for: $*" >&2
        su root -c "$line"
    fi
}

# Runs a command as root when `path` (or the folder it would go in, or
# that folder's parent...) is not writable by the user.
for_path() {
    dir=$1
    shift
    while [ ! -e "$dir" ]; do
        dir=$(dirname "$dir")
    done
    if [ -w "$dir" ]; then
        "$@"
    else
        as_root "$@"
    fi
}

# put MODE SOURCE TARGET: one file, with the folders to it.
put() {
    target="$DESTDIR$3"
    for_path "$target" install -d "$(dirname "$target")"
    for_path "$target" install -m "$1" "$2" "$target"
}

# gone TARGET...: removes files or folders.
gone() {
    for target in "$@"; do
        target="$DESTDIR$target"
        [ -e "$target" ] || continue
        for_path "$target" rm -rf "$target"
    done
}

share="$PREFIX/share/pawshell"

case "${1:-}" in
    --uninstall)
        gone "$PREFIX/bin/pawshell" "$PREFIX/bin/pawshell-session" "$share" \
            "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf" \
            "$SESSIONS/pawshell.desktop"
        [ -n "$units" ] && gone "$units/pawshell-session.target"
        echo "PawShell removed."
        exit 0
        ;;
esac

if [ -z "$prebuilt" ]; then
    cargo build --release -p paw-shell
fi

put 755 target/release/pawshell "$PREFIX/bin/pawshell"
put 755 packaging/pawshell-session "$PREFIX/bin/pawshell-session"
# What the session gives the window manager and the compositor.
put 644 packaging/picom.conf "$share/picom.conf"
put 644 packaging/openbox/rc.xml "$share/openbox/rc.xml"
for file in packaging/openbox/themes/*/openbox-3/*; do
    put 644 "$file" "$share/openbox/${file#packaging/openbox/}"
done
# The session's portal backends (found through XDG_DATA_DIRS, which holds
# $PREFIX/share), and its systemd target where there is systemd.
put 644 packaging/xdg-desktop-portal/pawshell-portals.conf \
    "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf"
if [ -n "$units" ]; then
    put 644 packaging/systemd/pawshell-session.target "$units/pawshell-session.target"
fi
if [ "${1:-}" != --no-session ]; then
    # The session entry runs pawshell-session from PATH; outside the usual
    # PATH, name it in full.
    case ":/usr/local/bin:/usr/bin:/bin:" in
        *":$PREFIX/bin:"*) exec_line="pawshell-session" ;;
        *) exec_line="$PREFIX/bin/pawshell-session" ;;
    esac
    tmp=$(mktemp)
    sed "s|^Exec=.*|Exec=$exec_line|; s|^TryExec=.*|TryExec=$exec_line|" \
        packaging/xsessions/pawshell.desktop >"$tmp"
    put 644 "$tmp" "$SESSIONS/pawshell.desktop"
    rm -f "$tmp"
fi

echo "Installed to $DESTDIR$PREFIX/bin."
[ -n "$DESTDIR" ] && exit 0
command -v openbox >/dev/null 2>&1 ||
    echo "Note: no window manager found; install openbox (or set PAWSHELL_WM)."
command -v picom >/dev/null 2>&1 ||
    echo "Note: install picom: rounded, see-through menus, dock and windows."
exit 0
