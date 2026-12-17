//! Linux twin of `encoder.rs`, mounted as `crate::encoder` (see `linux/mod.rs`).
//!
//! The FFI-free half is shared verbatim. The rest are Phase 0 stubs: nothing
//! on Linux drives the control path yet. When the encoder lands, these call
//! `libnova_shim.so`, which exports the same C ABI as `nova_shim.dll`
//! (`RequestIdrFrame`, `QueueRepair`, `ReconfigureBitrate`, …) so the Rust
//! side of the repair ladder and QoS stays identical.

pub use crate::encoder_state::*;

/// No reference-frame invalidation is advertised on Linux yet. VA-API has none
/// (every repair is an IDR, as on AMF/QSV); NVENC-on-CUDA will bring the
/// shim's RFI → LTR → IDR ladder with it, at which point this has to become a
/// per-backend runtime answer rather than a constant.
pub const RFI_ENABLED: bool = false;

/// Force the next encoded frame to be an IDR. Phase 0: no encoder exists.
pub fn request_idr_global() {}

/// Record a client-reported lost range for the encode thread. Phase 0: no
/// encoder exists, and with `RFI_ENABLED = false` the control path asks for an
/// IDR instead of calling this anyway.
pub fn queue_repair(_first_frame: u64, _last_frame: u64, _local: bool) {}

/// Retarget the encoder's CBR rate (called by `qos::QosController`). No
/// encoder exists yet.
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub fn reconfigure_bitrate(_bitrate_kbps: u32, _fps: u32) {}

/// The HDR10 mastering-display / content-light values (`[hdr]` in nova.toml).
/// Phase 1: the test-pattern encoder is SDR, so nothing consumes them yet.
pub fn set_hdr_metadata(_max_luminance_nits: u16, _max_cll_nits: u16, _max_fall_nits: u16) {}

/// `[stream] allow_level6_dpb`. Phase 1: the test pattern uses one reference
/// and no DPB policy.
pub fn set_deep_dpb_authorized(_authorized: bool) {}
