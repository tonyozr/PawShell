#!/bin/sh
# Builds PawShell and installs it as an X11 session for the display
# manager (GDM, LightDM, SDDM): PawShell appears in the login screen's
# session list (GDM: the gear button).
#
#   packaging/install.sh             build, then install to /usr/local (asks sudo)
#   PREFIX=$HOME/.local packaging/install.sh --no-session
#                                    binaries only, no root (start with
#                                    `startx ~/.local/bin/pawshell-session`)
#   packaging/install.sh --uninstall
#   packaging/install.sh --prebuilt  no build: target/release/pawshell is
#                                    there (the Linux installer's archive)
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
PREFIX=${PREFIX:-/usr/local}
# Display managers look for sessions here (not under /usr/local).
SESSIONS=${SESSIONS:-/usr/share/xsessions}
# The user's systemd looks for units in $PREFIX/lib/systemd/user for /usr
# and /usr/local, in ~/.local/share/systemd/user for a home prefix.
case "$PREFIX" in
    "$HOME"/*) UNITS=${UNITS:-$PREFIX/share/systemd/user} ;;
    *) UNITS=${UNITS:-$PREFIX/lib/systemd/user} ;;
esac

sudo_if_needed() {
    if [ -w "$1" ] || { [ ! -e "$1" ] && [ -w "$(dirname "$1")" ]; }; then
        shift
        "$@"
    else
        shift
        sudo "$@"
    fi
}

case "${1:-}" in
    --uninstall)
        sudo_if_needed "$PREFIX/bin" rm -f "$PREFIX/bin/pawshell" "$PREFIX/bin/pawshell-session"
        sudo_if_needed "$PREFIX/share" rm -rf "$PREFIX/share/pawshell"
        sudo_if_needed "$PREFIX/share" rm -f "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf"
        sudo_if_needed "$UNITS" rm -f "$UNITS/pawshell-session.target"
        sudo_if_needed "$SESSIONS" rm -f "$SESSIONS/pawshell.desktop"
        echo "PawShell removed."
        exit 0
        ;;
esac

if [ -z "$prebuilt" ]; then
    cargo build --release -p paw-shell
fi

sudo_if_needed "$PREFIX/bin" install -Dm755 target/release/pawshell "$PREFIX/bin/pawshell"
sudo_if_needed "$PREFIX/bin" install -Dm755 packaging/pawshell-session "$PREFIX/bin/pawshell-session"
# What the session gives the window manager and the compositor.
share="$PREFIX/share/pawshell"
sudo_if_needed "$PREFIX/share" install -Dm644 packaging/picom.conf "$share/picom.conf"
sudo_if_needed "$PREFIX/share" install -Dm644 packaging/openbox/rc.xml "$share/openbox/rc.xml"
for file in packaging/openbox/themes/*/openbox-3/*; do
    sudo_if_needed "$PREFIX/share" install -Dm644 "$file" "$share/openbox/${file#packaging/openbox/}"
done
# The session's systemd target, and its portal backends (found through
# XDG_DATA_DIRS, which holds $PREFIX/share).
sudo_if_needed "$UNITS" install -Dm644 packaging/systemd/pawshell-session.target \
    "$UNITS/pawshell-session.target"
sudo_if_needed "$PREFIX/share" install -Dm644 packaging/xdg-desktop-portal/pawshell-portals.conf \
    "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf"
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
    sudo_if_needed "$SESSIONS" install -Dm644 "$tmp" "$SESSIONS/pawshell.desktop"
    rm -f "$tmp"
fi

echo "Installed to $PREFIX/bin."
command -v openbox >/dev/null 2>&1 ||
    echo "Note: no window manager found; install openbox (or set PAWSHELL_WM)."
command -v picom >/dev/null 2>&1 ||
    echo "Note: install picom: rounded, see-through menus, dock and windows."
