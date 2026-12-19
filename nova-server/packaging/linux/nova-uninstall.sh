#!/usr/bin/env bash
# Nova Uninstall: remove Nova from this account (what Nova Setup installed).
#
# Kept: ~/.config/nova (pairings, settings, the log), and the system changes
# (packages, the uinput rule), which other software may rely on. The last
# lines say how to remove those too. A .deb install is removed with
# `sudo apt remove nova-server` instead.
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-uninstall.sh" "$@"

printf 'Remove Nova from this account (your pairings and settings are kept)? [y/N] '
read -r answer || exit 1
case "$answer" in [yY]*) ;; *) echo "Nothing removed."; nova_pause; exit 0 ;; esac

# Run the installer from a copy: the uninstall deletes the folder it is in.
tmp=$(mktemp) && cp "$dir/nova-install.sh" "$tmp" || exit 1
NOVA_SRC="$dir" bash "$tmp" --user --uninstall
rc=$?
rm -f "$tmp"
nova_pause
exit "$rc"
