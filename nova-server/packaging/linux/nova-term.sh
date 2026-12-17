# Shared by the Nova helper scripts (sourced, not run).
#
# A script started from the file manager or an app launcher has no terminal,
# so it cannot ask for a sudo password or show what it did. nova_in_terminal
# re-runs the calling script inside the desktop's terminal in that case.

nova_in_terminal() {
    [ -t 1 ] && return 0
    local t
    for t in gnome-terminal ptyxis kgx konsole xfce4-terminal mate-terminal x-terminal-emulator xterm; do
        command -v "$t" >/dev/null 2>&1 || continue
        case "$t" in
            gnome-terminal|ptyxis|kgx|mate-terminal) exec "$t" -- "$@" ;;
            xfce4-terminal) exec "$t" -x "$@" ;;
            *) exec "$t" -e "$@" ;;
        esac
    done
    # No terminal at all: carry on, output goes nowhere visible.
    return 0
}

nova_pause() {
    [ -t 0 ] || return 0
    printf '\n%s' "${1:-Press Enter to close this window.}"
    read -r _ || true
}
