#!/usr/bin/env bash
# Nova Pair: type the PIN a client (Moonlight, Echo) shows while pairing.
# A dialog when zenity is there (Ubuntu, Fedora Workstation), else a terminal.
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"

title="Nova Pair"
if command -v zenity >/dev/null 2>&1 && { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }; then
    pin=$(zenity --entry --title="$title" --width=360 \
        --text="Enter the 4-digit PIN that Moonlight or Echo shows:") || exit 0
    pin=$(printf '%s' "$pin" | tr -cd '0-9')
    out=$("$dir/nova-server" pin "$pin" 2>&1)
    rc=$?
    if [ "$rc" -eq 0 ]; then
        zenity --info --title="$title" --width=360 --text="$out"
    else
        zenity --error --title="$title" --width=360 --text="$out"
    fi
    exit "$rc"
fi

nova_in_terminal "$dir/nova-pair.sh" "$@"
printf 'Enter the 4-digit PIN that Moonlight or Echo shows: '
read -r pin || exit 1
"$dir/nova-server" pin "$(printf '%s' "$pin" | tr -cd '0-9')"
rc=$?
nova_pause
exit "$rc"
