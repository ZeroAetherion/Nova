#!/usr/bin/env bash
# Build nova-server_<version>-1_amd64.deb from a finished release build:
#
#   build-deb.sh <dir with nova-server + libnova_vaapi.so> <output dir>
#
# The file layout comes from nova-install.sh (--system --prefix=/usr
# --destdir), so the package and the universal installer install the same
# thing. Needs dpkg-dev (dpkg-shlibdeps) and fakeroot; lintian checks the
# result when it is installed. Build on the oldest Ubuntu the package should
# install on (CI: ubuntu-24.04): dpkg-shlibdeps writes the library versions
# of the build system into Depends.
set -euo pipefail
umask 022

bin_dir=$(cd "${1:?usage: build-deb.sh <bin dir> <out dir>}" && pwd)
mkdir -p "${2:?usage: build-deb.sh <bin dir> <out dir>}"
out_dir=$(cd "$2" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)

pkg=nova-server
upstream=$("$bin_dir/nova-server" --version | awk '{print $2}')
version="$upstream-${NOVA_DEB_REVISION:-1}"
arch=$(dpkg --print-architecture)
maintainer=${NOVA_DEB_MAINTAINER:-"ZeroAetherion <ZeroAetherion@users.noreply.github.com>"}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
src="$work/src"
root="$work/root"
mkdir -p "$src" "$root"

# ---------------------------------------------------------------- sources
# Text from a Windows checkout may carry CRLF; the package never does.
install -m 0755 "$bin_dir/nova-server" "$src/nova-server"
install -m 0644 "$bin_dir/libnova_vaapi.so" "$src/libnova_vaapi.so"
strip --strip-unneeded "$src/libnova_vaapi.so"
cp "$here/nova.png" "$src/nova.png"
for f in nova-install.sh nova-launch.sh nova-host.sh nova-pair.sh nova-probe.sh nova-log.sh \
         test-probe.sh nova-term.sh 60-nova-uinput.rules; do
    tr -d '\r' < "$here/$f" > "$src/$f"
done

# ---------------------------------------------------------------- payload
NOVA_SRC="$src" bash "$src/nova-install.sh" --system --prefix=/usr --destdir="$root" \
    --no-deps --no-probe >/dev/null
# The package manager installs the rule, not the bundle's copy beside the
# helpers.
rm -f "$root/usr/lib/nova/60-nova-uinput.rules"

doc="$root/usr/share/doc/$pkg"
install -d "$doc" "$root/usr/share/man/man1" "$root/usr/share/lintian/overrides"
gzip -9n < "$here/nova-server.1" > "$root/usr/share/man/man1/nova-server.1.gz"

cat > "$work/changelog" <<EOF
$pkg ($version) unstable; urgency=medium

  * Nova $upstream for Linux: NVENC with zero-copy DMA-BUF capture, VA-API,
    HDR10 on NVENC (offered only for real HDR capture), PipeWire audio with a
    ghost sink, uinput keyboard, mouse and Xbox 360 gamepads with rumble, tray
    icon, start at sign-in (opt-in).

 -- $maintainer  $(date -R)
EOF
gzip -9n < "$work/changelog" > "$doc/changelog.Debian.gz"

{
    cat <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Nova
Upstream-Contact: https://github.com/ZeroAetherion/Nova/issues
Source: https://github.com/ZeroAetherion/Nova

Files: *
Copyright: 2026 Bobby "Zero" Spicer
License: MIT or Apache-2.0

Files: usr/lib/nova/libnova_vaapi.so
Copyright: 2000-2026 the FFmpeg developers
           2026 Bobby "Zero" Spicer
License: LGPL-2.1+
Comment: libnova_vaapi.so contains FFmpeg 7.1 (its VA-API encoders only),
 linked statically. The FFmpeg source is https://ffmpeg.org/releases/;
 nova-server/vaapi/build.sh in Nova's source builds this library from it.

Files: usr/bin/nova-server
Copyright: 2026 Bobby "Zero" Spicer
           2010-2026 NVIDIA Corporation (Video Codec SDK headers and samples)
License: MIT or Apache-2.0
Comment: The Rust crates linked into nova-server, and their licences, are
 listed in /usr/share/doc/nova-server/RUST_CRATES.md.

License: MIT
EOF
    sed -e 's/^$/./' -e 's/^/ /' "$repo/LICENSE-MIT"
    echo
    echo "License: Apache-2.0"
    echo " On Debian systems the full text of the Apache License 2.0 is in"
    echo " /usr/share/common-licenses/Apache-2.0."
    echo
    echo "License: LGPL-2.1+"
    echo " This library is free software; you can redistribute it and/or modify it"
    echo " under the terms of the GNU Lesser General Public License as published by"
    echo " the Free Software Foundation; either version 2.1 of the License, or (at"
    echo " your option) any later version."
    echo " ."
    echo " On Debian systems the full text of the GNU Lesser General Public License"
    echo " version 2.1 is in /usr/share/common-licenses/LGPL-2.1."
} > "$doc/copyright"
[ -f "$repo/licenses/RUST_CRATES_HOST.md" ] && tr -d '\r' < "$repo/licenses/RUST_CRATES_HOST.md" > "$doc/RUST_CRATES.md"

# Tags that describe a deliberate choice, not a packaging mistake.
cat > "$root/usr/share/lintian/overrides/$pkg" <<EOF
# libnova_vaapi.so links FFmpeg's VA-API encoders statically on purpose: it
# is a private, dlopen'd plugin that must not change with the system's
# FFmpeg ABI, and it exports only its own nova_vaapi_* functions.
$pkg: embedded-library libavutil [usr/lib/nova/libnova_vaapi.so]
# The rule grants the signed-in user /dev/uinput; there is no hardware to
# claim with a modalias.
$pkg: appstream-metadata-missing-modalias-provide usr/lib/udev/rules.d/60-nova-uinput.rules
# Not uploaded to Debian; there is no bug to close.
$pkg: initial-upload-closes-no-bugs [usr/share/doc/nova-server/changelog.Debian.gz:*]
# The user unit is never enabled by the package: each user opts in from Nova's
# first launch or its tray icon. The maintainer scripts only reload running
# user managers, restart a unit that was running, and stop it on removal.
$pkg: maintainer-script-calls-systemctl [postinst:*]
$pkg: maintainer-script-calls-systemctl [prerm:*]
EOF

# ---------------------------------------------------------------- control
install -d -m 0755 "$root/DEBIAN"
mkdir -p "$work/shlibs/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$pkg" "$pkg" > "$work/shlibs/debian/control"
shlibs=$(cd "$work/shlibs" && dpkg-shlibdeps -O -e"$root/usr/bin/nova-server" -e"$root/usr/lib/nova/libnova_vaapi.so" 2>/dev/null |
    sed -n 's/^shlibs:Depends=//p')
depends="$shlibs, pipewire, wireplumber | pipewire-media-session, xdg-desktop-portal, udev"
installed_size=$(du -sk --exclude=DEBIAN "$root" | cut -f1)

cat > "$root/DEBIAN/control" <<EOF
Package: $pkg
Version: $version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $installed_size
Depends: $depends
Recommends: mesa-va-drivers | va-driver-all | va-driver, zenity | kdialog, libnotify-bin
Suggests: intel-media-va-driver
Section: net
Priority: optional
Homepage: https://github.com/ZeroAetherion/Nova
Description: game-streaming host for Moonlight and Echo clients
 Nova streams this computer's desktop, games and audio to Moonlight clients
 (the GameStream protocol) and to Nova's own Echo clients, encoding on the
 GPU: NVENC on NVIDIA, VA-API on AMD and Intel.
 .
 It runs in the signed-in user's desktop session. The screen is captured
 through the xdg-desktop-portal ScreenCast interface and PipeWire, the remote
 keyboard, mouse and gamepads are virtual devices on /dev/uinput, and a tray
 icon offers pairing, the log and starting Nova at sign-in.
EOF

# Every logged-in user's systemd user manager, by name (as root, systemctl
# --user -M NAME@ reaches it).
user_managers='nova_user_managers() {
    for d in /run/user/[0-9]*; do
        [ -S "$d/systemd/private" ] || continue
        getent passwd "${d##*/}" | cut -d: -f1
    done
}'

cat > "$root/DEBIAN/postinst" <<EOF
#!/bin/sh
set -e

$user_managers

if [ "\$1" = configure ]; then
    # Remote keyboard, mouse and gamepads: the uinput rule and module.
    if [ -d /run/udev ] && command -v udevadm >/dev/null 2>&1; then
        udevadm control --reload-rules || true
        modprobe uinput 2>/dev/null || true
        udevadm trigger --subsystem-match=misc --action=change 2>/dev/null || true
    fi
    # Running sessions see the new unit; on an upgrade, a Nova started by its
    # unit restarts onto the new binary (a hand-started one at its next start).
    if command -v systemctl >/dev/null 2>&1; then
        for user in \$(nova_user_managers); do
            systemctl --user -M "\$user@" daemon-reload >/dev/null 2>&1 || true
            if [ -n "\$2" ]; then
                systemctl --user -M "\$user@" try-restart nova.service >/dev/null 2>&1 || true
            fi
        done
    fi
fi
exit 0
EOF

cat > "$root/DEBIAN/prerm" <<EOF
#!/bin/sh
set -e

$user_managers

if [ "\$1" = remove ]; then
    # Stop Nova for everyone signed in, and stop starting it at their sign-in.
    # A stopped host restores the audio output it took for the stream.
    if command -v systemctl >/dev/null 2>&1; then
        for user in \$(nova_user_managers); do
            systemctl --user -M "\$user@" disable --now nova.service >/dev/null 2>&1 || true
        done
    fi
    pkill -TERM -x nova-server 2>/dev/null || true
fi
exit 0
EOF

cat > "$root/DEBIAN/postrm" <<EOF
#!/bin/sh
set -e

$user_managers

case "\$1" in
    remove|purge)
        if [ -d /run/udev ] && command -v udevadm >/dev/null 2>&1; then
            udevadm control --reload-rules || true
        fi
        if command -v systemctl >/dev/null 2>&1; then
            for user in \$(nova_user_managers); do
                systemctl --user -M "\$user@" daemon-reload >/dev/null 2>&1 || true
            done
        fi
        ;;
esac
exit 0
EOF
chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm" "$root/DEBIAN/postrm"

(cd "$root" && find . -path ./DEBIAN -prune -o -type f -printf '%P\0' | sort -z | xargs -0 md5sum) > "$root/DEBIAN/md5sums"
chmod 0644 "$root/DEBIAN/md5sums" "$root/DEBIAN/control"
find "$root" -type d -exec chmod 0755 {} +
find "$root/usr" -type f ! -perm /111 -exec chmod 0644 {} +

deb="$out_dir/${pkg}_${version}_${arch}.deb"
fakeroot dpkg-deb --build -Zxz "$root" "$deb" >/dev/null
echo "$deb"
dpkg-deb --info "$deb" | sed -n '/Package:/,$p'

if command -v lintian >/dev/null 2>&1; then
    echo "== lintian"
    lintian --info --display-info --pedantic "$deb" || true
fi
