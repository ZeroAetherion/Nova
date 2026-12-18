//! NVENC on Linux, through CUDA: a safe wrapper over the C API in
//! `shim/nvenc_linux.cpp`, which `build.rs` compiles (with the rest of the
//! shim's portable half) into a static archive linked into nova-server.
//!
//! It is the same `NvencSession` the Windows host uses — same rate control,
//! DPB tiers, LTR, intra-refresh tiers, and the RFI → LTR → IDR repair ladder
//! walked on the encode thread — fed differently: the captured desktop is a
//! shared-memory BGRx/RGBx picture, uploaded into CUDA, scaled into the
//! session's size by a small PTX kernel, and handed to NVENC as ARGB, which
//! NVENC converts to YUV itself (BT.709 limited, measured: the same as the
//! colour description the session writes). Zero-copy DMA-BUF import is later
//! work.
//!
//! **Nothing NVIDIA is linked.** `libcuda.so.1` and `libnvidia-encode.so.1`
//! are `dlopen`'d when [`available`] or a session first needs them; CI's
//! `readelf -d` check fails the build if either ever becomes NEEDED.

use std::ffi::{c_char, c_int, CStr, CString};

use crate::encoder::Codec;

extern "C" {
    fn nova_nvenc_set_log(log: extern "C" fn(*const c_char));
    fn nova_nvenc_available() -> c_int;
    fn nova_nvenc_device_name(device: c_int, buf: *mut c_char, len: c_int) -> c_int;
    fn nova_nvenc_open(
        device: c_int,
        codec: *const c_char,
        width: c_int,
        height: c_int,
        bitrate_kbps: c_int,
        fps: c_int,
        intra_refresh: c_int,
        ltr: c_int,
        preset: c_int,
        aq_mode: c_int,
        aq_strength: c_int,
    ) -> c_int;
    fn nova_nvenc_upload_rgb(
        src: *const u8,
        pitch: c_int,
        width: c_int,
        height: c_int,
        swap_rb: c_int,
        dx: c_int,
        dy: c_int,
        dw: c_int,
        dh: c_int,
    ) -> c_int;
    fn nova_nvenc_encode(out: *mut u8, max_size: c_int, frame_index: u64, flags: *mut c_int) -> c_int;
    fn nova_nvenc_copy_last(out: *mut u8, max_size: c_int, flags: *mut c_int) -> c_int;
    fn nova_nvenc_reconfigure(bitrate_kbps: c_int, fps: c_int) -> c_int;
    fn nova_nvenc_request_idr();
    fn nova_nvenc_queue_repair(first: u64, last: u64, charge: c_int);
    fn nova_nvenc_request_pending() -> c_int;
    fn nova_nvenc_take_repair_idr_fallbacks() -> c_int;
    fn nova_nvenc_ltr_acked(frame_index: u64);
    fn nova_nvenc_close();
}

/// The CUDA device Nova encodes on. Device 0 is the one the driver ranks
/// first; a multi-NVIDIA box picks with `CUDA_VISIBLE_DEVICES`.
const DEVICE: c_int = 0;

/// The output buffer a frame is written into. Grows when a frame does not fit
/// (that frame is lost and replaced by an IDR).
const INITIAL_OUT: usize = 4 << 20;

/// Set while [`probe`] opens its throwaway sessions: their configuration
/// lines would only repeat the real session's.
static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn shim_log(line: *const c_char) {
    if line.is_null() || QUIET.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // SAFETY: the shim passes a NUL-terminated string valid for this call.
    let line = unsafe { CStr::from_ptr(line) };
    println!("{}", line.to_string_lossy());
}

fn init_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a plain function pointer, stored by the shim.
    ONCE.call_once(|| unsafe { nova_nvenc_set_log(shim_log) });
}

/// Whether NVENC can run here: libcuda.so.1 and libnvidia-encode.so.1 load
/// and a CUDA device exists. The first call loads them (and logs why not).
pub fn available() -> bool {
    init_log();
    // SAFETY: no arguments; the shim serialises its own loading.
    unsafe { nova_nvenc_available() == 1 }
}

/// The CUDA device's name ("NVIDIA GeForce RTX 5070").
pub fn device_name() -> String {
    let mut buf = [0 as c_char; 128];
    // SAFETY: `buf` is writable for its length; the shim NUL-terminates.
    if unsafe { nova_nvenc_device_name(DEVICE, buf.as_mut_ptr(), buf.len() as c_int) } != 0 {
        return "NVIDIA GPU".into();
    }
    // SAFETY: NUL-terminated by the shim.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// Whether the GPU encodes `codec`: a throwaway 640x360 session, as Windows'
/// `ProbeEncodeCodec` does for AMF.
pub fn probe(codec: Codec) -> bool {
    use std::sync::atomic::Ordering;
    QUIET.store(true, Ordering::Relaxed);
    let ok = Encoder::open(codec, 640, 360, 30, 2000, false, false, Tuning::default()).is_ok();
    QUIET.store(false, Ordering::Relaxed);
    ok
}

/// `[stream] nvenc_preset / nvenc_aq / nvenc_aq_strength`.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    pub preset: i32,
    pub aq_mode: i32,
    pub aq_strength: i32,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { preset: 1, aq_mode: 0, aq_strength: 0 }
    }
}

/// What one encode produced.
pub struct Output {
    pub data: Vec<u8>,
    pub idr: bool,
    /// The frame repaired a loss without a keyframe (RFI or a long-term
    /// reference): it goes on the wire as frame type 5.
    pub recovery: bool,
}

/// One NVENC session (the shim holds one at a time). Closes on drop.
pub struct Encoder {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    out: Vec<u8>,
}

impl Encoder {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        codec: Codec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        intra_refresh: bool,
        long_term_refs: bool,
        tuning: Tuning,
    ) -> Result<Encoder, String> {
        init_log();
        let name = CString::new(codec.as_str()).map_err(|e| e.to_string())?;
        // SAFETY: `name` outlives the call; everything else is by value.
        let rc = unsafe {
            nova_nvenc_open(
                DEVICE,
                name.as_ptr(),
                width as c_int,
                height as c_int,
                bitrate_kbps as c_int,
                fps as c_int,
                c_int::from(intra_refresh),
                c_int::from(long_term_refs),
                tuning.preset,
                tuning.aq_mode,
                tuning.aq_strength,
            )
        };
        if rc != 0 {
            // SAFETY: closing a half-open (or never-opened) session is allowed.
            unsafe { nova_nvenc_close() };
            return Err(format!("NVENC refused a {} {width}x{height}@{fps} session (code {rc})", codec.as_str()));
        }
        Ok(Encoder { width, height, fps, bitrate_kbps, out: vec![0; INITIAL_OUT] })
    }

    /// Scale a 4-byte RGB picture into `dst` (x, y, width, height) of the
    /// session's picture, black around it. `swap_rb`: the bytes are R,G,B,x
    /// rather than B,G,R,x. The picture stays until the next upload.
    pub fn upload_rgb(
        &mut self,
        pixels: &[u8],
        stride: u32,
        width: u32,
        height: u32,
        swap_rb: bool,
        dst: (u32, u32, u32, u32),
    ) -> Result<(), String> {
        let needed = u64::from(stride) * u64::from(height.saturating_sub(1)) + u64::from(width) * 4;
        if width == 0 || height == 0 || stride < width * 4 || (pixels.len() as u64) < needed {
            return Err(format!("a {width}x{height} picture with stride {stride} needs {needed} bytes, got {}", pixels.len()));
        }
        // SAFETY: `pixels` covers every row the shim reads (checked above).
        let rc = unsafe {
            nova_nvenc_upload_rgb(
                pixels.as_ptr(),
                stride as c_int,
                width as c_int,
                height as c_int,
                c_int::from(swap_rb),
                dst.0 as c_int,
                dst.1 as c_int,
                dst.2 as c_int,
                dst.3 as c_int,
            )
        };
        if rc == 0 { Ok(()) } else { Err("the upload into CUDA failed (logged)".into()) }
    }

    /// Encode the current picture as wire frame `frame_index`. `Ok(None)`:
    /// nothing came out this time.
    pub fn encode(&mut self, frame_index: u32) -> Result<Option<Output>, String> {
        let mut flags: c_int = 0;
        // SAFETY: `out` is writable for its length.
        let mut n = unsafe {
            nova_nvenc_encode(self.out.as_mut_ptr(), self.out.len() as c_int, u64::from(frame_index), &mut flags)
        };
        if n < -2 {
            // Larger than the buffer: the shim kept the frame, collect it.
            let wanted = n.unsigned_abs() as usize;
            self.out.resize(wanted.next_power_of_two(), 0);
            // SAFETY: as above, with the grown buffer.
            n = unsafe { nova_nvenc_copy_last(self.out.as_mut_ptr(), self.out.len() as c_int, &mut flags) };
        }
        match n {
            0 => Ok(None),
            n if n > 0 => Ok(Some(Output {
                data: self.out[..n as usize].to_vec(),
                idr: flags & 1 != 0,
                recovery: flags & 6 != 0,
            })),
            -1 => Err("no picture to encode yet".into()),
            -2 => Err("NVENC failed to encode (logged)".into()),
            n => Err(format!("frame {frame_index}: the shim still wants {} bytes after the buffer grew", n.unsigned_abs())),
        }
    }

    /// Retarget CBR in place — no keyframe, unlike VA-API's reopen.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<(), String> {
        // SAFETY: by value.
        match unsafe { nova_nvenc_reconfigure(kbps as c_int, self.fps as c_int) } {
            0 => {
                self.bitrate_kbps = kbps;
                Ok(())
            }
            rc => Err(format!("reconfigure returned {rc}")),
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the shim's single session; closing is idempotent.
        unsafe { nova_nvenc_close() };
    }
}

/// Force the next encoded frame to be an IDR. Any thread.
pub fn request_idr() {
    // SAFETY: records a flag.
    unsafe { nova_nvenc_request_idr() }
}

/// A client-reported lost range, repaired by the next encode: RFI, then a
/// long-term reference, then an IDR. `charge`: an IDR fallback counts as
/// congestion. Any thread.
pub fn queue_repair(first: u64, last: u64, charge: bool) {
    // SAFETY: records a range under the shim's lock.
    unsafe { nova_nvenc_queue_repair(first, last, c_int::from(charge)) }
}

/// A forced IDR or a repair is waiting for the next encode.
pub fn request_pending() -> bool {
    // SAFETY: reads flags.
    unsafe { nova_nvenc_request_pending() != 0 }
}

/// Repairs that had to fall back to an IDR since the last call (charged ones
/// only): the congestion signal, as on Windows.
pub fn take_repair_idr_fallbacks() -> u32 {
    // SAFETY: swaps a counter.
    unsafe { nova_nvenc_take_repair_idr_fallbacks().max(0) as u32 }
}

/// Echo: the client has decoded everything up to `frame_index`.
pub fn ltr_acked(frame_index: u64) {
    // SAFETY: records a watermark.
    unsafe { nova_nvenc_ltr_acked(frame_index) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real NVENC through CUDA (an NVIDIA GPU and driver; WSL2 works, its
    /// /usr/lib/wsl/lib exposes both libraries):
    /// `cargo test -p nova-server --lib nvenc_linux_smoke -- --ignored --nocapture`.
    /// A desktop-sized picture scaled into 1080p, every codec the GPU has:
    /// keyframe first, P-frames after, a duplicate re-encodes, a loss is
    /// repaired without a keyframe, a reconfigure keeps the stream going.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nvenc_linux_smoke() {
        assert!(available(), "NVENC is not available (no driver or GPU)");
        println!("GPU: {}", device_name());
        let (sw, sh) = (2560u32, 1440u32);
        let mut pixels = vec![0u8; (sw * sh * 4) as usize];
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            if !probe(codec) {
                println!("{}: not offered by this GPU", codec.as_str());
                continue;
            }
            let mut enc = Encoder::open(codec, 1920, 1080, 60, 20_000, false, true, Tuning::default()).unwrap();
            let mut sizes = vec![];
            let mut recovered = false;
            for i in 1..=120u32 {
                // A moving bar, re-uploaded on even frames only: odd frames are duplicates.
                if i % 2 == 0 || i == 1 {
                    for (n, px) in pixels.chunks_exact_mut(4).enumerate() {
                        let x = (n as u32) % sw;
                        let v = if (x + i * 16) % 512 < 64 { 230 } else { (x * 255 / sw) as u8 as u32 };
                        px.copy_from_slice(&[v as u8, (v / 2) as u8, 255 - v as u8, 0]);
                    }
                    enc.upload_rgb(&pixels, sw * 4, sw, sh, i % 4 == 0, (0, 0, 1920, 1080)).unwrap();
                }
                if i == 60 {
                    queue_repair(57, 58, true);
                }
                if i == 90 {
                    enc.set_bitrate(8_000).unwrap();
                }
                if i == 100 {
                    // A frame bigger than the buffer is collected, not dropped.
                    enc.out = vec![0; 16];
                }
                let out = enc.encode(i).unwrap().expect("an encoded frame");
                if i == 1 {
                    assert!(out.idr, "{}: the first frame must be a keyframe", codec.as_str());
                } else if i == 60 {
                    assert!(!out.idr, "{}: a loss must be repaired without a keyframe", codec.as_str());
                    assert!(out.recovery, "{}: the repair frame must be marked as recovery", codec.as_str());
                    recovered = true;
                } else {
                    assert!(!out.idr, "{}: unexpected keyframe at frame {i}", codec.as_str());
                }
                if i == 100 {
                    assert!(out.data.len() > 16 && enc.out.len() >= out.data.len(), "{}: the buffer grew", codec.as_str());
                }
                assert!(!out.data.starts_with(b"DKIF"), "AV1 must not be wrapped in IVF");
                sizes.push(out.data.len());
            }
            assert_eq!(take_repair_idr_fallbacks(), 0);
            let p_mean = sizes[1..].iter().sum::<usize>() / (sizes.len() - 1);
            println!("{}: IDR {} B, P mean {} B, repaired without a keyframe: {recovered}", codec.as_str(), sizes[0], p_mean);
        }
    }
}
