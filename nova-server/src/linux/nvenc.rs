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
//! colour description the session writes). With DMA-BUF capture the picture
//! never leaves the GPU: `shim/egl_dmabuf.cpp` imports the compositor's
//! buffer through EGL and OpenGL into CUDA ([`dmabuf_modifiers`],
//! [`Encoder::upload_dmabuf`]); shared memory stays the fallback.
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
        hdr: c_int,
    ) -> c_int;
    fn nova_nvenc_set_hdr_metadata(max_luminance_nits: u32, max_cll_nits: u32, max_fall_nits: u32);
    fn nova_nvenc_set_sdr_white_nits(nits: f32);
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
        source: c_int,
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
    fn nova_nvenc_dmabuf_init(device: c_int) -> c_int;
    fn nova_nvenc_dmabuf_modifiers(fourcc: u32, out: *mut u64, max: c_int) -> c_int;
    #[allow(clippy::too_many_arguments)]
    fn nova_nvenc_upload_dmabuf(
        width: u32,
        height: u32,
        fourcc: u32,
        modifier: u64,
        planes: c_int,
        fds: *const c_int,
        offsets: *const u32,
        pitches: *const u32,
        dx: c_int,
        dy: c_int,
        dw: c_int,
        dh: c_int,
        source: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn nova_nvenc_read_held(out: *mut u8, len: c_int) -> c_int;
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn nova_nvenc_test_dmabuf(
        pixels: *const u8,
        width: u32,
        height: u32,
        fd: *mut c_int,
        fourcc: *mut u32,
        modifier: *mut u64,
        offset: *mut u32,
        pitch: *mut u32,
        planes: *mut c_int,
    ) -> c_int;
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn nova_nvenc_test_render(
        width: u32,
        height: u32,
        fourcc: u32,
        modifier: u64,
        fd: c_int,
        offset: u32,
        pitch: u32,
        r: f32,
        g: f32,
        b: f32,
    ) -> c_int;
}

/// The DMA-BUF layouts (modifiers) the NVENC GPU can import `fourcc` with,
/// for the capture to offer the portal. Empty = no zero-copy here (no EGL,
/// no interop, another vendor's GPU): capture shared memory. The first call
/// opens EGL on the NVENC device and logs the outcome.
pub fn dmabuf_modifiers(fourcc: u32) -> Vec<u64> {
    init_log();
    // SAFETY: by value; the shim initialises once.
    if unsafe { nova_nvenc_dmabuf_init(DEVICE) } != 1 {
        return vec![];
    }
    let mut mods = vec![0u64; 64];
    // SAFETY: `mods` is writable for its length.
    let n = unsafe { nova_nvenc_dmabuf_modifiers(fourcc, mods.as_mut_ptr(), mods.len() as c_int) }.max(0) as usize;
    mods.truncate(n.min(64));
    mods
}

/// Why a DMA-BUF frame did not reach the encoder.
#[derive(Debug, PartialEq, Eq)]
pub enum DmabufError {
    /// This GPU cannot import the buffer's layout: renegotiate without its
    /// modifier (shared memory once none is left).
    Unimportable,
    /// A GPU step failed (logged); the next frame may well work.
    Failed,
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

/// Whether the GPU encodes `codec` (HEVC or AV1) as 10-bit HDR10.
pub fn probe_hdr(codec: Codec) -> bool {
    use std::sync::atomic::Ordering;
    if codec == Codec::H264 {
        return false;
    }
    QUIET.store(true, Ordering::Relaxed);
    let ok = Encoder::open_hdr(codec, 640, 360, 30, 2000, false, false, Tuning::default(), true).is_ok();
    QUIET.store(false, Ordering::Relaxed);
    ok
}

/// `nova.toml [hdr]`: the HDR10 mastering-display and light-level metadata
/// HDR sessions carry (HEVC SEI on every IDR).
pub fn set_hdr_metadata(max_luminance_nits: u16, max_cll_nits: u16, max_fall_nits: u16) {
    // SAFETY: by value.
    unsafe { nova_nvenc_set_hdr_metadata(max_luminance_nits.into(), max_cll_nits.into(), max_fall_nits.into()) }
}

/// XR30, AR30, XB30, AB30: 2:10:10:10 pixels.
pub fn is_ten_bit(drm_fourcc: u32) -> bool {
    matches!(drm_fourcc, 0x3033_5258 | 0x3033_5241 | 0x3033_4258 | 0x3033_4241)
}

/// What an uploaded picture's pixels hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pixels {
    /// 8-bit sRGB.
    Rgb8,
    /// 10-bit sRGB (SDR content in a 10-bit buffer).
    Rgb10,
    /// 10-bit BT.2020 PQ: an HDR desktop.
    Rgb10Pq,
}

impl Pixels {
    /// From the buffer's fourcc and whether the capture said BT.2020 PQ.
    pub fn of(drm_fourcc: u32, pq: bool) -> Pixels {
        match (is_ten_bit(drm_fourcc), pq) {
            (false, _) => Pixels::Rgb8,
            (true, false) => Pixels::Rgb10,
            (true, true) => Pixels::Rgb10Pq,
        }
    }

    fn code(self) -> c_int {
        match self {
            Pixels::Rgb8 => 0,
            Pixels::Rgb10 => 1,
            Pixels::Rgb10Pq => 2,
        }
    }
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
    /// HDR10: 10-bit BT.2020 PQ (P010 input, converted on the GPU).
    pub hdr: bool,
    out: Vec<u8>,
}

impl Encoder {
    /// An SDR session.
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
        Self::open_hdr(codec, width, height, fps, bitrate_kbps, intra_refresh, long_term_refs, tuning, false)
    }

    /// `hdr`: HEVC Main10 / AV1 10-bit with the HDR10 colour description
    /// (ignored for H.264).
    #[allow(clippy::too_many_arguments)]
    pub fn open_hdr(
        codec: Codec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        intra_refresh: bool,
        long_term_refs: bool,
        tuning: Tuning,
        hdr: bool,
    ) -> Result<Encoder, String> {
        let hdr = hdr && codec != Codec::H264;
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
                c_int::from(hdr),
            )
        };
        if rc != 0 {
            // SAFETY: closing a half-open (or never-opened) session is allowed.
            unsafe { nova_nvenc_close() };
            return Err(format!(
                "NVENC refused a {}{} {width}x{height}@{fps} session (code {rc})",
                codec.as_str(),
                if hdr { " HDR10" } else { "" }
            ));
        }
        Ok(Encoder { width, height, fps, bitrate_kbps, hdr, out: vec![0; INITIAL_OUT] })
    }

    /// Where SDR white lands if an 8-bit picture reaches this HDR session.
    pub fn set_sdr_white_nits(&mut self, nits: f32) {
        // SAFETY: by value.
        unsafe { nova_nvenc_set_sdr_white_nits(nits) }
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
        self.upload_pixels(pixels, stride, width, height, swap_rb, Pixels::Rgb8, dst)
    }

    /// [`Encoder::upload_rgb`] for any [`Pixels`] kind. An SDR session
    /// tone-maps a PQ picture; an HDR session places an SDR one at SDR white.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_pixels(
        &mut self,
        pixels: &[u8],
        stride: u32,
        width: u32,
        height: u32,
        swap_rb: bool,
        kind: Pixels,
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
                kind.code(),
            )
        };
        if rc == 0 { Ok(()) } else { Err("the upload into CUDA failed (logged)".into()) }
    }

    /// Import a captured DMA-BUF and scale it into `dst` of the session's
    /// picture, as [`Encoder::upload_rgb`] does for a host picture. The
    /// buffer is only read during the call: drop the frame afterwards. The
    /// channel order comes from the fourcc: the GPU copy converts by meaning,
    /// so there is no swap flag (unlike shared memory, whose bytes are read
    /// as they lie).
    pub fn upload_dmabuf(
        &mut self,
        frame: &super::vaapi::DmabufRef<'_>,
        pq: bool,
        dst: (u32, u32, u32, u32),
    ) -> Result<(), DmabufError> {
        use std::os::fd::AsRawFd;
        let n = frame.planes.len().min(4);
        if n == 0 {
            return Err(DmabufError::Failed);
        }
        let mut fds = [0 as c_int; 4];
        let mut offsets = [0u32; 4];
        let mut pitches = [0u32; 4];
        for (i, (fd, offset, pitch)) in frame.planes.iter().take(4).enumerate() {
            fds[i] = fd.as_raw_fd();
            offsets[i] = *offset;
            pitches[i] = *pitch;
        }
        // SAFETY: the fds stay open for the call (owned by `frame`); arrays by pointer.
        let rc = unsafe {
            nova_nvenc_upload_dmabuf(
                frame.width,
                frame.height,
                frame.drm_fourcc,
                frame.modifier,
                n as c_int,
                fds.as_ptr(),
                offsets.as_ptr(),
                pitches.as_ptr(),
                dst.0 as c_int,
                dst.1 as c_int,
                dst.2 as c_int,
                dst.3 as c_int,
                Pixels::of(frame.drm_fourcc, pq).code(),
            )
        };
        match rc {
            0 => Ok(()),
            -1 => Err(DmabufError::Unimportable),
            _ => Err(DmabufError::Failed),
        }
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

    fn pattern(w: u32, h: u32, salt: u8) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (n, p) in px.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((n as u32 % w) as u8, (n as u32 / w) as u8);
            p.copy_from_slice(&[x.wrapping_add(salt), y.wrapping_mul(3), x ^ y ^ salt, 255]);
        }
        px
    }

    /// B, G, R of every pixel of a BGRA picture, alpha ignored.
    fn bgr(px: &[u8]) -> Vec<[u8; 3]> {
        px.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect()
    }

    fn held(w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0u8; (w * h * 4) as usize];
        // SAFETY: `out` holds the session's picture.
        assert_eq!(unsafe { nova_nvenc_read_held(out.as_mut_ptr(), out.len() as c_int) }, 0);
        out
    }

    /// `XB24` / `AB24` are R,G,B,x in memory (the worker's own rule).
    fn is_rgbx(fourcc: u32) -> bool {
        matches!(fourcc, 0x3432_4258 | 0x3432_4241)
    }

    /// What a compositor hands out: it DRAWS its output into the screencast
    /// buffer through the buffer's own fourcc, and the stream must show the
    /// colour it drew. (A buffer filled through an RGBA8 texture and read
    /// back the same way cannot catch a channel-order bug: it agrees with
    /// itself whatever the driver stores.) Every 8-bit label, red, blue and
    /// cyan, through the production upload and swap rule.
    /// `cargo test -p nova-server --lib nvenc_dmabuf_colours -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nvenc_dmabuf_colours_as_a_compositor_draws_them() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        assert!(available(), "NVENC is not available");
        assert!(!dmabuf_modifiers(0x3432_5258).is_empty(), "the NVIDIA GPU should import XR24 DMA-BUFs");
        // Not the import test's size: the shim keeps one test buffer per size.
        let (w, h) = (256u32, 256u32);
        let mut enc = Encoder::open(Codec::H264, w, h, 60, 4000, false, false, Tuning::default()).unwrap();
        let blank = vec![0u8; (w * h * 4) as usize];
        let (mut fd, mut fourcc, mut modifier, mut offset, mut pitch, mut planes) = (-1, 0u32, 0u64, 0u32, 0u32, 0);
        // SAFETY: out-pointers to locals; `blank` covers w*h*4 bytes.
        let rc = unsafe {
            nova_nvenc_test_dmabuf(blank.as_ptr(), w, h, &mut fd, &mut fourcc, &mut modifier, &mut offset, &mut pitch, &mut planes)
        };
        assert_eq!(rc, 0, "EGL could not export a test DMA-BUF");
        // SAFETY: a fresh fd the shim handed over.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let planes = vec![(owned, offset, pitch)];
        let mut failures = Vec::new();
        let mut checked = 0;
        for (name, label) in [
            ("XR24", 0x3432_5258u32),
            ("AR24", 0x3432_5241),
            ("XB24", 0x3432_4258),
            ("AB24", 0x3432_4241),
            ("XR30", 0x3033_5258),
            ("AR30", 0x3033_5241),
            ("XB30", 0x3033_4258),
            ("AB30", 0x3033_4241),
        ] {
            if !dmabuf_modifiers(label).contains(&modifier) {
                println!("{name}: modifier 0x{modifier:016x} not offered for it, skipped");
                continue;
            }
            for (colour, rgb) in [("red", [1.0f32, 0.0, 0.0]), ("blue", [0.0, 0.0, 1.0]), ("cyan", [0.0, 1.0, 1.0])] {
                // SAFETY: the fd stays open for the call.
                let rc = unsafe {
                    nova_nvenc_test_render(w, h, label, modifier, planes[0].0.as_raw_fd(), offset, pitch, rgb[0], rgb[1], rgb[2])
                };
                assert_eq!(rc, 0, "could not draw into the buffer as {name}");
                let frame = super::super::vaapi::DmabufRef { drm_fourcc: label, width: w, height: h, modifier, planes: &planes };
                enc.upload_dmabuf(&frame, false, (0, 0, w, h)).expect("import");
                let px = held(w, h);
                let c = ((h / 2 * w + w / 2) * 4) as usize;
                let got = [px[c + 2], px[c + 1], px[c]]; // R, G, B
                let want = rgb.map(|v| (v * 255.0) as u8);
                checked += 1;
                println!("{name} {colour}: streamed R,G,B = {got:?}");
                if got.iter().zip(want).any(|(g, w)| g.abs_diff(w) > 3) {
                    failures.push(format!("{name} drawn {colour} streamed as R,G,B {got:?}"));
                }
            }
        }
        assert!(checked > 0, "no 8-bit label could be checked");
        assert!(failures.is_empty(), "colours changed on the way: {failures:#?}");
    }


    /// Zero-copy import, end to end on the GPU: a DMA-BUF made the way a
    /// compositor makes one (a GL texture exported with
    /// EGL_MESA_image_dma_buf_export, in the driver's own tiled layout), then
    /// imported, scaled 1:1 and read back: every pixel must arrive exactly.
    /// The same buffer refilled must show the new pixels through the cached
    /// import, and the session must still encode.
    /// `cargo test -p nova-server --lib nvenc_dmabuf_import -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nvenc_dmabuf_import() {
        use std::os::fd::{FromRawFd, OwnedFd};
        assert!(available(), "NVENC is not available");
        let xr24 = 0x3432_5258;
        let mods = dmabuf_modifiers(xr24);
        println!("XR24 imports with {} modifier(s): {:x?}", mods.len(), mods);
        assert!(!mods.is_empty(), "the NVIDIA GPU should import XR24 DMA-BUFs");
        let (w, h) = (256u32, 128u32);
        let mut enc = Encoder::open(Codec::H264, w, h, 60, 4000, false, false, Tuning::default()).unwrap();

        let first = pattern(w, h, 0);
        let (mut fd, mut fourcc, mut modifier, mut offset, mut pitch, mut planes) = (-1, 0u32, 0u64, 0u32, 0u32, 0);
        // SAFETY: out-pointers to locals; `first` covers w*h*4 bytes.
        let rc = unsafe {
            nova_nvenc_test_dmabuf(first.as_ptr(), w, h, &mut fd, &mut fourcc, &mut modifier, &mut offset, &mut pitch, &mut planes)
        };
        assert_eq!(rc, 0, "EGL could not export a test DMA-BUF");
        assert_eq!(planes, 1);
        println!(
            "test buffer: fourcc {:?} modifier 0x{modifier:016x} pitch {pitch} (offered: {})",
            String::from_utf8_lossy(&fourcc.to_le_bytes()),
            dmabuf_modifiers(fourcc).contains(&modifier)
        );
        // SAFETY: a fresh fd the shim handed over.
        let planes = vec![(unsafe { OwnedFd::from_raw_fd(fd) }, offset, pitch)];
        let frame = super::super::vaapi::DmabufRef { drm_fourcc: fourcc, width: w, height: h, modifier, planes: &planes };
        enc.upload_dmabuf(&frame, false, (0, 0, w, h)).expect("import");
        let got = held(w, h);
        assert!(
            bgr(&got) == bgr(&first),
            "the imported picture differs from what was drawn: got {:?}, drew {:?}",
            &got[1024 * 5 + 12..1024 * 5 + 24],
            &first[1024 * 5 + 12..1024 * 5 + 24]
        );

        let second = pattern(w, h, 77);
        // SAFETY: as above; a refill returns no new fd.
        let rc = unsafe {
            nova_nvenc_test_dmabuf(second.as_ptr(), w, h, &mut fd, &mut fourcc, &mut modifier, &mut offset, &mut pitch, &mut 0)
        };
        assert_eq!(rc, 0);
        enc.upload_dmabuf(&frame, false, (0, 0, w, h)).expect("cached import");
        assert!(bgr(&held(w, h)) == bgr(&second), "a cached import must show the buffer's current pixels");

        // Scaled into a letterbox: no error, black bars.
        enc.upload_dmabuf(&frame, false, (64, 0, 128, 64)).expect("scaled import");
        assert_eq!(&held(w, h)[..4], &[0, 0, 0, 255], "outside the rectangle is black");

        // The same memory labelled XR24 (B,G,R,x): the bytes R,G,B now mean
        // B,G,R, so the picture must arrive with red and blue traded — the
        // import honours the label, not the bytes.
        assert!(is_rgbx(fourcc), "the test buffer is expected to be AB24");
        let as_xr24 = super::super::vaapi::DmabufRef { drm_fourcc: 0x3432_5258, ..frame };
        enc.upload_dmabuf(&as_xr24, false, (0, 0, w, h)).expect("XR24 import");
        let swapped: Vec<[u8; 3]> = bgr(&second).into_iter().map(|[b, g, r]| [r, g, b]).collect();
        assert!(bgr(&held(w, h)) == swapped, "XR24 must be read as B,G,R,x memory");

        let out = enc.encode(1).unwrap().expect("a frame");
        assert!(out.idr);
        // An unknown layout is refused as unimportable, never crashes.
        let bad = super::super::vaapi::DmabufRef { modifier: 0x0bad_0000_0000_0001, ..frame };
        assert_eq!(enc.upload_dmabuf(&bad, false, (0, 0, w, h)), Err(DmabufError::Unimportable));
    }

    /// A LINEAR system-memory DMA-BUF (`/dev/udmabuf`), with both byte
    /// orders: each must arrive in its label's channel order.
    #[test]
    #[ignore = "needs an NVIDIA GPU and /dev/udmabuf"]
    fn nvenc_dmabuf_import_linear() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        assert!(available());
        let (w, h) = (256u32, 64u32);
        let size = (w * h * 4) as usize;
        // SAFETY: plain syscalls on fds this test owns.
        let memfd = unsafe {
            let fd = libc::memfd_create(c"nova-test".as_ptr(), libc::MFD_ALLOW_SEALING);
            assert!(fd >= 0);
            assert_eq!(libc::ftruncate(fd, size as libc::off_t), 0);
            assert_eq!(libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK), 0);
            OwnedFd::from_raw_fd(fd)
        };
        let Ok(udmabuf) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/udmabuf") else {
            println!("skipped: /dev/udmabuf is not accessible (it is usually root:kvm)");
            return;
        };
        #[repr(C)]
        struct Create {
            memfd: u32,
            flags: u32,
            offset: u64,
            size: u64,
        }
        let req = Create { memfd: memfd.as_raw_fd() as u32, flags: 1, offset: 0, size: size as u64 };
        // SAFETY: UDMABUF_CREATE = _IOW('u', 0x42, struct udmabuf_create).
        let buf = unsafe { libc::ioctl(udmabuf.as_raw_fd(), 0x4018_7542, &req) };
        assert!(buf >= 0, "UDMABUF_CREATE failed");
        // SAFETY: a new fd.
        let buf = unsafe { OwnedFd::from_raw_fd(buf) };
        // SAFETY: the memfd is `size` bytes.
        let map = unsafe {
            libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd.as_raw_fd(), 0)
        };
        assert_ne!(map, libc::MAP_FAILED);
        // SAFETY: mapped for `size` bytes.
        let mem = unsafe { std::slice::from_raw_parts_mut(map as *mut u8, size) };
        let mut enc = Encoder::open(Codec::H264, w, h, 60, 4000, false, false, Tuning::default()).unwrap();
        let pic = pattern(w, h, 5);
        for (fourcc, swap) in [(0x3432_5258u32, false), (0x3432_4258u32, true)] {
            for (src, dst) in pic.chunks_exact(4).zip(mem.chunks_exact_mut(4)) {
                // XR24 memory is B,G,R,x; XB24 memory is R,G,B,x.
                dst.copy_from_slice(&if swap { [src[2], src[1], src[0], 255] } else { [src[0], src[1], src[2], 255] });
            }
            let planes = vec![(buf.try_clone().unwrap(), 0, w * 4)];
            let frame = super::super::vaapi::DmabufRef { drm_fourcc: fourcc, width: w, height: h, modifier: 0, planes: &planes };
            match enc.upload_dmabuf(&frame, false, (0, 0, w, h)) {
                Ok(()) => {
                    assert!(bgr(&held(w, h)) == bgr(&pic), "fourcc 0x{fourcc:08x}: wrong pixels");
                    println!("LINEAR 0x{fourcc:08x}: imported, pixels exact");
                }
                Err(e) => println!("LINEAR 0x{fourcc:08x}: this driver does not import system-memory DMA-BUFs ({e:?})"),
            }
        }
        // SAFETY: unmapping our own mapping.
        unsafe { libc::munmap(map, size) };
    }


    /// The P010 kernel's maths on the CPU, for one pixel already in BT.2020
    /// PQ R'G'B' [0, 1]: (Y, Cb, Cr) as 10-bit full-range codes.
    fn yuv2020(r: f32, g: f32, b: f32) -> (i32, i32, i32) {
        let y = 0.2627 * r + 0.6780 * g + 0.0593 * b;
        let u = -0.13963 * r - 0.36037 * g + 0.5 * b + 0.5;
        let v = 0.5 * r - 0.459786 * g - 0.040214 * b + 0.5;
        let q = |x: f32| (x.clamp(0.0, 1.0) * 1023.0 + 0.5) as i32;
        (q(y), q(u), q(v))
    }

    fn pq(l: f32) -> f32 {
        let (m1, m2) = (2610.0 / 16384.0, 128.0 * 2523.0 / 4096.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 32.0 * 2413.0 / 4096.0, 32.0 * 2392.0 / 4096.0);
        let lp = l.clamp(0.0, 1.0).powf(m1);
        ((c1 + c2 * lp) / (1.0 + c3 * lp)).powf(m2)
    }

    /// HDR10 on Linux NVENC: 10-bit BT.2020 PQ colour bars (what an HDR
    /// capture delivers) through the P010 conversion kernel — checked code
    /// for code against the CPU — then HEVC Main10 and AV1 10-bit sessions
    /// whose streams FFmpeg must read as BT.2020 / PQ / full range, HEVC with
    /// the HDR10 SEI. An 8-bit picture in an HDR session lands SDR white at
    /// the configured nits.
    /// `cargo test -p nova-server --release --lib nvenc_linux_hdr -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an NVIDIA GPU and ffprobe"]
    fn nvenc_linux_hdr() {
        assert!(available());
        let (w, h) = (640u32, 360u32);
        // Eight vertical bars of 10-bit R'G'B' (xRGB2101010: B bits 0-9).
        let bars: [(u32, u32, u32); 8] =
            [(1023, 1023, 1023), (1023, 1023, 0), (0, 1023, 1023), (0, 1023, 0), (1023, 0, 1023), (1023, 0, 0), (0, 0, 1023), (520, 520, 520)];
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (n, p) in px.chunks_exact_mut(4).enumerate() {
            let (r, g, b) = bars[(n as u32 % w) as usize * 8 / w as usize];
            p.copy_from_slice(&(b | g << 10 | r << 20 | 3 << 30).to_le_bytes());
        }
        set_hdr_metadata(1000, 1000, 400);
        for codec in [Codec::Hevc, Codec::Av1] {
            if !probe_hdr(codec) {
                println!("{}: no 10-bit HDR encode on this GPU", codec.as_str());
                continue;
            }
            let mut enc = Encoder::open_hdr(codec, w, h, 60, 8000, false, false, Tuning::default(), true).unwrap();
            assert!(enc.hdr);
            enc.upload_pixels(&px, w * 4, w, h, false, Pixels::Rgb10Pq, (0, 0, w, h)).unwrap();
            let mut p010 = vec![0u8; (w * h * 3) as usize];
            // SAFETY: P010 is width * height * 3 bytes.
            assert_eq!(unsafe { nova_nvenc_read_held(p010.as_mut_ptr(), p010.len() as c_int) }, 0);
            let word = |i: usize| (u16::from_le_bytes([p010[i * 2], p010[i * 2 + 1]]) >> 6) as i32;
            for (k, (r, g, b)) in bars.iter().enumerate() {
                let x = (k as u32 * w / 8 + w / 16) & !1; // mid-bar, even column
                let y = 100u32;
                let want = yuv2020(*r as f32 / 1023.0, *g as f32 / 1023.0, *b as f32 / 1023.0);
                let got_y = word((y * w + x) as usize);
                let c = (w * h + (y / 2) * w + x) as usize; // interleaved Cb,Cr at the 2x2 block
                let (got_u, got_v) = (word(c), word(c + 1));
                assert!(
                    (got_y - want.0).abs() <= 1 && (got_u - want.1).abs() <= 1 && (got_v - want.2).abs() <= 1,
                    "bar {k}: got YCbCr ({got_y}, {got_u}, {got_v}), want {want:?}"
                );
            }

            // Encode a second of it and look at the stream from outside.
            let path = std::env::temp_dir().join(format!("nova-hdr-{}.{}", codec.as_str(), if codec == Codec::Hevc { "h265" } else { "obu" }));
            let mut stream = vec![];
            for i in 1..=60u32 {
                let out = enc.encode(i).unwrap().expect("a frame");
                assert_eq!(out.idr, i == 1);
                stream.extend_from_slice(&out.data);
            }
            drop(enc);
            std::fs::write(&path, &stream).unwrap();
            let probe = std::process::Command::new("ffprobe")
                .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_frames", "-show_entries"])
                .arg("frame=pix_fmt,color_range,color_space,color_primaries,color_transfer:side_data")
                .arg(&path)
                .output()
                .expect("ffprobe");
            let text = String::from_utf8_lossy(&probe.stdout);
            println!("{} HDR10: {} bytes\n{text}", codec.as_str(), stream.len());
            for want in ["pix_fmt=yuv420p10le", "color_range=pc", "color_space=bt2020nc", "color_primaries=bt2020", "color_transfer=smpte2084"] {
                assert!(text.contains(want), "{}: ffprobe did not report {want}", codec.as_str());
            }
            if codec == Codec::Hevc {
                assert!(text.contains("Mastering display metadata"), "HEVC: the MDCV SEI is missing");
                assert!(text.contains("max_content=1000") && text.contains("max_average=400"), "HEVC: the MaxCLL SEI is wrong");
            }
        }

        // An 8-bit (sRGB) picture in an HDR session: SDR white at 280 nits.
        let mut enc = Encoder::open_hdr(Codec::Hevc, w, h, 60, 8000, false, false, Tuning::default(), true).unwrap();
        enc.set_sdr_white_nits(280.0);
        let white = vec![255u8; (w * h * 4) as usize];
        enc.upload_rgb(&white, w * 4, w, h, false, (0, 0, w, h)).unwrap();
        let mut p010 = vec![0u8; (w * h * 3) as usize];
        // SAFETY: as above.
        assert_eq!(unsafe { nova_nvenc_read_held(p010.as_mut_ptr(), p010.len() as c_int) }, 0);
        let y = (u16::from_le_bytes([p010[0], p010[1]]) >> 6) as i32;
        let want = (pq(280.0 / 10000.0) * 1023.0 + 0.5) as i32;
        assert!((y - want).abs() <= 2, "SDR white in HDR: Y {y}, want {want}");
        println!("SDR white at 280 nits → PQ code {y} (want {want})");
        drop(enc);

        // And back: an SDR session fed the HDR desktop. PQ at SDR white is
        // sRGB white; PQ black is black; 10-bit SDR content is its top bits.
        let mut enc = Encoder::open(Codec::Hevc, w, h, 60, 8000, false, false, Tuning::default()).unwrap();
        enc.set_sdr_white_nits(280.0);
        let code = |v: f32| ((v * 1023.0 + 0.5) as u32).min(1023);
        let white_pq = code(pq(280.0 / 10000.0));
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (n, p) in px.chunks_exact_mut(4).enumerate() {
            let v = if (n as u32 % w) < w / 2 { white_pq } else { 0 };
            p.copy_from_slice(&(v | v << 10 | v << 20).to_le_bytes());
        }
        enc.upload_pixels(&px, w * 4, w, h, false, Pixels::Rgb10Pq, (0, 0, w, h)).unwrap();
        let got = held(w, h);
        assert!(got[..3].iter().all(|c| *c >= 252), "PQ SDR white must tone-map to white, got {:?}", &got[..4]);
        let right = ((w - 1) * 4) as usize;
        assert!(got[right..right + 3].iter().all(|c| *c <= 1), "PQ black must stay black");
        enc.upload_pixels(&px, w * 4, w, h, false, Pixels::Rgb10, (0, 0, w, h)).unwrap();
        let expect = (white_pq * 255 + 511) / 1023;
        assert!(held(w, h)[..3].iter().all(|c| (*c as i32 - expect as i32).abs() <= 1), "10-bit SDR keeps its value");
    }
}
