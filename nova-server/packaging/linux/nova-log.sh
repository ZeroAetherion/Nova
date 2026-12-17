#!/usr/bin/env bash
# Nova Log: open the host's log, nova.log, in the desktop's text editor.
#
#   nova-log.sh            open nova.log
#   nova-log.sh --folder   open the folder that holds it (and nova.toml, pairings)
#   nova-log.sh --follow   show it live in a terminal window
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"

log=$("$dir/nova-server" log-path 2>/dev/null) ||
    log="${NOVA_DATA_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/nova}/nova.log"
folder=$(dirname "$log")

open_it() { xdg-open "$1" >/dev/null 2>&1 || gio open "$1" >/dev/null 2>&1; }

say() {
    if command -v zenity >/dev/null 2>&1 && { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }; then
        zenity --info --title="Nova Log" --width=420 --text="$1"
    else
        nova_in_terminal "$dir/nova-log.sh" "$@"
        printf '%s\n' "$1"
        nova_pause
    fi
}

case "${1:-}" in
    --folder)
        mkdir -p "$folder"
        open_it "$folder" || say "Nova's log folder is $folder"
        ;;
    --follow)
        nova_in_terminal "$dir/nova-log.sh" --follow
        echo "$log (Ctrl+C or close this window to stop watching; Nova keeps running)"
        echo
        exec tail -n 100 -F "$log"
        ;;
    *)
        if [ ! -f "$log" ]; then
            say "There is no log yet: start Nova with the Nova Host launcher first. It will be written to $log"
        elif ! open_it "$log"; then
            nova_in_terminal "$dir/nova-log.sh"
            exec less +G "$log"
        fi
        ;;
esac
