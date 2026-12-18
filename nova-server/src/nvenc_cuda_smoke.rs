//! Live smoke test of NVENC fed through the CUDA input adapter
//! (`shim/NvEncoder/NvEncoderCuda.cpp`) instead of D3D11. Needs an NVIDIA GPU,
//! so every case is `#[ignore]`.
//!
//! ```text
//! cargo test -p nova-server --release --lib --locked nvenc_cuda_smoke -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The point is the Phase 3 shim split: the NVENC session core
//! (`shim/nvenc_session.cpp` — rate control, DPB tiers, LTR, intra refresh,
//! the RFI → LTR → IDR repair ladder) is now shared by two input adapters, and
//! the Linux host will only ever have the CUDA one. This proves that adapter on
//! Windows, on the same GPU the D3D11 smoke test uses, before anything on Linux
//! depends on it. Per codec it checks that
//!
//! - the session opens on CUDA device 0 (nvcuda.dll loaded at run time),
//! - the FIRST frame is a keyframe by Nova's wire classifier,
//! - a requested IDR arrives on frame 60, through the same `RequestIdrFrame`
//!   export the capture loop uses,
//! - a loss reported at frame 100 is repaired WITHOUT a keyframe on frame 102
//!   (RFI or LTR, i.e. the session core's ladder ran against the CUDA input),
//! - a bitrate reconfigure at frame 80 is accepted,
//! - AV1 output carries no IVF header ("DKIF"),
//!
//! and prints the mean time per frame (upload from host memory + encode).

use std::time::Instant;

use crate::encoder;

#[link(name = "nova_shim", kind = "dylib")]
extern "C" {
    fn NvencCudaAvailable() -> i32;
    fn OpenNvencCuda(cuda_device: i32, codec: *const std::os::raw::c_char, width: i32, height: i32,
                     bitrate_kbps: i32, fps: i32, is_hdr: i32) -> i32;
    fn NvencCudaEncodeHostFrame(yuv: *const u8, src_pitch: i32, out: *mut u8, max_size: i32,
                                frame_index: u64) -> i32;
    fn CloseNvencCuda() -> i32;
    fn ReconfigureBitrate(bitrate_kbps: i32, fps: i32) -> i32;
    fn LastFrameWasRfiRecovery() -> i32;
    fn LastFrameWasLtrRecovery() -> i32;
}

const W: usize = 1920;
const H: usize = 1080;
const FRAMES: u64 = 120;

/// One NV12 (8-bit) or P010 (10-bit in the high bits of 16) picture: a
/// gradient, 1-px stripes and a bright square that moves with `t`, so
/// consecutive frames differ the way a dragged window does.
fn frame(hdr: bool, t: usize) -> (Vec<u8>, usize) {
    let bps = if hdr { 2 } else { 1 };
    let pitch = W * bps;
    let mut buf = vec![0u8; pitch * (H + H / 2)];
    let put = |buf: &mut [u8], off: usize, v8: u8| {
        if hdr {
            let v = ((v8 as u16) << 2) << 6; // 10-bit value, MSB-aligned
            buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
        } else {
            buf[off] = v8;
        }
    };
    let (sx, sy) = (100 + t * 37 % 1400, 120 + t * 23 % 700);
    for y in 0..H {
        for x in 0..W {
            let mut v = (16 + (x * 200 / W) as u32) as u8;
            if (600..900).contains(&y) && (200..1000).contains(&x) && y % 2 == 0 {
                v = 235;
            }
            if (sx..sx + 240).contains(&x) && (sy..sy + 240).contains(&y) {
                v = 220;
            }
            put(&mut buf, y * pitch + x * bps, v);
        }
    }
    for y in 0..H / 2 {
        for x in 0..W / 2 {
            let off = (H + y) * pitch + x * 2 * bps;
            put(&mut buf, off, 128 - (y * 40 / (H / 2)) as u8);
            put(&mut buf, off + bps, 128 + (x * 40 / (W / 2)) as u8);
        }
    }
    (buf, pitch)
}

fn run(codec: &str, hdr: bool) -> Result<String, String> {
    let is_hevc = codec == "hevc";
    let is_av1 = codec == "av1";
    let c = std::ffi::CString::new(codec).unwrap();
    let rc = unsafe { OpenNvencCuda(0, c.as_ptr(), W as i32, H as i32, 20_000, 120, hdr as i32) };
    if rc != 0 {
        return Err(format!("OpenNvencCuda returned {rc}"));
    }
    let frames: Vec<(Vec<u8>, usize)> = (0..8).map(|t| frame(hdr, t)).collect();
    let mut out = vec![0u8; 8 << 20];
    let mut total_ms = 0.0f64;
    let mut sizes = Vec::new();
    let mut first_bytes = Vec::new();
    let mut repair = String::new();

    let result = (|| {
        for i in 1..=FRAMES {
            if i == 60 {
                encoder::request_idr_global();
            }
            if i == 80 && unsafe { ReconfigureBitrate(10_000, 0) } < 0 {
                return Err("ReconfigureBitrate refused".to_string());
            }
            if i == 102 {
                // Frame 100 lost; the client reported it two frames later.
                encoder::queue_repair(100, 100, /*local=*/ false);
            }
            let (yuv, pitch) = &frames[(i % 8) as usize];
            let t0 = Instant::now();
            let n = unsafe {
                NvencCudaEncodeHostFrame(yuv.as_ptr(), *pitch as i32, out.as_mut_ptr(), out.len() as i32, i)
            };
            total_ms += t0.elapsed().as_secs_f64() * 1000.0;
            if n <= 0 {
                return Err(format!("frame {i}: NvencCudaEncodeHostFrame returned {n}"));
            }
            let bytes = &out[..n as usize];
            let ty = crate::rtp::detect_frame_type(bytes, is_hevc, is_av1);
            if i == 1 {
                first_bytes = bytes[..bytes.len().min(8)].to_vec();
                if ty != 2 {
                    return Err(format!("first frame is not a keyframe (type {ty}, starts {first_bytes:02x?})"));
                }
            }
            if i == 60 && ty != 2 {
                return Err(format!("requested IDR did not arrive on frame 60 (type {ty})"));
            }
            if i == 102 {
                let rfi = unsafe { LastFrameWasRfiRecovery() } != 0;
                let ltr = unsafe { LastFrameWasLtrRecovery() } != 0;
                if ty == 2 || !(rfi || ltr) {
                    return Err(format!("loss at frame 100 was not repaired without a keyframe \
                                        (type {ty}, rfi={rfi}, ltr={ltr})"));
                }
                repair = format!("repair by {} ({} B)", if rfi { "RFI" } else { "LTR" }, n);
            }
            if is_av1 && bytes.starts_with(b"DKIF") {
                return Err("AV1 output carries an IVF header".into());
            }
            sizes.push(n as usize);
        }
        Ok(())
    })();
    unsafe { CloseNvencCuda() };
    result?;

    let p_mean = sizes[1..59].iter().sum::<usize>() / 58;
    Ok(format!(
        "IDR {} B, P mean {} B, {repair}, upload+encode {:.2} ms/frame (budget 8.33), first bytes {:02x?}",
        sizes[0], p_mean, total_ms / FRAMES as f64, first_bytes
    ))
}

#[test]
#[ignore = "needs an NVIDIA GPU"]
fn nvenc_cuda_smoke() {
    let _serial = crate::hwenc_smoke::SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    if unsafe { NvencCudaAvailable() } == 0 {
        eprintln!("⏭️  no CUDA device or no NVENC runtime on this PC — skipped");
        return;
    }
    println!("=== NVENC-on-CUDA smoke test at {W}x{H}@120 ===");
    let mut failed = Vec::new();
    for (codec, hdr, label) in [("h264", false, "h264"), ("hevc", false, "hevc"),
                                ("hevc", true, "hevc HDR10"), ("av1", false, "av1")] {
        match run(codec, hdr) {
            Ok(s) => println!("  ✅ {label:<12} {s}"),
            Err(e) => {
                println!("  ❌ {label:<12} {e}");
                failed.push(label);
            }
        }
    }
    assert!(failed.is_empty(), "NVENC-on-CUDA failed for {failed:?}");
}
