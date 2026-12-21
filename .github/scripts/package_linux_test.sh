#!/usr/bin/env bash
# Assemble the portable Linux test bundle from a finished release build:
#
#   package_linux_test.sh <dir with nova-server + libnova_vaapi.so> <output dir>
#
# Produces <output dir>/nova-linux-test/ and <output dir>/nova-linux-test.tar.gz.
# CI runs it on ubuntu-24.04 (glibc 2.39), which is what the bundle promises
# to run on and newer; build it anywhere newer and that promise is wrong, so
# BUILD-INFO.txt records the glibc the binaries actually need.
set -euo pipefail

bin_dir=${1:?usage: package_linux_test.sh <bin dir> <out dir>}
out_dir=${2:?usage: package_linux_test.sh <bin dir> <out dir>}
repo=$(cd "$(dirname "$0")/../.." && pwd)
name=nova-linux-test
stage="$out_dir/$name"

rm -rf "$stage" "$out_dir/$name.tar.gz"
mkdir -p "$stage"

install -m 0755 "$bin_dir/nova-server"       "$stage/nova-server"
install -m 0755 "$bin_dir/libnova_vaapi.so"  "$stage/libnova_vaapi.so"
# The launcher icon (binary: copied as is, unlike the text below).
install -m 0644 "$repo/nova-server/packaging/linux/nova.png" "$stage/nova.png"
# A Windows checkout may carry CRLF text; the bundle never does. The nova-*.sh
# helpers and "Nova Setup.desktop" are the click-to-run versions of what the
# README says to type (see nova-setup.sh); nova-install.sh is the universal
# installer behind it (apt, dnf, pacman, zypper).
scripts="nova-install.sh test-probe.sh nova-setup.sh nova-launch.sh nova-host.sh nova-pair.sh nova-probe.sh nova-log.sh nova-uninstall.sh"
for f in $scripts nova-term.sh 60-nova-uinput.rules README-test.txt "Nova Setup.desktop"; do
    case "$f" in
        README-test.txt) dst=README.txt ;;
        *) dst=$f ;;
    esac
    tr -d '\r' < "$repo/nova-server/packaging/linux/$f" > "$stage/$dst"
    case " $scripts Nova Setup.desktop " in
        *" $f "*) chmod 0755 "$stage/$dst" ;;
        *) chmod 0644 "$stage/$dst" ;;
    esac
done

needed() { readelf -d "$1" | awk '/\(NEEDED\)/ { gsub(/[][]/, "", $NF); printf "%s ", $NF }'; }
max_glibc() { objdump -T "$1" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1; }
commit=$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || echo unknown)
version=$("$stage/nova-server" --version 2>/dev/null || echo "nova-server ?")
os=$( . /etc/os-release 2>/dev/null && echo "$PRETTY_NAME" || uname -s)
{
    echo "$version, commit $commit, built $(date -u +%Y-%m-%dT%H:%MZ) on $os"
    echo "glibc on the build system: $(ldd --version 2>&1 | head -n 1)"
    echo "nova-server needs:      $(max_glibc "$stage/nova-server") — $(needed "$stage/nova-server")"
    echo "libnova_vaapi.so needs: $(max_glibc "$stage/libnova_vaapi.so") — $(needed "$stage/libnova_vaapi.so")"
} > "$stage/BUILD-INFO.txt"

(cd "$stage" && sha256sum nova-server libnova_vaapi.so $scripts nova-term.sh "Nova Setup.desktop" \
    60-nova-uinput.rules nova.png README.txt BUILD-INFO.txt > SHA256SUMS)

tar -C "$out_dir" --owner=0 --group=0 --numeric-owner --sort=name -czf "$out_dir/$name.tar.gz" "$name"
cat "$stage/BUILD-INFO.txt"
ls -l "$out_dir/$name.tar.gz"
sha256sum "$out_dir/$name.tar.gz"
