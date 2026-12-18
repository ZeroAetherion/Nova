//! Live smoke test of every hardware encoder backend on the GPU it belongs to.
//! Not a unit test: it needs the GPU, so every case is `#[ignore]`.
//!
//! ```text
//! cargo test -p nova-server --release --lib hwenc_smoke -- --ignored --nocapture --test-threads=1
//! ```
//!
//! For each backend whose GPU DXGI can see, it creates a D3D11 device on THAT
//! adapter (as `gpu.rs` does for `encoder = "amf"` / `"qsv"`), opens an
//! `Encoder` through the same `Encoder::new` the capture loops call, and
//! streams synthetic desktop frames through the full path: colour conversion
//! shaders → vendor encoder → bitstream. Per codec it checks that
//!
//! - the session opens (runtime loaded, codec supported by the hardware),
//! - the FIRST frame is a keyframe by Nova's own wire classifier
//!   (`rtp::detect_frame_type`: IDR NAL for H.264/HEVC, sequence header OBU
//!   for AV1) — what the client must see first,
//! - every later frame produces bytes, a requested IDR arrives on the next
//!   frame, and a bitrate reconfigure mid-stream is accepted,
//! - AV1 output carries no IVF header ("DKIF"),
//! - `encoder::probe_av1_encode` agrees with whether the AV1 session opened
//!   (the probe is what decides whether clients are offered AV1),
//! - on AMF/QSV, a repair queued right after an IDR is DEFERRED (the next
//!   frames are P-frames) and goes out as an IDR once the 250 ms gap has
//!   passed; NVENC repairs with RFI/LTR and is not gated,
//!
//! and prints the mean encode time against the 120 fps budget. NVENC runs the
//! same cases as the control: it is the proof that splitting the shim's
//! conversion out of `EncodeFrame` left the NVIDIA path working.

use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

use crate::encoder::{self, Codec, Encoder, EncoderConfig};
use crate::gpu::{self, Backend};

/// The shim's encoder state is process-global; cases must not overlap.
pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

const W: u32 = 1920;
const H: u32 = 1080;
const FRAMES: u64 = 120;

fn device_on(adapter: &IDXGIAdapter1) -> ID3D11Device {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .expect("D3D11CreateDevice on the adapter");
    device.expect("device")
}

fn f32_to_f16(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 { return sign; }
    if exp >= 31 { return sign | 0x7C00; }
    sign | ((exp as u16) << 10) | ((b >> 13) & 0x3FF) as u16
}

/// A desktop-like frame: gradient background, a block of 1-px "text" stripes
/// and a bright square whose position depends on `t`, so consecutive frames
/// differ the way a dragged window does. BGRA8 for SDR, FP16 scRGB for HDR —
/// the two formats the capture backends hand the encoder.
fn frame(device: &ID3D11Device, hdr: bool, t: u32) -> ID3D11Texture2D {
    let sq = (t * 24) % (W - 200);
    let px = |x: u32, y: u32| -> [f32; 3] {
        let mut c = [x as f32 / W as f32 * 0.6, y as f32 / H as f32 * 0.5, 0.25];
        if (300..500).contains(&y) && (100..900).contains(&x) && y % 3 == 0 { c = [0.95, 0.95, 0.95]; }
        if (600..800).contains(&y) && (sq..sq + 200).contains(&x) { c = [1.0, 0.85, 0.2]; }
        c
    };
    let (format, pitch, bytes): (DXGI_FORMAT, u32, Vec<u8>) = if hdr {
        let mut v = Vec::with_capacity((W * H * 8) as usize);
        for y in 0..H {
            for x in 0..W {
                let c = px(x, y);
                // scRGB: 1.0 = 80 nits; put SDR white at ~200 nits.
                for ch in [c[0], c[1], c[2], 1.0 / 2.5] {
                    v.extend_from_slice(&f32_to_f16(ch * 2.5).to_le_bytes());
                }
            }
        }
        (DXGI_FORMAT_R16G16B16A16_FLOAT, W * 8, v)
    } else {
        let mut v = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let c = px(x, y);
                v.extend_from_slice(&[(c[2] * 255.0) as u8, (c[1] * 255.0) as u8, (c[0] * 255.0) as u8, 255]);
            }
        }
        (DXGI_FORMAT_B8G8R8A8_UNORM, W * 4, v)
    };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: W,
        Height: H,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr() as *const _, SysMemPitch: pitch, SysMemSlicePitch: 0 };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.expect("CreateTexture2D");
    tex.expect("texture")
}

struct CaseResult {
    label: String,
    outcome: Result<String, String>,
}

fn run_case(device: &ID3D11Device, backend: Backend, codec: Codec, hdr: bool) -> CaseResult {
    let label = format!("{}{}", codec.as_str(), if hdr { " HDR10" } else { "" });
    let is_hevc = codec == Codec::Hevc;
    let is_av1 = codec == Codec::Av1;
    let enc = match Encoder::new(
        device,
        EncoderConfig { width: W as i32, height: H as i32, fps: 120, bitrate_kbps: 20_000, codec, is_hdr: hdr },
    ) {
        Ok(e) => e,
        Err(e) => return CaseResult { label, outcome: Err(format!("open failed: {e}")) },
    };
    let sources: Vec<ID3D11Texture2D> = (0..8).map(|t| frame(device, hdr, t)).collect();
    let mut out = vec![0u8; 8 << 20];
    let mut total_ms = 0.0f64;
    let mut sizes = Vec::new();
    let mut first_bytes = Vec::new();

    for i in 1..=FRAMES {
        if i == 60 {
            encoder::request_idr_global();
        }
        if i == 80 {
            encoder::reconfigure_bitrate(10_000, 0);
        }
        // The AMF/QSV repair gate: frame 61 reported lost a few ms after the
        // requested IDR at 60. Frames 62-63 must stay P (deferred, not
        // dropped); after the gap has passed, frame 64 must be the IDR.
        let gated = backend != Backend::Nvenc;
        if gated && i == 62 {
            encoder::queue_repair(61, 61, false);
        }
        if gated && i == 64 {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let t0 = Instant::now();
        let n = enc.encode_frame(&sources[(i % 8) as usize], &mut out, i);
        total_ms += t0.elapsed().as_secs_f64() * 1000.0;
        if n <= 0 {
            return CaseResult { label, outcome: Err(format!("frame {i}: encode_frame returned {n}")) };
        }
        let bytes = &out[..n as usize];
        let ty = crate::rtp::detect_frame_type(bytes, is_hevc, is_av1);
        if i == 1 {
            first_bytes = bytes[..bytes.len().min(16)].to_vec();
            if ty != 2 {
                return CaseResult { label, outcome: Err(format!("first frame is not a keyframe (type {ty}, starts {first_bytes:02x?})")) };
            }
        }
        if i == 60 && ty != 2 {
            return CaseResult { label, outcome: Err(format!("requested IDR did not arrive on frame 60 (type {ty})")) };
        }
        if gated && (i == 62 || i == 63) && ty == 2 {
            return CaseResult { label, outcome: Err(format!("repair IDR at frame {i} was not deferred (gap < 250 ms)")) };
        }
        if gated && i == 64 && ty != 2 {
            return CaseResult { label, outcome: Err(format!("deferred repair IDR did not arrive on frame 64 (type {ty})")) };
        }
        if is_av1 && bytes.starts_with(b"DKIF") {
            return CaseResult { label, outcome: Err("AV1 output carries an IVF header".into()) };
        }
        sizes.push(n as usize);
    }
    let p_mean = sizes[1..59].iter().sum::<usize>() / 58;
    CaseResult {
        label,
        outcome: Ok(format!(
            "IDR {} B, P mean {} B, encode {:.2} ms/frame (budget 8.33), first bytes {:02x?}",
            sizes[0], p_mean, total_ms / FRAMES as f64, &first_bytes[..first_bytes.len().min(8)]
        )),
    }
}

/// Runs every codec on `vendor`'s first GPU. Fails if the GPU is missing,
/// the runtime is missing, or a baseline codec (H.264 SDR, HEVC SDR) fails;
/// HEVC HDR10 and AV1 depend on the hardware generation and are reported.
fn smoke(vendor: u32, backend: Backend) {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some((info, adapter)) = gpu::first_adapter_of(vendor) else {
        let seen: Vec<String> = gpu::enumerate_adapters().iter().map(|(a, _)| format!("{} (0x{:04X})", a.name, a.vendor)).collect();
        let hint = match backend {
            Backend::Amf => "For a Radeon iGPU beside a graphics card: enable it in the BIOS (often \
                             'Integrated Graphics' = Force/Enabled) and install the AMD Adrenalin driver.",
            Backend::Qsv => "Needs an Intel Arc card or Intel integrated graphics with the Intel driver.",
            Backend::Nvenc => "Needs an NVIDIA GPU with its driver.",
        };
        panic!("no {} adapter visible to DXGI. Adapters seen: {seen:?}. {hint}", backend.name());
    };
    assert!(
        gpu::runtime_available(backend),
        "{} adapter \"{}\" found, but its encoder runtime is not installed (AMF: amfrt64.dll from \
         the AMD Adrenalin driver; QSV: the Intel graphics driver; NVENC: nvEncodeAPI64.dll)",
        backend.name(),
        info.name
    );
    println!("\n=== {} smoke test on \"{}\" (adapter {}) at {W}x{H}@120 ===", backend.name(), info.name, info.index);
    let device = device_on(&adapter);
    assert_eq!(gpu::device_vendor(&device), Some(vendor));

    let av1_probe = encoder::probe_av1_encode(&device);
    println!("  🔎 AV1 probe: {av1_probe:?}");
    let cases = [(Codec::H264, false), (Codec::Hevc, false), (Codec::Hevc, true), (Codec::Av1, false)];
    let mut baseline_failed = Vec::new();
    let mut av1_opened = None;
    for (codec, hdr) in cases {
        let r = run_case(&device, backend, codec, hdr);
        if codec == Codec::Av1 {
            av1_opened = Some(!matches!(&r.outcome, Err(e) if e.starts_with("open failed")));
        }
        match &r.outcome {
            Ok(s) => println!("  ✅ {:<12} {s}", r.label),
            Err(e) => {
                println!("  ❌ {:<12} {e}", r.label);
                if !hdr && codec != Codec::Av1 {
                    baseline_failed.push(r.label.clone());
                }
            }
        }
    }
    assert!(baseline_failed.is_empty(), "{} baseline codec(s) failed: {baseline_failed:?}", backend.name());
    // The probe decides what clients are offered; it must match reality in
    // both directions (a false "yes" fails sessions, a false "no" hides AV1).
    assert_eq!(
        av1_probe,
        av1_opened,
        "{}: the AV1 probe disagrees with whether an AV1 session actually opened",
        backend.name()
    );
}

#[test]
#[ignore = "needs an AMD GPU with the Adrenalin driver; run with --ignored --nocapture"]
fn hwenc_smoke_amf() {
    smoke(gpu::VENDOR_AMD, Backend::Amf);
}

#[test]
#[ignore = "needs an Intel GPU with its graphics driver; run with --ignored --nocapture"]
fn hwenc_smoke_qsv() {
    smoke(gpu::VENDOR_INTEL, Backend::Qsv);
}

/// The control: NVENC through the refactored shim.
#[test]
#[ignore = "needs an NVIDIA GPU; run with --ignored --nocapture"]
fn hwenc_smoke_nvenc() {
    smoke(gpu::VENDOR_NVIDIA, Backend::Nvenc);
}
