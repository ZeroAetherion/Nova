#!/bin/sh
# Nova — first-boot check of a Linux PC as a Nova host.
#
#   ./test-probe.sh
#
# Runs `nova-server probe` from this folder and says, line by line, what will
# work and what is missing. It changes nothing on the system and needs no root.
#
# Exit codes (the same as `nova-server probe`):
#   0  hardware streaming is available (an NVENC or VA-API encoder + the screen-capture portal)
#   1  Nova would run, but stream its built-in test pattern (see the FAIL lines)
#   2  Nova cannot run here yet (a missing library, or libnova_vaapi.so failed to load)
#
# POSIX sh and coreutils only, so it runs the same on Ubuntu, Fedora, Arch,
# openSUSE and anything built from them.

set -u
HERE=$(cd "$(dirname "$0")" && pwd)
BIN="$HERE/nova-server"
LIB="$HERE/libnova_vaapi.so"

if [ -t 1 ]; then
    G=$(printf '\033[32m'); R=$(printf '\033[31m'); Y=$(printf '\033[33m'); B=$(printf '\033[1m'); N=$(printf '\033[0m')
else
    G=; R=; Y=; B=; N=
fi
pass() { printf '  %sPASS%s  %s\n' "$G" "$N" "$1"; }
fail() { printf '  %sFAIL%s  %s\n' "$R" "$N" "$1"; [ -n "${2:-}" ] && printf '        -> %s\n' "$2"; return 0; }
warn() { printf '  %sWARN%s  %s\n' "$Y" "$N" "$1"; [ -n "${2:-}" ] && printf '        -> %s\n' "$2"; return 0; }
info() { printf '        %s\n' "$1"; }
section() { printf '\n%s%s%s\n' "$B" "$1" "$N"; }

# What to install for a missing library, by package family.
hint() {
    if command -v apt-get >/dev/null 2>&1; then echo "sudo apt install $1"
    elif command -v dnf >/dev/null 2>&1; then echo "sudo dnf install $2"
    elif command -v pacman >/dev/null 2>&1; then echo "sudo pacman -S $3"
    elif command -v zypper >/dev/null 2>&1; then echo "sudo zypper install $4"
    else echo "install the package that provides $5"
    fi
}

printf '%sNova Linux host check%s\n' "$B" "$N"
[ -r /etc/os-release ] && . /etc/os-release && info "System: ${PRETTY_NAME:-unknown}, kernel $(uname -r), $(uname -m)"
info "Desktop: ${XDG_CURRENT_DESKTOP:-unknown} on ${XDG_SESSION_TYPE:-unknown}"
[ -r "$HERE/BUILD-INFO.txt" ] && info "Bundle: $(head -n 1 "$HERE/BUILD-INFO.txt")"

# ── 1. The files themselves ───────────────────────────────────────────────────
section "1. Bundle"
[ "$(uname -m)" = x86_64 ] && pass "x86_64 CPU" || fail "this bundle is built for x86_64, not $(uname -m)"
if [ -f "$BIN" ]; then
    [ -x "$BIN" ] || chmod +x "$BIN" 2>/dev/null
    if [ -x "$BIN" ]; then pass "nova-server present"
    else fail "nova-server is not executable" "extract the tarball into your home folder, not onto a FAT/NTFS USB drive"; fi
else
    fail "nova-server missing from $HERE"
fi
[ -f "$LIB" ] && pass "libnova_vaapi.so present (found beside nova-server, as the host looks for it)" \
              || fail "libnova_vaapi.so missing from $HERE"

# ── 2. Shared libraries: does everything the binaries need exist here? ────────
section "2. System libraries"
missing=0
for f in "$BIN" "$LIB"; do
    [ -f "$f" ] || continue
    out=$(ldd "$f" 2>&1)
    nf=$(printf '%s\n' "$out" | grep -E 'not found' || true)
    if [ -z "$nf" ]; then
        pass "$(basename "$f"): every shared library resolves"
        continue
    fi
    missing=1
    printf '%s\n' "$nf" | while IFS= read -r line; do
        case "$line" in
            *GLIBC_*) fail "$(basename "$f"): $line" "this system's C library is older than the build machine's (Ubuntu 24.04, glibc 2.39)";;
            *libpipewire*) fail "$(basename "$f"): libpipewire-0.3 not found" "$(hint libpipewire-0.3-0t64 pipewire-libs libpipewire libpipewire-0_3-0 libpipewire-0.3.so.0)";;
            *libopus*) fail "$(basename "$f"): libopus not found" "$(hint libopus0 opus opus libopus0 libopus.so.0)";;
            *libva-drm*) fail "$(basename "$f"): libva-drm not found" "$(hint libva-drm2 libva libva libva-drm2 libva-drm.so.2)";;
            *libva*) fail "$(basename "$f"): libva not found" "$(hint libva2 libva libva libva2 libva.so.2)";;
            *) fail "$(basename "$f"): $line";;
        esac
    done
done

# ── 3. GPU and VA-API drivers (what probe will choose from) ───────────────────
section "3. GPUs"
nodes=$(ls /dev/dri/renderD* 2>/dev/null || true)
if [ -z "$nodes" ]; then
    fail "no /dev/dri/renderD* render node" "no GPU driver is loaded (a VM or a server without graphics?)"
else
    for n in $nodes; do
        drv=$(basename "$(readlink -f "/sys/class/drm/$(basename "$n")/device/driver" 2>/dev/null)" 2>/dev/null)
        if [ -r "$n" ] && [ -w "$n" ]; then acc="accessible"; else acc="NOT accessible to $(id -un)"; fi
        case "$drv" in
            amdgpu|i915|xe) info "$n: $drv ($acc) — VA-API encode via Mesa / intel-media-driver";;
            nvidia) info "$n: nvidia ($acc) — Nova encodes here with NVENC (see the probe's NVENC line)";;
            nouveau) info "$n: nouveau ($acc) — no hardware encode on nouveau; NVENC needs NVIDIA's own driver";;
            *) info "$n: ${drv:-unknown driver} ($acc)";;
        esac
    done
fi
drivers=$(ls /usr/lib/x86_64-linux-gnu/dri/*_drv_video.so /usr/lib64/dri/*_drv_video.so /usr/lib/dri/*_drv_video.so 2>/dev/null | xargs -r -n1 basename 2>/dev/null | sort -u | tr '\n' ' ')
if [ -n "$drivers" ]; then
    info "VA-API drivers installed: $drivers"
else
    warn "no VA-API driver found in the usual folders" \
         "AMD: $(hint mesa-va-drivers mesa-va-drivers libva-mesa-driver libva-mesa-driver 'the Mesa VA-API driver'); Intel: $(hint intel-media-va-driver intel-media-driver intel-media-driver intel-media-driver 'the Intel media driver')"
fi

# ── 4. nova-server probe ──────────────────────────────────────────────────────
section "4. nova-server probe"
if [ ! -x "$BIN" ] || [ "$missing" -ne 0 ]; then
    fail "skipped — fix the FAIL lines above first"
    rc=2
else
    info "$("$BIN" --version 2>&1)"
    out=$("$BIN" probe 2>&1); rc=$?
    printf '%s\n' "$out" | while IFS= read -r line; do
        case "$line" in
            "✅ "*) pass "${line#✅ }";;
            "❌ "*) fail "${line#❌ }";;
            "") ;;
            *) info "$line";;
        esac
    done
    case "$out" in
        *"❌ Input"*)
            info "uinput (remote mouse/keyboard) — once, as root:"
            info "  sudo cp '$HERE/60-nova-uinput.rules' /etc/udev/rules.d/ && sudo udevadm control --reload && sudo modprobe uinput && sudo udevadm trigger"
            info "  then log out and back in (or reboot) and run this check again"
            info "  (or run nova-setup.sh, which does all of this for you)";;
    esac
fi

# ── Verdict ───────────────────────────────────────────────────────────────────
section "Result"
case "$rc" in
    0) printf '  %sREADY%s — this PC can host Nova with hardware encoding. Start it with:  %s/nova-server\n' "$G" "$N" "$HERE";;
    1) printf '  %sPARTIAL%s — Nova runs here but would stream its TEST PATTERN until the FAIL lines above are fixed.\n' "$Y" "$N";;
    *) printf '  %sNOT READY%s — Nova cannot run here yet; fix the FAIL lines above.\n' "$R" "$N"; rc=2;;
esac
info "(probe exit code $rc; the full output above is what to send back if something looks wrong)"
exit "$rc"
