#!/usr/bin/env bash
# Nova Uninstall: undo what Nova Setup did for this user — the start-at-sign-in
# unit, the launchers, and the installed copy in ~/.local/lib/nova.
#
# Kept: ~/.config/nova (pairings, settings, the log), and the system changes
# (packages, the uinput rule), which other software may rely on. The last
# lines say how to remove those too.
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-uninstall.sh" "$@"

lib="$HOME/.local/lib/nova"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
desk=$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")
data="${NOVA_DATA_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/nova}"

printf 'Remove Nova from this account (your pairings and settings are kept)? [y/N] '
read -r answer || exit 1
case "$answer" in [yY]*) ;; *) echo "Nothing removed."; nova_pause; exit 0 ;; esac

if [ -x "$lib/nova-server" ]; then
    "$lib/nova-server" service uninstall
elif [ -x "$dir/nova-server" ]; then
    "$dir/nova-server" service uninstall
fi
pkill -TERM -u "$(id -u)" -x nova-server 2>/dev/null && echo "Stopped the running host."

for id in nova-host nova-pair nova-probe nova-log; do
    rm -f "$apps/$id.desktop" "$desk/$id.desktop"
done
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps" 2>/dev/null
link="$HOME/.local/bin/nova-server"
[ -L "$link" ] && rm -f "$link"
case "$dir" in
    "$lib") echo "Removing $lib (this script's own folder)." ;;
esac
rm -rf "$lib"

echo
echo "✅ Nova is removed from this account."
echo "Kept: $data (pairings, settings, nova.log). Remove it with: rm -r '$data'"
echo "Kept: the uinput rule and packages. Remove the rule with:"
echo "  sudo rm /etc/udev/rules.d/60-nova-uinput.rules /etc/modules-load.d/nova-uinput.conf"
nova_pause
