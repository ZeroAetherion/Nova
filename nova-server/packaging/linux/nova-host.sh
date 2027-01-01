#!/usr/bin/env bash
# Nova Host: start the streaming host and show its log in a window.
#
# When Nova starts at sign-in (the systemd user unit, see Nova Setup), this
# starts the unit if it is not running and shows the log: closing the window
# leaves Nova running, and Quit is in its icon by the clock. Otherwise Nova
# runs in this window: Ctrl+C or closing the window stops it.
#
# Either way the log is also in nova.log (`nova-server log-path` says where;
# the Nova Log launcher opens it).
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-host.sh" "$@"

cd "$dir" || exit 1
log=$("$dir/nova-server" log-path)

follow() {
    echo "Nova is running in the background. Its log, live:"
    echo "  $log"
    echo "(Closing this window does not stop Nova: use Quit in its icon by the clock.)"
    echo
    exec tail -n 60 -F "$log"
}

# A unit in ~/.config (Nova Setup) or from the package (/usr/lib/systemd/user).
if command -v systemctl >/dev/null 2>&1 && systemctl --user cat nova.service >/dev/null 2>&1; then
    systemctl --user start nova.service 2>/dev/null ||
        echo "⚠️  systemctl could not start nova.service; see: systemctl --user status nova"
    sleep 1
    follow
fi

echo "Nova host — Ctrl+C or close this window to stop it."
echo "The first start asks which screen to share: pick one and allow it."
echo "When a client pairs, a PIN dialog opens (or use the Nova Pair launcher)."
echo "Log: $log"
echo

# Ctrl+C must stop nova-server (which then shuts down cleanly), not this script.
trap ':' INT
"$dir/nova-server" "$@"
rc=$?
trap - INT
if [ "$rc" -eq 3 ]; then
    follow  # already running (started at sign-in or in another window)
fi
echo
echo "Nova stopped (exit $rc). Its log: $log"
nova_pause
exit "$rc"
