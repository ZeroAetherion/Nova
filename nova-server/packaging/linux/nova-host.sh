#!/usr/bin/env bash
# Nova Host: run the streaming host in a terminal window. Close the window or
# press Ctrl+C to stop it. Output is also appended to nova-host.log here.
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-host.sh" "$@"

cd "$dir" || exit 1
log="$dir/nova-host.log"
echo "Nova host — Ctrl+C or close this window to stop it."
echo "The first start asks which screen to share: pick one and allow it."
echo "Pair a client with the Nova Pair launcher when it shows a PIN."
echo

# Ctrl+C must stop nova-server (which then shuts down cleanly), not this
# script or the log copy: a handler here, an ignored signal for tee.
trap ':' INT
./nova-server "$@" 2>&1 | (trap '' INT; exec tee -a "$log")
rc=${PIPESTATUS[0]}
echo
echo "Nova stopped (exit $rc). The log is in $log"
nova_pause
exit "$rc"
