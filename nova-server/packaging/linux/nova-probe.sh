#!/usr/bin/env bash
# Nova Probe: what this machine can stream with (test-probe.sh), in a window.
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-probe.sh" "$@"

cd "$dir" || exit 2
sh ./test-probe.sh
rc=$?
nova_pause
exit "$rc"
