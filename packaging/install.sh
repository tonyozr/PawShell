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
# Also as a Wayland session ("PawShell (Wayland)"), where the
# libraries its compositor is built with are there.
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
WAYLAND_SESSIONS=${WAYLAND_SESSIONS:-$(dirname "$SESSIONS")/wayland-sessions}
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

# put MODE SOURCE TARGET: one file, with the folders to it. Run by whoever
# may write there: the user, or this script again as root (below).
put() {
    target="$DESTDIR$3"
    install -d "$(dirname "$target")"
    install -m "$1" "$2" "$target"
}

# gone TARGET...: removes files or folders.
gone() {
    for target in "$@"; do
        target="$DESTDIR$target"
        [ -e "$target" ] || continue
        rm -rf "$target"
    done
}

share="$PREFIX/share/pawshell"
action=install
[ "${1:-}" = --uninstall ] && action=uninstall

# A PawShell installed as a package (pkg(8) on the BSDs) is pkg's: files
# written over it no longer match what pkg recorded, and `pkg delete`
# would remove ours. The package is replaced the package way.
if [ -z "$DESTDIR" ] && command -v pkg >/dev/null 2>&1 &&
    pkg info -e pawshell 2>/dev/null; then
    echo "PawShell is installed as a package ($(pkg query %n-%v pawshell))." >&2
    if [ "$action" = install ]; then
        echo "Install the new build as a package instead:" >&2
        echo "    cargo xtask dist && pkg install ./target/dist/PawShell-*.pkg" >&2
    fi
    echo "Or remove the package first: pkg delete pawshell" >&2
    exit 1
fi

if [ "$action" = install ] && [ -z "$prebuilt" ]; then
    # As the user: target/ stays theirs.
    cargo build --release -p paw-shell -p paw-widgets -p paw-theme \
        -p paw-corners -p paw-desktopfiles -p paw-xstage
    # Split Screen, a project of its own; built into target/ as well.
    cargo build --release --manifest-path experiments/split-screen/Cargo.toml \
        --target-dir target
    # The compositor of the Wayland session, an option: it needs more
    # libraries than the rest.
    rm -f target/release/pawland
    if pkg-config --exists libinput libseat libudev gbm libdrm xkbcommon 2>/dev/null; then
        cargo build --release -p paw-compositor
    fi
fi

# The folders written to, and whether any is not the user's to write.
needs_root() {
    for place in "$DESTDIR$PREFIX/bin" "$DESTDIR$share" \
        "$DESTDIR$PREFIX/share/xdg-desktop-portal" "$DESTDIR$SESSIONS" \
        "$DESTDIR$WAYLAND_SESSIONS" ${units:+"$DESTDIR$units"}; do
        while [ ! -e "$place" ]; do
            place=$(dirname "$place")
        done
        [ -w "$place" ] || return 0
    done
    return 1
}

# Runs a command as root through `tool`: sudo, doas or su.
as_root() {
    tool=$1
    shift
    case "$tool" in
        sudo | doas) "$tool" "$@" ;;
        *)
            # One command line for su, each word quoted.
            line=
            for word in "$@"; do
                line="$line '$(printf '%s' "$word" | sed "s/'/'\\\\''/g")'"
            done
            su root -c "$line"
            ;;
    esac
}

# Whether `tool` gives root asking for nothing: sudo and doas told not to
# ask (-n), su given an empty input (its password is read from there:
# refused at once when root has one).
silent_root() {
    command -v "$1" >/dev/null 2>&1 || return 1
    case "$1" in
        sudo | doas) "$1" -n true 2>/dev/null ;;
        *) su root -c true </dev/null >/dev/null 2>&1 ;;
    esac
}

# Root, had once for the whole of it: this script again, as root, with
# what it was given. The same on every system: first a way that needs no
# password (sudo or doas allowed without one, su when root has none);
# else each one installed in turn, sudo, doas, su, each asking for its
# password the way it does. One that does not let us in is followed by the
# next; one that does and then fails is not tried again with another.
# PAWSHELL_ROOT names the one to use.
if [ "$(id -u)" != 0 ] && needs_root; then
    tools=${PAWSHELL_ROOT:-}
    if [ -z "$tools" ]; then
        for tool in sudo doas su; do
            if silent_root "$tool"; then
                tools=$tool
                break
            fi
        done
    fi
    if [ -z "$tools" ]; then
        for tool in sudo doas su; do
            command -v "$tool" >/dev/null 2>&1 && tools="$tools $tool"
        done
    fi
    # The root run leaves a mark here as it starts: without it, root was
    # not had.
    mark=$(mktemp -d)
    trap 'rm -rf "$mark"' EXIT
    for tool in $tools; do
        if [ "$action" = install ]; then
            echo "PawShell goes to $PREFIX and $SESSIONS: installing as root ($tool)."
        else
            echo "Removing PawShell from $PREFIX and $SESSIONS as root ($tool)."
        fi
        if as_root "$tool" env PREFIX="$PREFIX" DESTDIR="$DESTDIR" SESSIONS="$SESSIONS" \
            WAYLAND_SESSIONS="$WAYLAND_SESSIONS" ${UNITS:+UNITS="$UNITS"} HOME="$HOME" PAWSHELL_STARTED="$mark/started" \
            sh "$PWD/packaging/install.sh" --prebuilt "$@"; then
            exit 0
        fi
        if [ -e "$mark/started" ]; then
            echo "PawShell was not ${action}ed: the ${action} failed." >&2
            exit 1
        fi
        echo "$tool did not give root." >&2
    done
    echo "PawShell was not ${action}ed: no way to root (sudo, doas, su) let us in." >&2
    exit 1
fi
[ -n "${PAWSHELL_STARTED:-}" ] && : >"$PAWSHELL_STARTED"

# Where xdg-desktop-portal-wlr looks for our settings.
case "$os" in
    FreeBSD) chooser=/usr/local/etc/xdg/xdg-desktop-portal-wlr/PawShell ;;
    *) chooser=/etc/xdg/xdg-desktop-portal-wlr/PawShell ;;
esac

case "$action" in
    uninstall)
        gone "$PREFIX/bin/pawshell" "$PREFIX/bin/pawshell-session" \
            "$PREFIX/bin/paw-widgets" "$PREFIX/bin/paw-theme" "$PREFIX/bin/paw-desktopfiles" \
            "$PREFIX/bin/paw-corners" "$PREFIX/bin/xstage" "$PREFIX/bin/pawsplit" "$share" \
            "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf" \
            "$PREFIX/bin/pawland" "$PREFIX/bin/pawshell-wayland-session" "$chooser" \
            "$SESSIONS/pawshell.desktop" "$WAYLAND_SESSIONS/pawshell-wayland.desktop"
        [ -n "$units" ] && gone "$units/pawshell-session.target"
        echo "PawShell removed."
        exit 0
        ;;
esac

put 755 target/release/pawshell "$PREFIX/bin/pawshell"
# PawShell's own widgets (dockapps): the shell starts them from beside it.
put 755 target/release/paw-widgets "$PREFIX/bin/paw-widgets"
# Demo tray app for Control Center (light/dark appearance).
put 755 target/release/paw-theme "$PREFIX/bin/paw-theme"
put 755 target/release/paw-desktopfiles "$PREFIX/bin/paw-desktopfiles"
# Hot corners, a tile in Control Center.
put 755 target/release/paw-corners "$PREFIX/bin/paw-corners"
# The stage manager, a tile in Control Center.
put 755 target/release/xstage "$PREFIX/bin/xstage"
# Split Screen: the paw menu has it when it is beside the shell.
put 755 target/release/pawsplit "$PREFIX/bin/pawsplit"
put 755 packaging/pawshell-session "$PREFIX/bin/pawshell-session"
# What the session gives the window manager and the compositor.
put 644 packaging/picom.conf "$share/picom.conf"
put 644 packaging/openbox/rc.xml "$share/openbox/rc.xml"
# Openbox's theme is written by PawShell now; earlier versions installed two.
gone "$share/openbox/themes"
# The session's portal backends (found through XDG_DATA_DIRS, which holds
# $PREFIX/share), and its systemd target where there is systemd.
put 644 packaging/xdg-desktop-portal/pawshell-portals.conf \
    "$PREFIX/share/xdg-desktop-portal/pawshell-portals.conf"
if [ -n "$units" ]; then
    put 644 packaging/systemd/pawshell-session.target "$units/pawshell-session.target"
fi
# The Wayland session, if its compositor was built.
wayland=
if [ -f target/release/pawland ]; then
    wayland=1
    put 755 target/release/pawland "$PREFIX/bin/pawland"
    put 755 packaging/pawshell-wayland-session "$PREFIX/bin/pawshell-wayland-session"
    # Sharing the screen: the portal's service asks through PawShell. Named
    # in full: the user's systemd starts it, with a PATH of its own.
    tmp=$(mktemp)
    sed "s|=pawshell |=$PREFIX/bin/pawshell |" packaging/xdg-desktop-portal/wlr.conf >"$tmp"
    put 644 "$tmp" "$chooser"
    rm -f "$tmp"
else
    # One of an earlier version does not go with this shell.
    gone "$PREFIX/bin/pawland" "$PREFIX/bin/pawshell-wayland-session" "$chooser" \
        "$WAYLAND_SESSIONS/pawshell-wayland.desktop"
fi
# entry SOURCE TARGET: a session entry. It runs its script from PATH;
# outside the usual PATH, name it in full.
entry() {
    tmp=$(mktemp)
    case ":/usr/local/bin:/usr/bin:/bin:" in
        *":$PREFIX/bin:"*) cat "$1" >"$tmp" ;;
        *) sed "s|^\(TryExec\)=|\1=$PREFIX/bin/|; s|^\(Exec\)=|\1=$PREFIX/bin/|" "$1" >"$tmp" ;;
    esac
    put 644 "$tmp" "$2"
    rm -f "$tmp"
}
if [ "${1:-}" != --no-session ]; then
    entry packaging/xsessions/pawshell.desktop "$SESSIONS/pawshell.desktop"
    [ -z "$wayland" ] || entry packaging/wayland-sessions/pawshell-wayland.desktop \
        "$WAYLAND_SESSIONS/pawshell-wayland.desktop"
fi

echo "PawShell installed: $DESTDIR$PREFIX/bin/pawshell, pawshell-session, $DESTDIR$share."
[ -n "$DESTDIR" ] && exit 0
if [ "${1:-}" != --no-session ]; then
    echo "Sign out and pick PawShell in the login screen's session list."
    [ -z "$wayland" ] || echo "PawShell (Wayland) there is the Wayland session, an option."
fi
# Last, where it is seen: the login screen lacks an entry one may look for.
if [ -z "$wayland" ]; then
    echo "Note: PawShell (Wayland) is NOT installed: its compositor was not built, for want"
    echo "of the development files of libinput, libseat, libudev, gbm, libdrm or xkbcommon."
    if command -v dnf >/dev/null 2>&1; then
        echo "    sudo dnf install libinput-devel libseat-devel systemd-devel mesa-libgbm-devel \\"
        echo "        libdrm-devel libxkbcommon-devel"
    elif [ "$os" = FreeBSD ]; then
        echo "    pkg install pkgconf libinput libudev-devd seatd mesa-libs libdrm libxkbcommon"
    fi
    echo "Then install again."
fi
command -v openbox >/dev/null 2>&1 ||
    echo "Note: no window manager found; install openbox (or set PAWSHELL_WM)."
command -v picom >/dev/null 2>&1 ||
    echo "Note: install picom: rounded, see-through menus, dock and windows."
exit 0
