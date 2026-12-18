#!/usr/bin/env python3
"""Decode a received test-pattern stream with ffmpeg and check its pixels.

The Linux host's Phase 1 Worker streams a known picture (src/linux/
test_pattern.rs): a mid-grey background and a bouncing block of coloured
tiles. A stream that decodes without a single error, at the negotiated size,
with an exactly grey background and a block that moves is a stream every
layer between the encoder and the client got right.

Usage: check_test_pattern.py STREAM.h264 WIDTH HEIGHT MIN_FRAMES
Needs the ffmpeg CLI on PATH. Standard library only.
"""
import subprocess
import sys

path, width, height, min_frames = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
# -xerror: any decode error fails the run instead of being concealed. yuv420p
# is the stream's own format, so the luma plane comes out unconverted (asking
# for `gray` would rescale limited-range 128 to full-range 130).
raw = subprocess.run(
    ["ffmpeg", "-v", "error", "-xerror", "-f", "h264", "-i", path,
     "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"],
    check=True, capture_output=True,
).stdout
size = width * height
frame_bytes = size * 3 // 2
assert raw and len(raw) % frame_bytes == 0, f"{len(raw)} bytes is not a whole number of {width}x{height} frames"
frames = len(raw) // frame_bytes
xs = []
for n in range(frames):
    y = raw[n * frame_bytes:n * frame_bytes + size]
    assert y[0] == 128 and y[-1] == 128, f"frame {n + 1}: the background is not grey"
    tile_cols = [i % width for i in range(0, size, 7) if y[i] != 128]
    assert tile_cols and len(tile_cols) < size // 7 // 2, f"frame {n + 1}: no tile block visible"
    xs.append(sum(tile_cols) / len(tile_cols))
print(f"decoded {frames} frame(s) at {width}x{height}; the tile block moved across x = {min(xs):.0f}..{max(xs):.0f}")
assert frames >= min_frames, f"only {frames} frame(s) decoded, wanted {min_frames}"
assert max(xs) - min(xs) > width / 10, "the tile block never moved"
print("test pattern decoded and verified")
