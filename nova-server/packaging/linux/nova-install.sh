#!/usr/bin/env bash
# Nova's universal Linux installer, for any distribution (the .deb is the
# Debian/Ubuntu/Pop!_OS way; this is everything else, and also works there).
#
#   ./nova-install.sh                 install for this user (~/.local), the default
#   ./nova-install.sh --system        install for every user (/usr/local, needs sudo)
#   ./nova-install.sh --uninstall     undo the install (add --system for a system one)
#
# Options:
#   --prefix=DIR          with --system: where to install (default /usr/local)
#   --destdir=DIR         with --system: stage into DIR (an image or a package
#                         build) — implies --no-deps --no-probe, touches nothing
#                         outside DIR, needs no root
#   --no-deps             do not install runtime packages
#   --no-uinput           do not install the /dev/uinput rule
#   --no-launchers        do not add app-grid entries
#   --no-probe            do not run the hardware check at the end
#   --start-at-sign-in    enable start-at-sign-in now (otherwise Nova asks the
#                         first time it is launched, and its tray icon has the
#                         same switch)
#   -y, --yes             do not ask before installing packages
#   -h, --help
#
# Steps, each a function you can call on its own after sourcing this file
# (`. nova-install.sh`; nothing runs when it is sourced):
#   nova_detect_pm            apt | dnf | pacman | zypper | ""
#   nova_runtime_packages PM  the packages Nova needs, by distribution
#   nova_optional_packages PM the GPU's VA-API driver, the dialog and notify tools
#   nova_install_deps         installs what is missing (sudo)
#   nova_install_uinput       udev rule + module load for remote keyboard/mouse
#   nova_install_files        the binary, libnova_vaapi.so and the helpers
#   nova_write_unit           the systemd user unit (system installs)
#   nova_write_desktop_entries DIR LIBDIR   app-grid entries
#   nova_install_icon         the icon in the hicolor theme
#   nova_enable_sign_in       start Nova when the user signs in
#   nova_run_probe            the hardware check
#   nova_uninstall
set -u

NOVA_SRC=${NOVA_SRC:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}
NOVA_MODE=${NOVA_MODE:-user}         # user | system
NOVA_PREFIX=${NOVA_PREFIX:-/usr/local}
NOVA_DESTDIR=${NOVA_DESTDIR:-}
NOVA_ASSUME_YES=${NOVA_ASSUME_YES:-0}
NOVA_PROBLEMS=0

# The files a bundle carries that get installed, executable first.
NOVA_EXEC_FILES=(nova-launch.sh nova-host.sh nova-pair.sh nova-probe.sh nova-log.sh test-probe.sh)
NOVA_DATA_FILES=(nova-term.sh)

# ------------------------------------------------------------------ output
nova_step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
nova_ok()   { printf '  ✅ %s\n' "$*"; }
nova_info() { printf '  ➖ %s\n' "$*"; }
nova_bad()  { printf '  ❌ %s\n' "$*"; NOVA_PROBLEMS=$((NOVA_PROBLEMS + 1)); }

# Run as root: directly when we are root, else through sudo (or doas).
nova_as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"
    elif command -v sudo >/dev/null 2>&1; then sudo "$@"
    elif command -v doas >/dev/null 2>&1; then doas "$@"
    else echo "  needs root, and there is no sudo or doas: run this as root" >&2; return 1
    fi
}

# ------------------------------------------------------------------ layout
# Where things go, for the current mode.
nova_layout() {
    if [ "$NOVA_MODE" = system ]; then
        NOVA_BINDIR="$NOVA_PREFIX/bin"
        NOVA_LIBDIR="$NOVA_PREFIX/lib/nova"
        NOVA_UNITDIR="$NOVA_PREFIX/lib/systemd/user"
        NOVA_APPSDIR="$NOVA_PREFIX/share/applications"
        NOVA_ICONDIR="$NOVA_PREFIX/share/icons/hicolor/48x48/apps"
        if [ "$NOVA_PREFIX" = /usr ]; then
            NOVA_UDEVDIR=/usr/lib/udev/rules.d
            NOVA_MODLOADDIR=/usr/lib/modules-load.d
        else
            NOVA_UDEVDIR=/etc/udev/rules.d
            NOVA_MODLOADDIR=/etc/modules-load.d
        fi
    else
        NOVA_BINDIR="$HOME/.local/bin"
        NOVA_LIBDIR="$HOME/.local/lib/nova"
        NOVA_UNITDIR=""   # nova-server writes its own unit in ~/.config
        NOVA_APPSDIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
        NOVA_ICONDIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/48x48/apps"
        NOVA_UDEVDIR=/etc/udev/rules.d
        NOVA_MODLOADDIR=/etc/modules-load.d
    fi
}

# Root for files under the system prefix, unless staging into DESTDIR.
nova_sys() {
    if [ "$NOVA_MODE" = system ] && [ -z "$NOVA_DESTDIR" ]; then nova_as_root "$@"; else "$@"; fi
}

# ------------------------------------------------------------------ packages
nova_detect_pm() {
    local pm
    for pm in apt-get dnf pacman zypper; do
        if command -v "$pm" >/dev/null 2>&1; then
            [ "$pm" = apt-get ] && pm=apt
            echo "$pm"
            return 0
        fi
    done
    echo ""
}

# What nova-server and libnova_vaapi.so load, plus the desktop services they
# talk to (PipeWire for capture and audio, a session manager, the portal).
nova_runtime_packages() {
    case "$1" in
        apt)    echo "libva2 libva-drm2 libopus0 pipewire wireplumber xdg-desktop-portal" ;;
        dnf)    echo "libva opus pipewire pipewire-libs wireplumber xdg-desktop-portal" ;;
        pacman) echo "libva opus pipewire libpipewire wireplumber xdg-desktop-portal" ;;
        zypper) echo "libva2 libva-drm2 libopus0 pipewire libpipewire-0_3-0 wireplumber xdg-desktop-portal" ;;
    esac
}

# GPU vendors with a render node (0x1002 AMD, 0x8086 Intel, 0x10de NVIDIA).
nova_gpu_vendors() { cat /sys/class/drm/renderD*/device/vendor 2>/dev/null | sort -u; }

# Nice to have: the VA-API driver for this machine's AMD/Intel GPU (NVIDIA
# encodes through its own driver), a dialog tool for the PIN and the
# first-launch question, and notifications.
nova_optional_packages() {
    local pm=$1 vendors out=""
    vendors=$(nova_gpu_vendors)
    if printf '%s\n' "$vendors" | grep -qx 0x1002; then
        case "$pm" in
            apt) out+=" mesa-va-drivers" ;; dnf) out+=" mesa-va-drivers" ;;
            pacman) out+=" mesa" ;; zypper) out+=" Mesa-libva" ;;
        esac
    fi
    if printf '%s\n' "$vendors" | grep -qx 0x8086; then
        case "$pm" in
            apt) out+=" intel-media-va-driver" ;; dnf) out+=" libva-intel-media-driver" ;;
            pacman) out+=" intel-media-driver" ;; zypper) out+=" intel-media-driver" ;;
        esac
    fi
    if ! command -v zenity >/dev/null 2>&1 && ! command -v kdialog >/dev/null 2>&1; then
        out+=" zenity"
    fi
    if ! command -v notify-send >/dev/null 2>&1; then
        case "$pm" in
            apt) out+=" libnotify-bin" ;; dnf|pacman) out+=" libnotify" ;; zypper) out+=" libnotify-tools" ;;
        esac
    fi
    echo "${out# }"
}

nova_pkg_installed() {
    case "$1" in
        apt)    dpkg-query -W -f='${Status}' "$2" 2>/dev/null | grep -q "install ok installed" ;;
        dnf|zypper) rpm -q --whatprovides "$2" >/dev/null 2>&1 ;;
        pacman) pacman -Qq "$2" >/dev/null 2>&1 || pacman -Qqs "^$2\$" >/dev/null 2>&1 ;;
        *) return 1 ;;
    esac
}

nova_pkg_install() {
    local pm=$1; shift
    case "$pm" in
        apt)    nova_as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@" ;;
        dnf)    nova_as_root dnf install -y "$@" ;;
        pacman) nova_as_root pacman -S --needed --noconfirm "$@" ;;
        zypper) nova_as_root zypper --non-interactive install --no-recommends "$@" ;;
    esac
}

nova_pkg_refresh() {
    case "$1" in
        apt)    nova_as_root apt-get update -qq ;;
        pacman) nova_as_root pacman -Sy --noconfirm >/dev/null ;;
        *) return 0 ;;  # dnf and zypper refresh on their own
    esac
}

nova_missing() {
    local pm=$1; shift
    local p missing=()
    for p in "$@"; do nova_pkg_installed "$pm" "$p" || missing+=("$p"); done
    echo "${missing[*]:-}"
}

nova_install_deps() {
    nova_step "Runtime packages"
    local pm required optional missing_req missing_opt
    pm=$(nova_detect_pm)
    if [ -z "$pm" ]; then
        nova_info "no apt, dnf, pacman or zypper here: install libva (with its DRM library), opus,"
        nova_info "PipeWire with WirePlumber, xdg-desktop-portal, your GPU's VA-API driver and zenity"
        return 0
    fi
    required=$(nova_runtime_packages "$pm")
    optional=$(nova_optional_packages "$pm")
    # shellcheck disable=SC2086
    missing_req=$(nova_missing "$pm" $required)
    # shellcheck disable=SC2086
    missing_opt=$(nova_missing "$pm" $optional)
    if [ -z "$missing_req$missing_opt" ]; then
        nova_ok "already installed ($pm): $required${optional:+ $optional}"
        return 0
    fi
    echo "  Missing ($pm): ${missing_req}${missing_opt:+ $missing_opt}"
    if [ "$NOVA_ASSUME_YES" != 1 ] && [ -t 0 ]; then
        printf '  Install them now? [Y/n] '
        local a; read -r a || a=y
        case "$a" in [nN]*) nova_info "skipped: Nova may not start without them"; return 0 ;; esac
    fi
    nova_pkg_refresh "$pm" || true
    if [ -n "$missing_req" ]; then
        # shellcheck disable=SC2086
        if nova_pkg_install "$pm" $missing_req; then nova_ok "installed: $missing_req"
        else nova_bad "could not install $missing_req"
        fi
    fi
    local p
    for p in $missing_opt; do
        # One at a time: a driver missing from this distribution's repositories
        # must not stop the rest.
        if nova_pkg_install "$pm" "$p" >/dev/null 2>&1; then nova_ok "installed: $p"
        else nova_info "$p is not available here (optional)"
        fi
    done
}

nova_check_nvidia() {
    nova_gpu_vendors | grep -qx 0x10de || return 0
    if [ -e /proc/driver/nvidia/version ] && ldconfig -p 2>/dev/null | grep -q 'libnvidia-encode\.so\.1'; then
        nova_ok "NVIDIA driver with NVENC: Nova encodes on the NVIDIA GPU"
    else
        nova_info "the NVIDIA GPU has no NVIDIA driver (nouveau cannot encode): install your"
        nova_info "distribution's NVIDIA driver for NVENC; an AMD or Intel GPU works meanwhile"
    fi
}

nova_check_portal() {
    if grep -lqs 'org.freedesktop.impl.portal.ScreenCast' /usr/share/xdg-desktop-portal/portals/*.portal; then
        nova_ok "a ScreenCast portal backend is installed ($(grep -ls 'org.freedesktop.impl.portal.ScreenCast' \
            /usr/share/xdg-desktop-portal/portals/*.portal | xargs -n1 basename | sed 's/\.portal$//' | tr '\n' ' '))"
    else
        nova_bad "no ScreenCast portal backend: install your desktop's (xdg-desktop-portal-gnome, -kde, -cosmic, -wlr or -hyprland)"
    fi
}

# ------------------------------------------------------------------ uinput
nova_install_uinput() {
    nova_step "Remote keyboard and mouse (/dev/uinput)"
    local rule="$NOVA_DESTDIR$NOVA_UDEVDIR/60-nova-uinput.rules"
    local modload="$NOVA_DESTDIR$NOVA_MODLOADDIR/nova-uinput.conf"
    if [ -z "$NOVA_DESTDIR" ] && cmp -s "$NOVA_SRC/60-nova-uinput.rules" "$rule" && [ -w /dev/uinput ]; then
        nova_ok "already allowed"
        return 0
    fi
    if [ -n "$NOVA_DESTDIR" ]; then
        install -D -m 0644 "$NOVA_SRC/60-nova-uinput.rules" "$rule" &&
        mkdir -p "$(dirname "$modload")" && echo uinput > "$modload" &&
        nova_ok "staged the rule in $NOVA_UDEVDIR" || nova_bad "could not stage the udev rule"
        return 0
    fi
    nova_as_root install -D -m 0644 "$NOVA_SRC/60-nova-uinput.rules" "$rule" &&
    { [ -e "$modload" ] || echo uinput | nova_as_root tee "$modload" >/dev/null; } &&
    { nova_as_root modprobe uinput || true; } &&
    nova_as_root udevadm control --reload &&
    nova_as_root udevadm trigger --subsystem-match=misc --action=change &&
    nova_as_root udevadm settle
    if [ -w /dev/uinput ]; then
        nova_ok "allowed for $(id -un)"
    else
        nova_bad "/dev/uinput is still not writable: log out and back in, then check again"
    fi
}

# ------------------------------------------------------------------ files
nova_install_files() {
    nova_step "Install Nova ($NOVA_MODE: $NOVA_LIBDIR)"
    local lib="$NOVA_DESTDIR$NOVA_LIBDIR" bin="$NOVA_DESTDIR$NOVA_BINDIR" f
    if [ ! -x "$NOVA_SRC/nova-server" ] && [ ! -f "$NOVA_SRC/nova-server" ]; then
        nova_bad "no nova-server next to this script ($NOVA_SRC)"
        return 1
    fi
    if [ "$NOVA_SRC" = "$lib" ]; then
        nova_ok "running from the installed copy"
        return 0
    fi
    nova_sys mkdir -p "$lib" "$bin" || { nova_bad "cannot create $lib"; return 1; }
    # Copy, then rename over the old file: a running nova-server keeps its own
    # copy until it restarts.
    nova_put() { nova_sys install -m "$1" "$2" "$3.new" && nova_sys mv -f "$3.new" "$3"; }
    if [ "$NOVA_MODE" = system ]; then
        # The binary on PATH; the folder holds a link to it so the helpers find
        # it beside them, and the host finds libnova_vaapi.so in ../lib/nova.
        nova_put 0755 "$NOVA_SRC/nova-server" "$bin/nova-server"
        nova_sys ln -sfn "$(nova_relpath "$NOVA_LIBDIR" "$NOVA_BINDIR")/nova-server" "$lib/nova-server"
    else
        nova_put 0755 "$NOVA_SRC/nova-server" "$lib/nova-server"
        ln -sfn "$lib/nova-server" "$bin/nova-server"
    fi
    [ -f "$NOVA_SRC/libnova_vaapi.so" ] && nova_put 0644 "$NOVA_SRC/libnova_vaapi.so" "$lib/libnova_vaapi.so"
    for f in "${NOVA_EXEC_FILES[@]}"; do [ -f "$NOVA_SRC/$f" ] && nova_put 0755 "$NOVA_SRC/$f" "$lib/$f"; done
    for f in "${NOVA_DATA_FILES[@]}"; do [ -f "$NOVA_SRC/$f" ] && nova_put 0644 "$NOVA_SRC/$f" "$lib/$f"; done
    # The uninstaller travels with a user install, so it can remove itself.
    [ "$NOVA_MODE" = user ] && nova_put 0755 "$NOVA_SRC/nova-install.sh" "$lib/nova-install.sh"
    [ "$NOVA_MODE" = user ] && [ -f "$NOVA_SRC/nova-uninstall.sh" ] && nova_put 0755 "$NOVA_SRC/nova-uninstall.sh" "$lib/nova-uninstall.sh"
    [ -f "$NOVA_SRC/60-nova-uinput.rules" ] && nova_put 0644 "$NOVA_SRC/60-nova-uinput.rules" "$lib/60-nova-uinput.rules"
    # Old launchers from Nova Setup that this layout replaces.
    rm -f "$lib/nova-setup.sh" 2>/dev/null || true
    if [ "$NOVA_MODE" = user ]; then
        nova_ok "nova-server is in $lib, and $bin/nova-server (on your PATH from your next terminal)"
    else
        nova_ok "nova-server is $NOVA_BINDIR/nova-server; helpers in $NOVA_LIBDIR"
    fi
}

# Path of directory $2 seen from directory $1 (both absolute).
nova_relpath() {
    if command -v realpath >/dev/null 2>&1 && realpath --relative-to=/ / >/dev/null 2>&1; then
        realpath -m --relative-to="$1" "$2"
    else
        echo "$2"
    fi
}

# ------------------------------------------------------------------ unit
# The same unit `nova-server service install` writes, from the binary itself,
# so there is one definition of it.
nova_write_unit() {
    [ "$NOVA_MODE" = system ] || return 0
    local unit="$NOVA_DESTDIR$NOVA_UNITDIR/nova.service" text
    text=$("$NOVA_SRC/nova-server" service unit "$NOVA_BINDIR/nova-server") || { nova_bad "could not make the systemd unit"; return 1; }
    nova_sys mkdir -p "$(dirname "$unit")" &&
    printf '%s\n' "$text" | nova_sys tee "$unit" >/dev/null &&
    nova_sys chmod 0644 "$unit" &&
    nova_ok "systemd user unit: $NOVA_UNITDIR/nova.service (not enabled: Nova asks on first launch)"
}

# ------------------------------------------------------------------ launchers
# nova_write_desktop_entries APPSDIR LIBDIR: the app-grid entries, all running
# helpers from LIBDIR. Used by this installer and by the .deb build.
nova_write_desktop_entries() {
    local apps=$1 lib=$2
    case "$lib" in
        *[\"\`\$\\%\ ]*)
            # A launcher's Exec= could hold most of these quoted, but not all.
            nova_bad "the path $lib has a character launchers cannot hold"
            return 1 ;;
    esac
    mkdir -p "$apps" || return 1
    cat > "$apps/nova.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Nova
GenericName=Game Streaming Host
Comment=Stream this desktop to Moonlight and Echo
Icon=nova
Exec=$lib/nova-launch.sh
Terminal=false
StartupNotify=false
Categories=Network;RemoteAccess;
Keywords=Moonlight;Echo;GameStream;Streaming;Remote;Host;
Actions=pair;view-log;live-log;log-folder;terminal;probe;

[Desktop Action pair]
Name=Pair a Device…
Exec=$lib/nova-pair.sh

[Desktop Action view-log]
Name=View Log
Exec=$lib/nova-log.sh

[Desktop Action live-log]
Name=Watch the Log Live
Exec=$lib/nova-log.sh --follow

[Desktop Action log-folder]
Name=Open Log Folder
Exec=$lib/nova-log.sh --folder

[Desktop Action terminal]
Name=Run in a Terminal Window
Exec=$lib/nova-host.sh

[Desktop Action probe]
Name=Check This PC
Exec=$lib/nova-probe.sh
EOF
    cat > "$apps/nova-pair.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Nova Pair
Comment=Type the PIN a Moonlight or Echo client shows while pairing
Icon=dialog-password
Exec=$lib/nova-pair.sh
Terminal=false
Categories=Network;RemoteAccess;
Keywords=Moonlight;Echo;PIN;Pairing;
EOF
    cat > "$apps/nova-log.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Nova Log
Comment=Open the Nova host's log, nova.log
Icon=text-x-generic
Exec=$lib/nova-log.sh
Terminal=false
Categories=Network;RemoteAccess;
Actions=live-log;log-folder;

[Desktop Action live-log]
Name=Watch the Log Live
Exec=$lib/nova-log.sh --follow

[Desktop Action log-folder]
Name=Open Log Folder
Exec=$lib/nova-log.sh --folder
EOF
    cat > "$apps/nova-probe.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Nova Probe
Comment=Check what this PC can stream with
Icon=utilities-system-monitor
Exec=$lib/nova-probe.sh
Terminal=false
Categories=Network;RemoteAccess;
EOF
    chmod 0644 "$apps"/nova.desktop "$apps"/nova-pair.desktop "$apps"/nova-log.desktop "$apps"/nova-probe.desktop
}

nova_install_icon() {
    [ -f "$NOVA_SRC/nova.png" ] || return 0
    nova_sys install -D -m 0644 "$NOVA_SRC/nova.png" "$NOVA_DESTDIR$NOVA_ICONDIR/nova.png"
    # A system theme folder has a cache to refresh; a user's never should
    # (a stale cache there hides icons added later).
    [ "$NOVA_MODE" = system ] && [ -z "$NOVA_DESTDIR" ] && command -v gtk-update-icon-cache >/dev/null 2>&1 &&
        [ -f "$(dirname "$(dirname "$NOVA_ICONDIR")")/index.theme" ] &&
        nova_as_root gtk-update-icon-cache -q "$(dirname "$(dirname "$NOVA_ICONDIR")")" 2>/dev/null
    return 0
}

nova_install_launchers() {
    nova_step "Launchers (app grid)"
    local apps="$NOVA_DESTDIR$NOVA_APPSDIR" tmp
    nova_install_icon
    if [ "$NOVA_MODE" = system ] && [ -z "$NOVA_DESTDIR" ]; then
        tmp=$(mktemp -d) || return 1
        nova_write_desktop_entries "$tmp" "$NOVA_LIBDIR" &&
            nova_as_root install -D -m 0644 -t "$apps" "$tmp"/*.desktop
        rm -rf "$tmp"
    else
        nova_write_desktop_entries "$apps" "$NOVA_LIBDIR" || return 1
    fi
    if [ "$NOVA_MODE" = user ]; then
        # Nova Setup's older entries: Nova Host is now the "Nova" entry.
        rm -f "$apps/nova-host.desktop"
        local desk; desk=$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")
        rm -f "$desk/nova-host.desktop" "$desk/nova-pair.desktop" "$desk/nova-log.desktop" "$desk/nova-probe.desktop"
    fi
    [ -z "$NOVA_DESTDIR" ] && command -v update-desktop-database >/dev/null 2>&1 &&
        nova_sys update-desktop-database -q "$apps" 2>/dev/null
    nova_ok "Nova, Nova Pair, Nova Log and Nova Probe are in the app grid (right-click Nova for more)"
}

# ------------------------------------------------------------------ sign-in
nova_enable_sign_in() {
    nova_step "Start Nova when you sign in"
    command -v systemctl >/dev/null 2>&1 || { nova_info "no systemd: start Nova from its launcher"; return 0; }
    local data="${NOVA_DATA_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/nova}"
    if "$NOVA_DESTDIR$NOVA_BINDIR/nova-server" service install | sed 's/^/  /'; then
        mkdir -p "$data" && : > "$data/.asked-start-at-sign-in"
    else
        nova_bad "could not enable the systemd user unit"
    fi
}

# After an update: a host already running restarts onto the new binary.
nova_restart_running() {
    command -v systemctl >/dev/null 2>&1 || return 0
    systemctl --user daemon-reload 2>/dev/null || true
    if systemctl --user is-active --quiet nova.service 2>/dev/null; then
        systemctl --user try-restart nova.service 2>/dev/null && nova_ok "restarted the running Nova onto this version"
    fi
}

# ------------------------------------------------------------------ probe
nova_run_probe() {
    nova_step "Probe"
    sh "$NOVA_DESTDIR$NOVA_LIBDIR/test-probe.sh"
}

# ------------------------------------------------------------------ uninstall
nova_uninstall() {
    nova_step "Remove Nova ($NOVA_MODE)"
    local lib="$NOVA_DESTDIR$NOVA_LIBDIR" bin="$NOVA_DESTDIR$NOVA_BINDIR" apps="$NOVA_DESTDIR$NOVA_APPSDIR"
    local nova="$lib/nova-server" data="${NOVA_DATA_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/nova}"
    if [ -z "$NOVA_DESTDIR" ]; then
        [ -x "$nova" ] && "$nova" service uninstall | sed 's/^/  /'
        pkill -TERM -u "$(id -u)" -x nova-server 2>/dev/null && nova_ok "stopped the running host"
    fi
    nova_sys rm -f "$apps/nova.desktop" "$apps/nova-pair.desktop" "$apps/nova-log.desktop" \
        "$apps/nova-probe.desktop" "$apps/nova-host.desktop" "$NOVA_DESTDIR$NOVA_ICONDIR/nova.png"
    if [ "$NOVA_MODE" = system ]; then
        nova_sys rm -f "$bin/nova-server" "$NOVA_DESTDIR$NOVA_UNITDIR/nova.service"
        [ -z "$NOVA_DESTDIR" ] && systemctl --user daemon-reload 2>/dev/null
    else
        [ -L "$bin/nova-server" ] && rm -f "$bin/nova-server"
    fi
    nova_sys rm -rf "$lib"
    [ -z "$NOVA_DESTDIR" ] && command -v update-desktop-database >/dev/null 2>&1 &&
        nova_sys update-desktop-database -q "$apps" 2>/dev/null
    nova_ok "Nova is removed ($NOVA_MODE install)"
    echo "  Kept: $data (pairings, settings, nova.log). Remove it with: rm -r '$data'"
    echo "  Kept: the uinput rule and packages. Remove the rule with:"
    echo "    sudo rm $NOVA_UDEVDIR/60-nova-uinput.rules $NOVA_MODLOADDIR/nova-uinput.conf"
}

# ------------------------------------------------------------------ main
nova_usage() { sed -n '2,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

nova_main() {
    local deps=1 uinput=1 launchers=1 probe=1 sign_in=0 uninstall=0 a
    for a in "$@"; do
        case "$a" in
            --user) NOVA_MODE=user ;;
            --system) NOVA_MODE=system ;;
            --prefix=*) NOVA_PREFIX=${a#*=} ;;
            --destdir=*) NOVA_DESTDIR=${a#*=}; deps=0; probe=0 ;;
            --no-deps) deps=0 ;;
            --no-uinput) uinput=0 ;;
            --no-launchers) launchers=0 ;;
            --no-probe) probe=0 ;;
            --start-at-sign-in) sign_in=1 ;;
            --uninstall) uninstall=1 ;;
            -y|--yes) NOVA_ASSUME_YES=1 ;;
            -h|--help) nova_usage; return 0 ;;
            *) echo "unknown option: $a" >&2; nova_usage >&2; return 2 ;;
        esac
    done
    if [ -n "$NOVA_DESTDIR" ] && [ "$NOVA_MODE" != system ]; then
        echo "--destdir needs --system" >&2; return 2
    fi
    NOVA_DESTDIR=${NOVA_DESTDIR%/}
    nova_layout

    if [ "$uninstall" = 1 ]; then
        nova_uninstall
        return 0
    fi
    if [ -z "$NOVA_DESTDIR" ] && [ "$NOVA_MODE" = user ] && command -v dpkg-query >/dev/null 2>&1 &&
        dpkg-query -W -f='${Status}' nova-server 2>/dev/null | grep -q "install ok installed"; then
        nova_info "the nova-server .deb is installed too: the app grid will show both until one is removed"
    fi

    [ "$deps" = 1 ] && nova_install_deps
    [ -z "$NOVA_DESTDIR" ] && nova_check_nvidia
    [ -z "$NOVA_DESTDIR" ] && [ "$deps" = 1 ] && nova_check_portal
    [ "$uinput" = 1 ] && nova_install_uinput
    nova_install_files || return 1
    nova_write_unit
    [ "$launchers" = 1 ] && nova_install_launchers
    if [ -z "$NOVA_DESTDIR" ]; then
        nova_restart_running
        [ "$sign_in" = 1 ] && nova_enable_sign_in
    fi
    local rc=0
    if [ "$probe" = 1 ]; then nova_run_probe; rc=$?; fi

    echo
    if [ -n "$NOVA_DESTDIR" ]; then
        echo "Staged into $NOVA_DESTDIR$NOVA_PREFIX."
    elif [ "$NOVA_PROBLEMS" -eq 0 ]; then
        echo "Done. Start Nova from the app grid (\"Nova\"); its icon appears by the clock."
        echo "The first launch asks whether Nova should start whenever you sign in."
    else
        echo "Finished with $NOVA_PROBLEMS thing(s) to fix: see the ❌ lines above."
    fi
    [ "$NOVA_PROBLEMS" -eq 0 ] || [ "$rc" -ne 0 ] || rc=1
    return "$rc"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    nova_main "$@"
    exit $?
fi
