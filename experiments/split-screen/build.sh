#!/bin/sh
# Builds `pawsplit` for X11. --install puts it next to PawShell, whose paw
# menu then has "Split Screen…" (asks for the password if it has to).
set -e
here=$(dirname "$(readlink -f "$0")")
cargo build --release --manifest-path "$here/Cargo.toml"
[ "${1:-}" = --install ] || exit 0
shell=$(command -v pawshell) || { echo "pawshell is not installed" >&2; exit 1; }
to=$(dirname "$(readlink -f "$shell")")
sudo=
[ -w "$to" ] || sudo=sudo
$sudo install -m 755 "${CARGO_TARGET_DIR:-$here/target}/release/pawsplit" "$to/pawsplit"
echo "installed: $to/pawsplit"
