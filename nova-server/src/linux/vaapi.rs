//! VA-API encoding through `libnova_vaapi.so` (nova-server/vaapi/), which this
//! module `dlopen`s at run time.
//!
//! Never linked: a static import would put libva in `nova-server`'s NEEDED
//! list, which CI forbids (`readelf -d`), and would stop a box without VA-API
//! from starting at all. With dlopen, a missing library, a missing GPU or a
//! driver that cannot encode each become a log line and the host carries on
//! with the test pattern.
//!
//! Search order for the library: `$NOVA_VAAPI_LIB`, beside the executable,
//! `<exe>/../lib/nova/`, then the dynamic linker's own path.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::encoder::Codec;

/// Must equal `NOVA_VAAPI_ABI` in nova_vaapi.h.
const ABI: u32 = 1;
const LIB_NAME: &str = "libnova_vaapi.so";

pub const CAP_H264: u32 = 0x01;
pub const CAP_HEVC: u32 = 0x02;
pub const CAP_AV1: u32 = 0x04;
pub const CAP_VPP: u32 = 0x80;

#[repr(C)]
struct OpenParams {
    abi: u32,
    codec: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    render_node: *const c_char,
    va_display: *mut c_void,
}

#[repr(C)]
struct RawDmabuf {
    drm_fourcc: u32,
    width: u32,
    height: u32,
    modifier: u64,
    num_planes: u32,
    fd: [i32; 4],
    offset: [u32; 4],
    pitch: [u32; 4],
}

/// Where the captured picture sits inside the encoded frame.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Fit `src` into `dst` keeping its aspect ratio, centred, with even
    /// offsets and sizes (4:2:0 chroma is 2x2).
    pub fn fit(src: (u32, u32), dst: (u32, u32)) -> Rect {
        let (sw, sh) = (u64::from(src.0.max(1)), u64::from(src.1.max(1)));
        let (dw, dh) = (u64::from(dst.0), u64::from(dst.1));
        let (w, h) = if sw * dh >= sh * dw { (dw, sh * dw / sw) } else { (sw * dh / sh, dh) };
        let (w, h) = ((w as u32).max(2) & !1, (h as u32).max(2) & !1);
        Rect { x: ((dst.0 - w.min(dst.0)) / 2) & !1, y: ((dst.1 - h.min(dst.1)) / 2) & !1, width: w, height: h }
    }
}

type AbiFn = unsafe extern "C" fn() -> u32;
type ProbeFn = unsafe extern "C" fn(*const c_char, *mut u32, *mut c_char, usize) -> c_int;
type OpenFn = unsafe extern "C" fn(*const OpenParams, *mut c_char, usize) -> *mut c_void;
type UploadDmabufFn = unsafe extern "C" fn(*mut c_void, *const RawDmabuf, *const Rect) -> c_int;
type UploadShmFn = unsafe extern "C" fn(*mut c_void, *const u8, u32, u32, u32, u32, *const Rect) -> c_int;
type EncodeFn = unsafe extern "C" fn(*mut c_void, c_int, *mut *const u8, *mut usize, *mut c_int) -> c_int;
type SetBitrateFn = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type ErrorFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type CloseFn = unsafe extern "C" fn(*mut c_void);

/// The loaded library. Lives for the rest of the process (never dlclose'd).
pub struct Library {
    pub path: PathBuf,
    probe: ProbeFn,
    open: OpenFn,
    upload_dmabuf: UploadDmabufFn,
    upload_shm: UploadShmFn,
    encode: EncodeFn,
    set_bitrate: SetBitrateFn,
    error: ErrorFn,
    close: CloseFn,
}

/// Load `libnova_vaapi.so` once; later calls return the same answer.
pub fn library() -> Result<&'static Library, String> {
    static LIB: OnceLock<Result<Library, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(p) = std::env::var_os("NOVA_VAAPI_LIB") {
        paths.push(PathBuf::from(p));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        paths.push(dir.join(LIB_NAME));
        paths.push(dir.join("../lib/nova").join(LIB_NAME));
    }
    // Bare name: the dynamic linker's search path (ldconfig, LD_LIBRARY_PATH).
    paths.push(PathBuf::from(LIB_NAME));
    paths
}

fn dlerror() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated thread-local string.
    let e = unsafe { libc::dlerror() };
    if e.is_null() {
        "unknown error".into()
    } else {
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    }
}

fn load() -> Result<Library, String> {
    let mut tried = Vec::new();
    for path in candidates() {
        let bare = path.components().count() == 1;
        if !bare && !path.exists() {
            continue;
        }
        let c = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: a valid C string; RTLD_LOCAL keeps FFmpeg's symbols private.
        let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // dlerror usually names the file itself; don't say it twice.
            let why = dlerror();
            let name = path.display().to_string();
            tried.push(if why.starts_with(&name) { why } else { format!("{name}: {why}") });
            continue;
        }
        return bind(handle, path);
    }
    Err(if tried.is_empty() {
        format!("{LIB_NAME} not found (beside the executable, or set NOVA_VAAPI_LIB)")
    } else {
        tried.join("; ")
    })
}

fn bind(handle: *mut c_void, path: PathBuf) -> Result<Library, String> {
    unsafe fn sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
        // SAFETY: the caller names a symbol whose C signature matches T.
        let p = unsafe { libc::dlsym(handle, name.as_ptr()) };
        if p.is_null() {
            return Err(format!("missing symbol {}", name.to_string_lossy()));
        }
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
    }
    // SAFETY: every type matches the declaration in nova_vaapi.h.
    unsafe {
        let abi: AbiFn = sym(handle, c"nova_vaapi_abi")?;
        let found = abi();
        if found != ABI {
            return Err(format!("{} has ABI {found}, this host needs {ABI}", path.display()));
        }
        Ok(Library {
            probe: sym(handle, c"nova_vaapi_probe")?,
            open: sym(handle, c"nova_vaapi_open")?,
            upload_dmabuf: sym(handle, c"nova_vaapi_upload_dmabuf")?,
            upload_shm: sym(handle, c"nova_vaapi_upload_shm")?,
            encode: sym(handle, c"nova_vaapi_encode")?,
            set_bitrate: sym(handle, c"nova_vaapi_set_bitrate")?,
            error: sym(handle, c"nova_vaapi_error")?,
            close: sym(handle, c"nova_vaapi_close")?,
            path,
        })
    }
}

/// One render node and what it can encode.
#[derive(Debug, Clone)]
pub struct Gpu {
    pub node: PathBuf,
    pub vendor: String,
    pub caps: u32,
}

impl Gpu {
    pub fn encodes(&self, codec: Codec) -> bool {
        self.caps & CAP_VPP != 0 && self.caps & codec_cap(codec) != 0
    }

    pub fn describe(&self) -> String {
        let mut c = Vec::new();
        for (bit, name) in [(CAP_H264, "H.264"), (CAP_HEVC, "HEVC"), (CAP_AV1, "AV1")] {
            if self.caps & bit != 0 {
                c.push(name);
            }
        }
        if c.is_empty() {
            c.push("no encoders");
        }
        if self.caps & CAP_VPP == 0 {
            c.push("NO video processing");
        }
        format!("{} ({}): {}", self.node.display(), self.vendor, c.join(", "))
    }

    /// `ServerCodecModeSupport` bits for what this GPU encodes (8-bit only).
    pub fn codec_mode_bits(&self) -> u32 {
        let mut bits = 0;
        if self.encodes(Codec::H264) {
            bits |= 0x0001;
        }
        if self.encodes(Codec::Hevc) {
            bits |= 0x0100;
        }
        if self.encodes(Codec::Av1) {
            bits |= crate::encoder::SCM_AV1_MAIN8;
        }
        bits
    }
}

fn codec_cap(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => CAP_H264,
        Codec::Hevc => CAP_HEVC,
        Codec::Av1 => CAP_AV1,
    }
}

fn codec_id(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => 0,
        Codec::Hevc => 1,
        Codec::Av1 => 2,
    }
}

/// `/dev/dri/renderD*`, or just `$NOVA_RENDER_NODE` when set.
pub fn render_nodes() -> Vec<PathBuf> {
    if let Some(n) = std::env::var_os("NOVA_RENDER_NODE") {
        return vec![PathBuf::from(n)];
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD")))
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes
}

impl Library {
    pub fn probe(&self, node: &Path) -> Result<Gpu, String> {
        let c = CString::new(node.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        let mut caps = 0u32;
        let mut vendor = [0 as c_char; 128];
        // SAFETY: valid pointers and lengths.
        let rc = unsafe { (self.probe)(c.as_ptr(), &mut caps, vendor.as_mut_ptr(), vendor.len()) };
        if rc != 0 {
            return Err(format!("{}: VA-API could not open it", node.display()));
        }
        let vendor = unsafe { CStr::from_ptr(vendor.as_ptr()) }.to_string_lossy().into_owned();
        Ok(Gpu { node: node.to_path_buf(), vendor, caps })
    }
}

/// Probe every render node and pick the one that encodes the most codecs
/// (ties: the first). An NVIDIA node usually has a VA-API driver for decode
/// only, which is why a node is judged by its encode entrypoints.
pub fn best_gpu() -> Result<Gpu, String> {
    let lib = library()?;
    println!("🖥️  VA-API: {}", lib.path.display());
    let nodes = render_nodes();
    if nodes.is_empty() {
        return Err("no /dev/dri/renderD* node (no GPU, or no access to it)".into());
    }
    let mut best: Option<Gpu> = None;
    let mut notes = Vec::new();
    for node in nodes {
        match lib.probe(&node) {
            Ok(gpu) => {
                println!("🖥️  VA-API {}", gpu.describe());
                let score = |g: &Gpu| if g.caps & CAP_VPP == 0 { 0 } else { (g.caps & 0x7).count_ones() };
                if score(&gpu) > best.as_ref().map_or(0, score) {
                    best = Some(gpu);
                }
            }
            Err(e) => notes.push(e),
        }
    }
    best.filter(|g| g.encodes(Codec::H264)).ok_or_else(|| {
        if notes.is_empty() {
            "no render node can encode H.264 with video processing".into()
        } else {
            notes.join("; ")
        }
    })
}

/// A captured frame's DMA-BUF planes, borrowed for one upload.
pub struct DmabufRef<'a> {
    pub drm_fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub modifier: u64,
    pub planes: &'a [(OwnedFd, u32, u32)], // (fd, offset, pitch)
}

/// An open encoder session. Not shared between threads; it moves with the
/// Worker task.
pub struct Encoder {
    lib: &'static Library,
    handle: *mut c_void,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
}

// SAFETY: the handle is used from one thread at a time (&mut self), and the
// library keeps no thread-affine state.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn open(gpu: &Gpu, codec: Codec, width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self, String> {
        let lib = library()?;
        let node = CString::new(gpu.node.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        let params = OpenParams {
            abi: ABI,
            codec: codec_id(codec),
            width,
            height,
            fps,
            bitrate_kbps,
            render_node: node.as_ptr(),
            va_display: std::ptr::null_mut(),
        };
        let mut err = [0 as c_char; 256];
        // SAFETY: params and err outlive the call.
        let handle = unsafe { (lib.open)(&params, err.as_mut_ptr(), err.len()) };
        if handle.is_null() {
            return Err(unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned());
        }
        Ok(Self { lib, handle, width, height, bitrate_kbps })
    }

    fn last_error(&self) -> String {
        // SAFETY: never NULL, valid until the next call on the handle.
        unsafe { CStr::from_ptr((self.lib.error)(self.handle)) }.to_string_lossy().into_owned()
    }

    pub fn upload_dmabuf(&mut self, d: &DmabufRef<'_>, dst: Rect) -> Result<(), String> {
        let mut raw = RawDmabuf {
            drm_fourcc: d.drm_fourcc,
            width: d.width,
            height: d.height,
            modifier: d.modifier,
            num_planes: d.planes.len().min(4) as u32,
            fd: [-1; 4],
            offset: [0; 4],
            pitch: [0; 4],
        };
        for (i, (fd, offset, pitch)) in d.planes.iter().take(4).enumerate() {
            raw.fd[i] = fd.as_raw_fd();
            raw.offset[i] = *offset;
            raw.pitch[i] = *pitch;
        }
        // SAFETY: the fds stay open for the call (borrowed from `d`).
        match unsafe { (self.lib.upload_dmabuf)(self.handle, &raw, &dst) } {
            0 => Ok(()),
            _ => Err(self.last_error()),
        }
    }

    pub fn upload_shm(&mut self, data: &[u8], stride: u32, drm_fourcc: u32, width: u32, height: u32, dst: Rect) -> Result<(), String> {
        if (stride as usize) * (height as usize) > data.len() || stride < width * 4 {
            return Err(format!("shm frame too small ({} bytes for {width}x{height}, stride {stride})", data.len()));
        }
        // SAFETY: bounds checked above.
        match unsafe { (self.lib.upload_shm)(self.handle, data.as_ptr(), stride, drm_fourcc, width, height, &dst) } {
            0 => Ok(()),
            _ => Err(self.last_error()),
        }
    }

    /// Encode the latest uploaded picture. `Ok(None)` = nothing uploaded yet.
    pub fn encode(&mut self, force_idr: bool) -> Result<Option<(Vec<u8>, bool)>, String> {
        let mut data: *const u8 = std::ptr::null();
        let mut len = 0usize;
        let mut idr: c_int = 0;
        // SAFETY: out-pointers are valid; the packet is copied before the next call.
        match unsafe { (self.lib.encode)(self.handle, c_int::from(force_idr), &mut data, &mut len, &mut idr) } {
            0 => Ok(Some((unsafe { std::slice::from_raw_parts(data, len) }.to_vec(), idr != 0))),
            1 => Ok(None),
            _ => Err(self.last_error()),
        }
    }

    /// Retarget the rate. Reopens the encoder: the next frame is an IDR.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<(), String> {
        // SAFETY: valid handle.
        match unsafe { (self.lib.set_bitrate)(self.handle, kbps) } {
            0 => {
                self.bitrate_kbps = kbps;
                Ok(())
            }
            _ => Err(self.last_error()),
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle came from open and is closed once.
        unsafe { (self.lib.close)(self.handle) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_letterboxes_and_pillarboxes_with_even_geometry() {
        // Same aspect: fills.
        assert_eq!(Rect::fit((2560, 1440), (1920, 1080)), Rect { x: 0, y: 0, width: 1920, height: 1080 });
        // 16:10 into 16:9: pillarbox.
        assert_eq!(Rect::fit((1920, 1200), (1920, 1080)), Rect { x: 96, y: 0, width: 1728, height: 1080 });
        // 21:9 into 16:9: letterbox.
        let r = Rect::fit((3440, 1440), (1920, 1080));
        assert_eq!((r.x, r.width), (0, 1920));
        assert!(r.height < 1080 && r.y > 0);
        for v in [r.x, r.y, r.width, r.height] {
            assert_eq!(v % 2, 0, "{r:?}");
        }
    }

    #[test]
    fn codec_mode_bits_follow_the_probe() {
        let gpu = |caps| Gpu { node: "/dev/dri/renderD128".into(), vendor: String::new(), caps };
        assert_eq!(gpu(CAP_VPP | CAP_H264).codec_mode_bits(), 0x0001);
        assert_eq!(gpu(CAP_VPP | CAP_H264 | CAP_HEVC | CAP_AV1).codec_mode_bits(), 0x1101);
        assert_eq!(gpu(CAP_H264 | CAP_HEVC).codec_mode_bits(), 0, "no VPP, no RGB input, nothing usable");
    }

    /// The library is optional at run time, so not finding it must be an
    /// error value, never a crash.
    #[test]
    fn a_missing_library_is_an_error_not_a_panic() {
        let lib = CString::new("/nonexistent/libnova_vaapi.so").unwrap();
        let h = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_NOW) };
        assert!(h.is_null());
        assert!(!dlerror().is_empty());
    }
}
