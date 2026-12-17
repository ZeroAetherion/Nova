#!/usr/bin/env bash
# Nova Setup: everything the README says to type, in one click.
#
#   1. installs the VA-API runtime the encoder needs, if missing (apt only;
#      other distributions get the command to run);
#   2. lets the logged-in user create virtual keyboards and mice
#      (/dev/uinput, the 60-nova-uinput.rules udev rule);
#   3. adds Nova Host, Nova Pair and Nova Probe to the app grid and the desktop;
#   4. runs the probe.
#
# Safe to run again: each step skips what is already done. Asks for your
# password once, for the system changes (a live USB session does not ask).
dir=$(cd "$(dirname "$0")" && pwd)
. "$dir/nova-term.sh"
nova_in_terminal "$dir/nova-setup.sh" "$@"

cd "$dir" || exit 1
chmod +x nova-server nova-*.sh test-probe.sh 2>/dev/null

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
ok()   { printf '  ✅ %s\n' "$*"; }
info() { printf '  ➖ %s\n' "$*"; }
bad()  { printf '  ❌ %s\n' "$*"; }
problems=0

# GPU vendors with a render node (0x1002 AMD, 0x8086 Intel, 0x10de NVIDIA).
vendors=$(cat /sys/class/drm/renderD*/device/vendor 2>/dev/null | sort -u)
has_vendor() { printf '%s\n' "$vendors" | grep -qx "$1"; }

# ---------------------------------------------------------------- packages
step "Packages for the GPU encoder (VA-API)"
want=(libva2 libva-drm2)
has_vendor 0x1002 && want+=(mesa-va-drivers)
has_vendor 0x8086 && want+=(intel-media-va-driver)
command -v zenity >/dev/null 2>&1 || want+=(zenity)   # the Nova Pair dialog
if command -v apt-get >/dev/null 2>&1; then
    missing=()
    for p in "${want[@]}"; do
        dpkg-query -W -f='${Status}' "$p" 2>/dev/null | grep -q "install ok installed" || missing+=("$p")
    done
    if [ ${#missing[@]} -eq 0 ]; then
        ok "already installed: ${want[*]}"
    else
        echo "  Installing: ${missing[*]}"
        if sudo apt-get update && sudo apt-get install -y "${missing[@]}"; then
            ok "installed: ${missing[*]}"
        else
            bad "could not install ${missing[*]} (no network? the Universe repository off?)"
            problems=$((problems + 1))
        fi
    fi
else
    info "not an apt system: install libva, its DRM library and your GPU's VA-API driver"
    command -v dnf >/dev/null 2>&1 && echo "     sudo dnf install libva mesa-va-drivers intel-media-driver"
    command -v pacman >/dev/null 2>&1 && echo "     sudo pacman -S --needed libva mesa intel-media-driver"
    command -v zypper >/dev/null 2>&1 && echo "     sudo zypper install libva2 libva-drm2 Mesa-dri intel-media-driver"
fi

if has_vendor 0x10de; then
    if [ -e /proc/driver/nvidia/version ] && ldconfig -p 2>/dev/null | grep -q 'libnvidia-encode\.so\.1'; then
        ok "NVIDIA driver with NVENC found: Nova can encode on the NVIDIA GPU"
    else
        info "the NVIDIA GPU runs without NVIDIA's driver (nouveau has no encoder)."
        echo "     For NVENC on an installed system: Software & Updates → Additional Drivers,"
        echo "     or 'sudo ubuntu-drivers install', then reboot. A live USB usually cannot"
        echo "     load it (Secure Boot); an AMD or Intel GPU still works there."
    fi
fi

# ---------------------------------------------------------------- uinput
step "Remote keyboard and mouse (/dev/uinput)"
rule=/etc/udev/rules.d/60-nova-uinput.rules
if cmp -s "$dir/60-nova-uinput.rules" "$rule" && [ -w /dev/uinput ]; then
    ok "already allowed"
else
    sudo install -m 0644 "$dir/60-nova-uinput.rules" "$rule" &&
    { [ -e /etc/modules-load.d/nova-uinput.conf ] || echo uinput | sudo tee /etc/modules-load.d/nova-uinput.conf >/dev/null; } &&
    sudo modprobe uinput &&
    sudo udevadm control --reload &&
    sudo udevadm trigger --subsystem-match=misc &&
    sudo udevadm settle
    if [ -w /dev/uinput ]; then
        ok "allowed for $(id -un)"
    else
        bad "/dev/uinput is still not writable; log out and back in, then run Nova Setup again"
        problems=$((problems + 1))
    fi
fi

# ---------------------------------------------------------------- launchers
step "Launchers (app grid and desktop)"
case "$dir" in
    *[\"\`\$\\%]*)
        bad "this folder's path has a character launchers cannot hold (\" \` \$ \\ %): move it, then run Nova Setup again"
        problems=$((problems + 1))
        ;;
    *)
        apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
        desk=$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")
        mkdir -p "$apps"
        where="the app grid"
        [ -d "$desk" ] && where="the app grid and on the desktop"
        entry() { # id name comment icon script
            cat <<EOF
[Desktop Entry]
Type=Application
Name=$2
Comment=$3
Icon=$4
Exec="$dir/$5"
Path=$dir
Terminal=false
Categories=Network;RemoteAccess;
EOF
        }
        for spec in \
            "nova-host|Nova Host|Stream this desktop to Moonlight and Echo|video-display|nova-host.sh" \
            "nova-pair|Nova Pair|Type the PIN a client shows while pairing|dialog-password|nova-pair.sh" \
            "nova-probe|Nova Probe|Check what this PC can stream with|utilities-system-monitor|nova-probe.sh"; do
            IFS='|' read -r id name comment icon script <<<"$spec"
            entry "$id" "$name" "$comment" "$icon" "$script" > "$apps/$id.desktop"
            chmod +x "$apps/$id.desktop"
            if [ -d "$desk" ]; then
                cp "$apps/$id.desktop" "$desk/$id.desktop"
                chmod +x "$desk/$id.desktop"
                # GNOME's desktop icons launch only entries marked trusted.
                gio set "$desk/$id.desktop" metadata::trusted true 2>/dev/null || true
            fi
        done
        command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps" 2>/dev/null
        ok "Nova Host, Nova Pair and Nova Probe are in $where"
        ;;
esac

# ---------------------------------------------------------------- probe
step "Probe"
sh ./test-probe.sh
rc=$?

echo
if [ "$problems" -eq 0 ] && [ "$rc" -eq 0 ]; then
    echo "Setup done. Start streaming with Nova Host, then pair with Nova Pair."
else
    echo "Setup finished with something to fix: see the ❌ lines above."
fi
nova_pause
exit "$rc"
