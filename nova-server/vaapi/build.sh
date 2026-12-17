#!/usr/bin/env bash
# Build libnova_vaapi.so: nova_vaapi.c + a minimal static FFmpeg that holds
# the h264/hevc/av1 VA-API encoders and nothing else.
#
#   nova-server/vaapi/build.sh <output dir> [work dir]
#
# Needs a C compiler, make, pkg-config and libva headers (libva-dev). The
# FFmpeg source is downloaded once and checked against a pinned SHA-256; the
# static FFmpeg build is reused while this script's FFmpeg settings are
# unchanged. The library links libva/libva-drm dynamically — the host
# dlopen()s it, so those stay out of `nova-server`'s own NEEDED list.
set -euo pipefail

FFMPEG_VERSION=7.1.6
FFMPEG_SHA256=d1406dea139dba8b99409d78222272fe25fe30cc5dad7e11c70874f45e4ed17f
FFMPEG_CONFIGURE=(
  --enable-static --disable-shared --enable-pic
  --disable-autodetect --disable-everything
  --disable-programs --disable-doc --disable-debug
  --disable-avdevice --disable-avformat --disable-avfilter
  --disable-swscale --disable-swresample --disable-postproc
  --disable-network --disable-x86asm
  --enable-vaapi
  --enable-encoder=h264_vaapi,hevc_vaapi,av1_vaapi
)

out=${1:?usage: build.sh <output dir> [work dir]}
here=$(cd "$(dirname "$0")" && pwd)
work=${2:-${NOVA_VAAPI_WORK:-$here/../../target/nova-vaapi-work}}
mkdir -p "$out" "$work"
out=$(cd "$out" && pwd)
work=$(cd "$work" && pwd)

stamp=$(printf '%s\n' "$FFMPEG_VERSION" "${FFMPEG_CONFIGURE[@]}" | sha256sum | cut -c1-16)
prefix=$work/ffmpeg-$FFMPEG_VERSION-$stamp

if [ ! -f "$prefix/lib/libavcodec.a" ]; then
  tarball=$work/ffmpeg-$FFMPEG_VERSION.tar.xz
  if [ ! -f "$tarball" ]; then
    echo "⬇️  FFmpeg $FFMPEG_VERSION"
    curl -fsSL -o "$tarball.part" "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
    mv "$tarball.part" "$tarball"
  fi
  echo "$FFMPEG_SHA256  $tarball" | sha256sum -c --quiet
  src=$work/ffmpeg-$FFMPEG_VERSION-src
  rm -rf "$src" && mkdir -p "$src"
  tar -xf "$tarball" -C "$src" --strip-components=1
  echo "🔧 FFmpeg $FFMPEG_VERSION (VA-API encoders only)"
  (cd "$src" && ./configure --prefix="$prefix" "${FFMPEG_CONFIGURE[@]}" >"$work/configure.log" 2>&1) || {
    tail -40 "$work/configure.log" "$src/ffbuild/config.log" 2>/dev/null
    exit 1
  }
  for e in h264_vaapi hevc_vaapi av1_vaapi; do
    grep -q "^CONFIG_$(echo "$e" | tr a-z A-Z)_ENCODER=yes" "$src/ffbuild/config.mak" || {
      echo "❌ FFmpeg configure left out $e (libva too old for it?)"
      exit 1
    }
  done
  make -C "$src" -j"$(nproc)" >"$work/make.log" 2>&1 || { tail -40 "$work/make.log"; exit 1; }
  make -C "$src" install >>"$work/make.log" 2>&1
  rm -rf "$src"
fi

echo "🔗 libnova_vaapi.so"
# shellcheck disable=SC2046
${CC:-cc} -O2 -fPIC -shared -fvisibility=hidden -Wall -Wextra -Wno-unused-parameter \
  -o "$out/libnova_vaapi.so" "$here/nova_vaapi.c" \
  -I"$prefix/include" $(pkg-config --cflags libva libva-drm) \
  "$prefix/lib/libavcodec.a" "$prefix/lib/libavutil.a" \
  $(pkg-config --libs libva libva-drm) -lm -pthread \
  -Wl,--version-script="$here/exports.map" -Wl,--exclude-libs,ALL \
  -Wl,-z,defs -Wl,--as-needed -Wl,-soname,libnova_vaapi.so -s
ls -l "$out/libnova_vaapi.so"
