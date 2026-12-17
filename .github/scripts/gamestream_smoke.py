#!/usr/bin/env python3
"""A minimal GameStream (Moonlight-protocol) client, for the Linux CI job.

Drives a session the way moonlight-common-c does, as far as the video
stream: HTTPS /serverinfo and /launch with a paired client certificate, the
RTSP handshake on 48010 (one request per connection, as Moonlight sends it),
UDP pings to 47998 until the host learns the address, then reassembles the
NV_VIDEO_PACKET datagrams into frames and writes the Annex B bitstream to a
file for a decoder to check. Ends the session with /cancel.

Not covered: the ENet control stream (input, loss reports), audio, and
FEC repair (a loopback run loses nothing, so only data shards are used).

Standard library only. Usage:
  gamestream_smoke.py HOST CERT.der KEY.der OUT.h264 WIDTH HEIGHT FPS SECONDS
"""
import base64
import http.client
import os
import re
import socket
import ssl
import struct
import sys
import tempfile
import time

host, cert_der, key_der, out_path = sys.argv[1:5]
width, height, fps, seconds = (int(v) for v in sys.argv[5:9])
UNIQUE_ID = "0123456789ABCDEF"  # what moonlight-qt sends; the host keys on the cert


def pem(der_path, label):
    body = base64.encodebytes(open(der_path, "rb").read()).decode()
    return f"-----BEGIN {label}-----\n{body}-----END {label}-----\n"


def tls_context():
    """The paired identity as a TLS client certificate. Nova pins nothing on
    the client side of this connection (self-signed host cert)."""
    tmp = tempfile.mkdtemp()
    cert, key = os.path.join(tmp, "c.pem"), os.path.join(tmp, "k.pem")
    open(cert, "w").write(pem(cert_der, "CERTIFICATE"))
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    for label in ("PRIVATE KEY", "RSA PRIVATE KEY"):  # PKCS#8, else PKCS#1
        open(key, "w").write(pem(key_der, label))
        try:
            ctx.load_cert_chain(cert, key)
            return ctx
        except ssl.SSLError:
            continue
    sys.exit("could not load the client key")


CTX = tls_context()


def https_get(path):
    conn = http.client.HTTPSConnection(host, 47984, context=CTX, timeout=15)
    conn.request("GET", path)
    resp = conn.getresponse()
    body = resp.read().decode()
    assert resp.status == 200, f"{path} -> HTTP {resp.status}: {body}"
    return body


def xml(body, tag):
    m = re.search(rf"<{tag}>(.*?)</{tag}>", body)
    return m.group(1) if m else None


def rtsp(method, target, cseq, headers="", body=b""):
    with socket.create_connection((host, 48010), timeout=10) as s:
        req = f"{method} {target} RTSP/1.0\r\nCSeq: {cseq}\r\nX-GS-ClientVersion: 14\r\nHost: {host}\r\n{headers}"
        if body:
            req += f"Content-type: application/sdp\r\nContent-length: {len(body)}\r\n"
        s.sendall(req.encode() + b"\r\n" + body)
        resp = b""
        while chunk := s.recv(65536):
            resp += chunk
    status = resp.split(b"\r\n", 1)[0].decode(errors="replace")
    assert " 200 " in status, f"RTSP {method}: {status}"
    print(f"RTSP {method}: {status}")
    return resp.decode(errors="replace")


# ── HTTPS: paired, and the codec ceiling the host advertises ────────────────
info = https_get(f"/serverinfo?uniqueid={UNIQUE_ID}")
assert xml(info, "PairStatus") == "1", "the host does not consider this client paired"
codecs = int(xml(info, "ServerCodecModeSupport"))
print(f"serverinfo: paired, ServerCodecModeSupport={codecs:#x}, state={xml(info, 'state')}")
assert codecs & 0x1, "H.264 is not offered"

rikey = os.urandom(16).hex().upper()
launch = https_get(
    f"/launch?uniqueid={UNIQUE_ID}&appid=1&mode={width}x{height}x{fps}&additionalStates=1"
    f"&sops=0&rikey={rikey}&rikeyid=1&localAudioPlayMode=0&surroundAudioInfo=196610"
    f"&remoteControllersBitmap=0&gcmap=0"
)
session_url = xml(launch, "sessionUrl0")
assert session_url and session_url.startswith("rtsp://"), launch
print(f"launch: {session_url}")

# ── RTSP ─────────────────────────────────────────────────────────────────────
video = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
video.bind(("0.0.0.0", 0))
video.settimeout(0.2)
port = video.getsockname()[1]

target = f"rtsp://{host}:48010"
rtsp("OPTIONS", target, 1)
rtsp("DESCRIBE", target, 2, "Accept: application/sdp\r\n")
rtsp("SETUP", "streamid=audio/0/0", 3, f"Transport: unicast;X-GS-ClientPort={port + 2}-{port + 3}\r\nIf-Modified-Since: Thu, 01 Jan 1970 00:00:00 GMT\r\n")
rtsp("SETUP", "streamid=video/0/0", 4, f"Transport: unicast;client_port={port}-{port + 1}\r\n")
rtsp("SETUP", "streamid=control/13/0", 5, "Transport: unicast\r\n")
sdp = "".join(f"a={k}:{v} \r\n" for k, v in [
    ("x-nv-video[0].clientViewportWd", width),
    ("x-nv-video[0].clientViewportHt", height),
    ("x-nv-video[0].maxFPS", fps),
    ("x-nv-video[0].packetSize", 1024),
    ("x-nv-video[0].dynamicRangeMode", 0),
    ("x-nv-vqos[0].bw.maximumBitrateKbps", 10000),
    ("x-nv-vqos[0].fec.minRequiredFecPackets", 2),
    ("x-nv-vqos[0].bitStreamFormat", 0),
    ("x-nv-clientSupportHevc", 0),
    ("x-nv-aqos.packetDuration", 5),
    ("x-nv-general.featureFlags", 0),
]).encode()
rtsp("ANNOUNCE", "streamid=control/13/0", 6, "Session: DEADBEEFCAFE\r\n", sdp)
rtsp("PLAY", "/", 7, "Session: DEADBEEFCAFE\r\n")

# ── Video: ping until the host learns us, then reassemble frames ────────────
frames = {}        # frame index -> {shard index: payload}
meta = {}          # frame index -> data shard count
done = []          # completed frame indices, in completion order
out = open(out_path, "wb")
idr_frames = 0
packets = 0
deadline = time.monotonic() + seconds
last_ping = 0.0
first_packet_at = None
while time.monotonic() < deadline:
    now = time.monotonic()
    if now - last_ping >= 0.5:
        video.sendto(b"PING", (host, 47998))
        last_ping = now
    try:
        pkt, _ = video.recvfrom(4096)
    except socket.timeout:
        continue
    if len(pkt) < 32 or pkt[0] & 0xC0 != 0x80:
        continue
    packets += 1
    first_packet_at = first_packet_at or now
    frame_index = struct.unpack_from("<I", pkt, 20)[0]
    fec_info = struct.unpack_from("<I", pkt, 28)[0]
    shard = (fec_info >> 12) & 0x3FF
    data_shards = (fec_info >> 22) & 0x3FF
    if frame_index in done or shard >= data_shards:
        continue  # finished already, or a parity shard (no loss to repair)
    frames.setdefault(frame_index, {})[shard] = pkt[32:]
    meta[frame_index] = data_shards
    if len(frames[frame_index]) == data_shards:
        shards = frames.pop(frame_index)
        stream = b"".join(shards[i] for i in range(data_shards))
        # 8-byte frame header: byte 3 = frame type, bytes 4-5 = the real
        # length of the last shard's payload (the rest is padding).
        last_len = struct.unpack_from("<H", stream, 4)[0]
        per_packet = len(shards[0])
        stream = stream[: (data_shards - 1) * per_packet + last_len]
        frame_type = stream[3]
        if not done:
            assert frame_type == 2, f"the first frame (#{frame_index}) is not an IDR"
            assert frame_index == 1, f"the first frame index is {frame_index}, not 1"
        idr_frames += frame_type == 2
        out.write(stream[8:])
        done.append(frame_index)
out.close()

https_get(f"/cancel?uniqueid={UNIQUE_ID}")
print(f"received {packets} packet(s), {len(done)} complete frame(s) ({idr_frames} IDR), "
      f"{len(frames)} incomplete; frames {done[0] if done else '-'}..{done[-1] if done else '-'}")
assert first_packet_at is not None, "no video arrived"
streamed = deadline - first_packet_at
assert len(done) >= fps * streamed * 0.8, f"only {len(done)} frames in {streamed:.1f}s at {fps} fps"
assert done == sorted(done) and len(set(done)) == len(done), "frames arrived out of order"
print("GameStream smoke test passed")
