#!/usr/bin/env bash
# Linux end to end: the real Master with its in-process Worker, which on a
# runner (no GPU, no desktop portal) must fall back to the test pattern by
# itself, driven by real clients over the real network stack on this machine.
#
#   1. mDNS      — `nova-server browse` must see both records (_nvstream, _echo).
#   2. Pairing   — echo-client pairs over GameStream pairing (HTTP 47989 +
#                  HTTPS 47984); the PIN is answered with `nova-server pin`,
#                  which relays it Worker → Master over the IPC sockets.
#   3. Echo      — LAN rendezvous on the Echo RPC port (48011), mutual TLS,
#                  a granted session, sealed video over the punched path.
#   4. GameStream— /launch + the RTSP handshake (48010) + RTP video (47998),
#                  as Moonlight drives it (gamestream_smoke.py).
#   5. Both received bitstreams are decoded with ffmpeg and their pixels checked.
#   6. SIGTERM   — the host shuts down cleanly (exit 0).
#
# Usage: linux_e2e.sh [BIN_DIR]   (default target/release)
set -euo pipefail
BIN=${1:-target/release}
SCRIPTS=$(cd "$(dirname "$0")" && pwd)
CHECK=${CHECK:-"python3 $SCRIPTS/check_test_pattern.py"}
WORK=$(mktemp -d)
export NOVA_DATA_DIR=$WORK/host XDG_RUNTIME_DIR=$WORK/run
mkdir -m 700 "$XDG_RUNTIME_DIR"
IP=$(hostname -I | awk '{print $1}')
W=1280 H=720 FPS=60 SECS=5

step() { echo; echo "━━ $*"; }

"$BIN/nova-server" > "$WORK/host.log" 2>&1 &
HOST=$!
dump_host_log() { echo; echo "━━ host log"; cat "$WORK/host.log"; }
trap 'kill "$HOST" 2>/dev/null || true; dump_host_log' EXIT

step "host started (pid $HOST) on $IP — waiting for the pairing port"
for _ in $(seq 100); do
  (exec 3<>"/dev/tcp/$IP/47989") 2>/dev/null && break
  sleep 0.2
done
grep -q "Video: streaming the test pattern" "$WORK/host.log" || {
  echo "::error::the host did not fall back to the test pattern"
  exit 1
}

step "1. mDNS"
"$BIN/nova-server" browse 20

step "2. pairing"
"$BIN/echo-client" --data-dir "$WORK/client" pair --host "$IP" --pin 4711 --name ci-runner \
  > "$WORK/pair.log" 2>&1 &
PAIR=$!
sleep 2
"$BIN/nova-server" pin 4711 ci-runner
wait "$PAIR" || { cat "$WORK/pair.log"; exit 1; }
cat "$WORK/pair.log"
FP=$(grep -A1 "Nova's fingerprint" "$WORK/pair.log" | tail -1 | tr -d ' ')
[ ${#FP} -eq 64 ] || { echo "no host fingerprint in the pairing output"; exit 1; }

step "3. Echo session"
# The relay arguments are required by the CLI but never contacted: the LAN
# rendezvous succeeds first.
"$BIN/echo-client" --data-dir "$WORK/client" stream --host "$FP" --lan "$IP" --control "$IP:48011" \
  --relay https://127.0.0.1:9/v1/signal --relay-pin 00 \
  --codec h264 --res "${W}x${H}" --fps "$FPS" --seconds "$SECS" --dump "$WORK/echo.h264" \
  | tee "$WORK/echo.log"
grep -q "Session 1 granted — ${W}x${H}@${FPS} h264" "$WORK/echo.log"

step "4. GameStream session"
python3 "$SCRIPTS/gamestream_smoke.py" "$IP" "$WORK/client/echo.cert.der" "$WORK/client/echo.key.der" \
  "$WORK/gamestream.h264" "$W" "$H" "$FPS" "$SECS"

step "5. decode both streams"
MIN=$((FPS * (SECS - 2)))
$CHECK "$WORK/echo.h264" "$W" "$H" "$MIN"
$CHECK "$WORK/gamestream.h264" "$W" "$H" "$MIN"

step "6. shutdown"
kill -TERM "$HOST"
wait "$HOST"
trap dump_host_log EXIT
grep -q "SIGTERM — stopping" "$WORK/host.log"
# The same run, in the host's own log file (each line time-stamped there).
LOG=$("$BIN/nova-server" log-path)
[ "$LOG" = "$NOVA_DATA_DIR/nova.log" ] || { echo "::error::log-path says $LOG"; exit 1; }
for want in "Video: streaming the test pattern" "Worker: streaming" "SIGTERM — stopping"; do
  grep -q "$want" "$LOG" || { echo "::error::nova.log lacks: $want"; tail -n 40 "$LOG"; exit 1; }
done
echo "nova.log: $(wc -l < "$LOG") lines, all of the run"
cp "$WORK/echo.h264" "$WORK/gamestream.h264" "${E2E_KEEP:-$WORK}/" 2>/dev/null || true
echo
echo "✅ Linux end-to-end passed"
