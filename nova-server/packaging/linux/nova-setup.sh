#!/usr/bin/env bash
# Nova Setup: the click-to-run front of nova-install.sh, for this user.
#
# Installs the runtime packages Nova needs (apt, dnf, pacman or zypper),
# allows remote keyboard and mouse (/dev/uinput), installs Nova in
# ~/.local/lib/nova with ~/.local/bin/nova-server, adds Nova, Nova Pair, Nova
# Log and Nova Probe to the app grid, and runs the hardware check. Running it
# again from a newer bundle is the update. Nova asks the first time you start
# it whether it should also start when you sign in.
#
# Any nova-install.sh option works here too (see ./nova-install.sh --help).
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-setup.sh" "$@"

bash "$dir/nova-install.sh" --user "$@"
rc=$?
nova_pause
exit "$rc"
