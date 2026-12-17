#!/usr/bin/env bash
# Nova Setup: everything the README says to type, in one click.
#
#   1. installs the VA-API runtime the encoder needs, if missing (apt only;
#      other distributions get the command to run), and zenity for dialogs;
#   2. lets the logged-in user create virtual keyboards and mice
#      (/dev/uinput, the 60-nova-uinput.rules udev rule);
#   3. installs Nova for this user in ~/.local/lib/nova (with
#      ~/.local/bin/nova-server), so the launchers and the sign-in unit keep
#      working wherever this folder goes;
#   4. adds Nova Host, Nova Pair, Nova Log and Nova Probe to the app grid
#      (and all but the probe to the desktop);
#   5. offers to start Nova when you sign in (a systemd user unit);
#   6. runs the probe.
#
# Safe to run again (that is also how to update to a newer bundle): each
# step skips what is already done. Asks for your password once, for the
# system changes (a live USB session does not ask). Nova Uninstall undoes
# steps 3-5.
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
step "Packages for the GPU encoder (VA-API) and Nova's dialogs"
want=(libva2 libva-drm2)
has_vendor 0x1002 && want+=(mesa-va-drivers)
has_vendor 0x8086 && want+=(intel-media-va-driver)
command -v zenity >/dev/null 2>&1 || command -v kdialog >/dev/null 2>&1 || want+=(zenity)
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
    info "not an apt system: install libva, its DRM library, your GPU's VA-API driver and zenity"
    command -v dnf >/dev/null 2>&1 && echo "     sudo dnf install libva mesa-va-drivers intel-media-driver zenity"
    command -v pacman >/dev/null 2>&1 && echo "     sudo pacman -S --needed libva mesa intel-media-driver zenity"
    command -v zypper >/dev/null 2>&1 && echo "     sudo zypper install libva2 libva-drm2 Mesa-dri intel-media-driver zenity"
fi

if has_vendor 0x10de; then
    if [ -e /proc/driver/nvidia/version ] && ldconfig -p 2>/dev/null | grep -q 'libnvidia-encode\.so\.1'; then
        ok "NVIDIA driver with NVENC found: Nova can encode on the NVIDIA GPU"
    else
        info "the NVIDIA GPU runs without NVIDIA's driver (nouveau has no encoder)."
        echo "     For NVENC: Software & Updates → Additional Drivers, or"
        echo "     'sudo ubuntu-drivers install', then reboot (with Secure Boot on, the"
        echo "     installer asks to enrol a key). An AMD or Intel GPU still works meanwhile."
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

# ---------------------------------------------------------------- install
step "Install Nova for $(id -un)"
lib="$HOME/.local/lib/nova"
files=(nova-server libnova_vaapi.so nova-term.sh nova-host.sh nova-pair.sh nova-probe.sh
       nova-log.sh nova-setup.sh nova-uninstall.sh test-probe.sh 60-nova-uinput.rules
       nova.png README.txt)
if [ "$dir" = "$lib" ]; then
    ok "running from the installed copy in $lib"
else
    mkdir -p "$lib"
    copied=0
    for f in "${files[@]}"; do
        [ -e "$dir/$f" ] || continue
        # Copy, then rename over the old file: a running nova-server keeps
        # its own copy until it restarts.
        cp "$dir/$f" "$lib/.$f.new" && mv -f "$lib/.$f.new" "$lib/$f" && copied=$((copied + 1))
    done
    chmod 0755 "$lib/nova-server" "$lib"/nova-*.sh "$lib/test-probe.sh" 2>/dev/null
    chmod 0644 "$lib/nova-term.sh" 2>/dev/null
    if [ -x "$lib/nova-server" ]; then
        ok "$copied file(s) in $lib"
    else
        bad "could not install into $lib"
        problems=$((problems + 1))
    fi
fi
nova="$lib/nova-server"
[ -x "$nova" ] || nova="$dir/nova-server"
if [ -x "$lib/nova-server" ]; then
    mkdir -p "$HOME/.local/bin"
    ln -sfn "$lib/nova-server" "$HOME/.local/bin/nova-server"
    ok "nova-server is also ~/.local/bin/nova-server (on your PATH from your next terminal)"
fi
log=$("$nova" log-path)
ok "Nova's log will be $log"

# ---------------------------------------------------------------- launchers
step "Launchers (app grid and desktop)"
case "$lib" in
    *[\"\`\$\\%]*)
        bad "the path $lib has a character launchers cannot hold (\" \` \$ \\ %)"
        problems=$((problems + 1))
        ;;
    *)
        apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
        desk=$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")
        mkdir -p "$apps"
        where="the app grid"
        [ -d "$desk" ] && where="the app grid and on the desktop"
        # name comment icon script: every launcher offers View Log and Open
        # Log Folder on right-click.
        entry() {
            printf '%s\n' \
                "[Desktop Entry]" \
                "Type=Application" \
                "Name=$1" \
                "Comment=$2" \
                "Icon=$3" \
                "Exec=\"$lib/$4\"" \
                "Path=$lib" \
                "Terminal=false" \
                "Categories=Network;RemoteAccess;" \
                "Actions=view-log;log-folder;" \
                "" \
                "[Desktop Action view-log]" \
                "Name=View Log" \
                "Exec=\"$lib/nova-log.sh\"" \
                "" \
                "[Desktop Action log-folder]" \
                "Name=Open Log Folder" \
                "Exec=\"$lib/nova-log.sh\" --folder"
        }
        for spec in \
            "nova-host|Nova Host|Stream this desktop to Moonlight and Echo|$lib/nova.png|nova-host.sh" \
            "nova-pair|Nova Pair|Type the PIN a client shows while pairing|dialog-password|nova-pair.sh" \
            "nova-log|Nova Log|Open Nova's log (right-click: its folder)|text-x-generic|nova-log.sh" \
            "nova-probe|Nova Probe|Check what this PC can stream with|utilities-system-monitor|nova-probe.sh"; do
            IFS='|' read -r id name comment icon script <<<"$spec"
            entry "$name" "$comment" "$icon" "$script" > "$apps/$id.desktop"
            chmod +x "$apps/$id.desktop"
            if [ -d "$desk" ] && [ "$id" != nova-probe ]; then
                cp "$apps/$id.desktop" "$desk/$id.desktop"
                chmod +x "$desk/$id.desktop"
                # GNOME's desktop icons launch only entries marked trusted.
                gio set "$desk/$id.desktop" metadata::trusted true 2>/dev/null || true
            elif [ -d "$desk" ]; then
                rm -f "$desk/$id.desktop"
            fi
        done
        command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps" 2>/dev/null
        ok "Nova Host, Nova Pair, Nova Log and Nova Probe are in $where"
        ok "right-click any of them for View Log and Open Log Folder"
        ;;
esac

# ---------------------------------------------------------------- sign-in
step "Start Nova when you sign in"
unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/nova.service"
if ! command -v systemctl >/dev/null 2>&1; then
    info "no systemd here: start Nova with the Nova Host launcher"
else
    if [ -f "$unit" ]; then
        prompt="Keep starting Nova when you sign in? [Y/n] "
    else
        prompt="Run Nova in the background now and whenever you sign in (icon by the clock)? [Y/n] "
    fi
    answer=y
    if [ -t 0 ]; then
        printf '  %s' "$prompt"
        read -r answer || answer=y
    fi
    case "$answer" in
        [nN]*)
            [ -f "$unit" ] && "$nova" service uninstall | sed 's/^/  /'
            info "Nova starts only from the Nova Host launcher"
            ;;
        *)
            if "$nova" service install | sed 's/^/  /' && [ -f "$unit" ]; then
                # An update: a running unit restarts onto the new binary.
                systemctl --user try-restart nova.service 2>/dev/null
                ok "Nova runs in the background with an icon by the clock (Quit is there)"
            else
                bad "could not set up the systemd user unit: use the Nova Host launcher"
                problems=$((problems + 1))
            fi
            ;;
    esac
fi

# ---------------------------------------------------------------- probe
step "Probe"
sh ./test-probe.sh
rc=$?

echo
echo "Nova's log: $log  (the Nova Log launcher opens it)"
if [ "$problems" -eq 0 ] && [ "$rc" -eq 0 ]; then
    echo "Setup done. Connect from Moonlight or Echo; a PIN dialog opens when a device pairs."
else
    echo "Setup finished with something to fix: see the ❌ lines above."
fi
nova_pause
exit "$rc"
