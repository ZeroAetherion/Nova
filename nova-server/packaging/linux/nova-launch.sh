#!/usr/bin/env bash
# Nova: start the streaming host in the background. Its icon appears by the
# clock (Pair Device, View Log, Start Nova When I Sign In, Quit).
#
# The first time, it asks whether Nova should also start whenever you sign
# in, and remembers the answer; the icon's menu changes it later. Without a
# systemd user unit, it starts nova-server on its own instead.
dir=$(cd "$(dirname "$0")" && pwd)
nova="$dir/nova-server"
[ -x "$nova" ] || nova=$(command -v nova-server) || { echo "nova-server not found" >&2; exit 2; }

data="${NOVA_DATA_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/nova}"
asked="$data/.asked-start-at-sign-in"
title="Nova"

gui() { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }

# A short message: a notification when the desktop has them, else a dialog,
# else stdout.
tell() {
    if gui && command -v notify-send >/dev/null 2>&1; then
        notify-send --app-name=Nova --icon=nova "$title" "$1" 2>/dev/null && return 0
    fi
    if gui && command -v zenity >/dev/null 2>&1; then
        zenity --info --title="$title" --width=380 --text="$1" 2>/dev/null && return 0
    fi
    if gui && command -v kdialog >/dev/null 2>&1; then
        kdialog --title "$title" --msgbox "$1" 2>/dev/null && return 0
    fi
    printf '%s\n' "$1"
}

# Yes (0) / no (1) / no answer (2: closed, or nothing to ask with).
ask() {
    local rc
    if gui && command -v zenity >/dev/null 2>&1; then
        zenity --question --title="$title" --width=400 --ok-label="Yes" --cancel-label="Not Now" \
            --text="$1" 2>/dev/null
        rc=$?
    elif gui && command -v kdialog >/dev/null 2>&1; then
        kdialog --title "$title" --yes-label "Yes" --no-label "Not Now" --yesno "$1" 2>/dev/null
        rc=$?
    elif [ -t 0 ]; then
        printf '%s [y/N] ' "$1"
        local a; read -r a || return 2
        case "$a" in [yY]*) return 0;; *) return 1;; esac
    else
        return 2
    fi
    case "$rc" in 0) return 0;; 1) return 1;; *) return 2;; esac
}

if "$nova" running >/dev/null 2>&1; then
    tell "Nova is already running. Its icon is by the clock; connect from Moonlight or Echo."
    exit 0
fi

have_unit=false
if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1 &&
    systemctl --user cat nova.service >/dev/null 2>&1; then
    have_unit=true
fi

started() {
    local i
    for i in 1 2 3 4 5 6 7 8 9 10; do
        "$nova" running >/dev/null 2>&1 && break
        sleep 0.5
    done
    if "$nova" running >/dev/null 2>&1; then
        tell "Nova is running. Connect from Moonlight or Echo: a PIN dialog opens when a device pairs. The first start asks which screen to share."
    else
        tell "Nova did not start. Its log (Nova Log in the app menu) says why: $("$nova" log-path 2>/dev/null)"
        exit 1
    fi
}

if $have_unit && [ ! -e "$asked" ] && ! systemctl --user is-enabled --quiet nova.service 2>/dev/null; then
    ask "Start Nova automatically whenever you sign in?

It runs in the background with an icon by the clock, where you can change this later."
    answer=$?
    if [ "$answer" -ne 2 ]; then
        mkdir -p "$data" && : > "$asked"
    fi
    if [ "$answer" -eq 0 ]; then
        "$nova" service install >/dev/null 2>&1   # enables and starts the unit
        started
        exit 0
    fi
fi

if $have_unit; then
    systemctl --user start nova.service 2>/dev/null && { started; exit 0; }
fi

# No systemd user session: run it detached from this launcher.
if command -v setsid >/dev/null 2>&1; then
    setsid -f "$nova" </dev/null >/dev/null 2>&1
else
    nohup "$nova" </dev/null >/dev/null 2>&1 &
fi
started
