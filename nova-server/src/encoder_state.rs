//! Encoder state that is not the encoder: what a session negotiated, the
//! congestion and keyframe-storm signals between the control thread and the
//! encode loop, and which codecs the encoder GPU can be offered for.
//!
//! Split out of `encoder.rs` (Linux Phase 0, 2026-12-16) because the protocol
//! code — pairing's `/serverinfo`, RTSP's SDP, QoS, Echo negotiation — reads
//! all of it and none of it touches a GPU. `encoder.rs` (Windows) and
//! `linux/encoder.rs` both re-export this module, so every `crate::encoder::X`
//! path is unchanged on either platform. Moved verbatim; nothing here changed.

use std::sync::atomic::{AtomicI32, Ordering};

// ── Congestion-control state ─────────────────────────────────────────────────
// STREAM_BITRATE_KBPS: the active CBR target for the current session.
// Written by lib.rs on session start / reconfigure; read by control.rs when
// computing a congestion-triggered reduction.
static STREAM_BITRATE_KBPS: AtomicI32 = AtomicI32::new(0);

// CONGESTION_BITRATE_KBPS: pending bitrate set by the control thread on
// PT_LOSS_STATS. -1 = no pending change. compare_exchange consolidates rapid
// loss reports into a single reduction; the main loop calls take_congestion_bitrate()
// to claim it and then applies the reconfigure.
static CONGESTION_BITRATE_KBPS: AtomicI32 = AtomicI32::new(-1);

pub fn set_stream_bitrate_kbps(kbps: i32) {
    STREAM_BITRATE_KBPS.store(kbps, Ordering::Relaxed);
}

pub fn get_stream_bitrate_kbps() -> i32 {
    STREAM_BITRATE_KBPS.load(Ordering::Relaxed)
}

/// Called from the control thread on PT_LOSS_STATS. Signals a 20% bitrate cut;
/// compare_exchange ensures multiple rapid loss reports collapse to one signal.
pub fn signal_congestion_reduction() {
    let cur = STREAM_BITRATE_KBPS.load(Ordering::Relaxed);
    if cur > 0 {
        let reduced = (cur * 4 / 5).max(1000); // floor at 1 Mbps
        let _ = CONGESTION_BITRATE_KBPS.compare_exchange(
            -1, reduced, Ordering::Relaxed, Ordering::Relaxed,
        );
    }
}

/// Main loop: atomically claim and return any pending congestion bitrate (Kbps).
/// Returns None when no signal is pending; clears the signal on return.
pub fn take_congestion_bitrate() -> Option<u32> {
    let v = CONGESTION_BITRATE_KBPS.swap(-1, Ordering::Relaxed);
    if v >= 0 { Some(v as u32) } else { None }
}

// KEYFRAME_STORM_EVENT: the latest storm edge the Master reported (1 = began,
// 0 = ended, -1 = none pending). Latest wins: a storm that began and ended
// between two QoS ticks reads as "ended", which QoS ignores without a
// snapshot — nothing was cut that it would need to give back.
static KEYFRAME_STORM_EVENT: AtomicI32 = AtomicI32::new(-1);

/// The Master's control thread (via `ControlMsg::KeyframeStorm`, or directly
/// in the monolithic deployment) reports a storm edge.
pub fn note_keyframe_storm(active: bool) {
    KEYFRAME_STORM_EVENT.store(active as i32, Ordering::Relaxed);
}

/// QoS claims the pending storm edge, if any.
pub fn take_keyframe_storm_event() -> Option<bool> {
    match KEYFRAME_STORM_EVENT.swap(-1, Ordering::Relaxed) {
        -1 => None,
        v => Some(v != 0),
    }
}

// ── Which codecs clients may be offered ─────────────────────────────────────
//
// H.264 and HEVC are offered unconditionally, as they always were. AV1 is
// offered only when the GPU that actually encodes has been PROBED and can:
// NVENC from Ada (RTX 40) on, AMF from RDNA 3 (the 9800X3D's RDNA 2 iGPU
// cannot), Quick Sync from Arc / Xe-LPG. Advertising it unconditionally let a
// client negotiate AV1 and then fail the session at encoder open.
//
// The probe runs in whichever process owns the encoder device: the Worker
// (which reports it to the Master in `ControlMsg::WorkerCapabilities`, because
// the Master in Session 0 owns /serverinfo, RTSP and Echo negotiation) or the
// monolithic host. Until a result is known, AV1 is NOT offered: a client that
// asks in that window negotiates HEVC, which is always safe, and the next
// /serverinfo after the report offers AV1.

/// GameStream `ServerCodecModeSupport` bit for AV1 Main8 (moonlight-common-c
/// `SCM_AV1_MAIN8`).
pub const SCM_AV1_MAIN8: u32 = 0x1000;

/// The most `/serverinfo` ever advertises (ServerCodecModeSupport), before
/// [`advertised_codec_modes`] drops what the encoder cannot do. Windows:
/// H.264 | HEVC Main8 | HEVC Main10 | AV1 Main8, fixed.
#[cfg(windows)]
pub const CODEC_MODE_CEILING: u32 = 0x1301;

#[cfg(windows)]
pub fn codec_mode_ceiling() -> u32 {
    CODEC_MODE_CEILING
}

/// Linux decides its ceiling at start-up, from what the chosen video backend
/// encodes: H.264 alone for the test pattern, the probed codecs for a GPU.
/// Set before the Master starts.
#[cfg(target_os = "linux")]
static CODEC_MODE_CEILING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0001);

/// HEVC Main10 (`0x200`), the HDR10 bit clients key `dynamicRangeMode` on.
#[cfg(target_os = "linux")]
pub const SCM_HEVC_MAIN10: u32 = 0x0200;

/// Linux HDR10 is offered only when BOTH hold: the encoder does it (NVENC's
/// probed HEVC Main10, set at start-up) and the desktop's capture was last
/// seen delivering BT.2020 PQ frames. An SDR desktop never advertises HDR —
/// nothing is up-converted to look like it.
#[cfg(target_os = "linux")]
static HDR_ENCODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "linux")]
static HDR_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
pub fn codec_mode_ceiling() -> u32 {
    let base = CODEC_MODE_CEILING.load(Ordering::Relaxed);
    if hdr_offered() && base & 0x0100 != 0 { base | SCM_HEVC_MAIN10 } else { base & !SCM_HEVC_MAIN10 }
}

/// The encoder can make HDR10 (start-up probe).
#[cfg(target_os = "linux")]
pub fn set_hdr_encode_supported(yes: bool) {
    HDR_ENCODE.store(yes, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
pub fn hdr_encode_supported() -> bool {
    HDR_ENCODE.load(Ordering::Relaxed)
}

/// What the latest capture delivers. Logs when this changes what clients
/// are offered; it applies from the next session on (a client fixes its
/// decoder when it connects).
#[cfg(target_os = "linux")]
pub fn set_hdr_capture(hdr: bool) {
    if HDR_CAPTURE.swap(hdr, Ordering::Relaxed) != hdr && hdr_encode_supported() {
        if hdr {
            println!(
                "🌈 HDR: the desktop's capture is BT.2020 PQ — HEVC Main10 HDR10 is now offered (ServerCodecModeSupport {:#06x}); it applies from the next session",
                advertised_codec_modes(codec_mode_ceiling())
            );
        } else {
            println!("🌈 HDR: the desktop's capture is SDR again — HDR10 is no longer offered");
        }
    }
}

/// HDR10 is advertised (encoder able and capture HDR).
#[cfg(target_os = "linux")]
pub fn hdr_offered() -> bool {
    HDR_ENCODE.load(Ordering::Relaxed) && HDR_CAPTURE.load(Ordering::Relaxed)
}

/// H.264 is always kept: every client can decode it, and a session is never
/// left with no codec to negotiate.
#[cfg(target_os = "linux")]
pub fn set_codec_mode_ceiling(bits: u32) {
    CODEC_MODE_CEILING.store((bits | 0x0001) & !SCM_HEVC_MAIN10, Ordering::Relaxed);
}

const AV1_UNKNOWN: u8 = 0;
const AV1_NO: u8 = 1;
const AV1_YES: u8 = 2;
static AV1_ENCODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(AV1_UNKNOWN);

/// Record the encoder GPU's AV1 capability (from a local probe or a Worker's
/// report). Logs only when the answer changes.
pub fn set_av1_encode_supported(supported: bool) {
    let new = if supported { AV1_YES } else { AV1_NO };
    if AV1_ENCODE.swap(new, Ordering::Relaxed) != new {
        println!(
            "🎞️  AV1 is {} to clients (ServerCodecModeSupport {:#x})",
            if supported { "now offered" } else { "NOT offered — the encoder GPU cannot encode it" },
            advertised_codec_modes(codec_mode_ceiling())
        );
    }
}

/// Whether the encoder GPU is known to encode AV1. False while unknown.
pub fn av1_encode_supported() -> bool {
    AV1_ENCODE.load(Ordering::Relaxed) == AV1_YES
}

/// `ceiling` (the codecs Nova implements) minus whatever this GPU cannot
/// encode. What /serverinfo puts in `ServerCodecModeSupport`.
pub fn advertised_codec_modes(ceiling: u32) -> u32 {
    codec_modes_for(ceiling, av1_encode_supported())
}

fn codec_modes_for(ceiling: u32, av1: bool) -> u32 {
    if av1 { ceiling } else { ceiling & !SCM_AV1_MAIN8 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub fn as_str(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1  => "av1",
        }
    }

    /// GameStream ServerCodecModeSupport bitmask contribution.
    /// H264=bit0, HEVC=bit1, AV1=bit8 (matches Sunshine's bitmask).
    #[allow(dead_code)]
    pub fn mode_bit(self) -> u32 {
        match self {
            Codec::H264 => 1,
            Codec::Hevc => 2,
            Codec::Av1  => 256,
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "hevc" | "h265" => Codec::Hevc,
            "av1"           => Codec::Av1,
            _               => Codec::H264,
        }
    }

    /// Derive codec from the `/launch` `videoFormat` bitmask that Limelight
    /// computes from (client `supportedVideoFormats` ∩ server
    /// `ServerCodecModeSupport`).
    ///
    /// Bit layout (moonlight-common-c Limelight.h):
    ///   0x0001 = H264, 0x0002 = HEVC Main, 0x0102 = HEVC Main10,
    ///   0x1000 = AV1 Main8, 0x1100 = AV1 Main10.
    pub fn from_video_format(vf: u32) -> Self {
        if vf & 0x1000 != 0 { Codec::Av1 }
        else if vf & 0x0002 != 0 { Codec::Hevc }
        else { Codec::H264 }
    }
}

pub struct EncoderConfig {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub codec: Codec,
    pub is_hdr: bool,
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_offers_hdr10_only_for_an_hdr_capture_on_an_hdr_encoder() {
        use super::*;
        let saved = (CODEC_MODE_CEILING.load(Ordering::Relaxed), hdr_encode_supported(), HDR_CAPTURE.load(Ordering::Relaxed));
        set_codec_mode_ceiling(0x0301); // a Main10 bit passed in is not kept
        set_hdr_encode_supported(true);
        set_hdr_capture(false);
        assert_eq!(codec_mode_ceiling(), 0x0101, "an SDR desktop never advertises HDR");
        set_hdr_capture(true);
        assert_eq!(codec_mode_ceiling(), 0x0301);
        set_hdr_encode_supported(false);
        assert_eq!(codec_mode_ceiling(), 0x0101, "an encoder without HDR never advertises it");
        set_hdr_encode_supported(true);
        set_codec_mode_ceiling(0x0001);
        assert_eq!(codec_mode_ceiling(), 0x0001, "HDR10 needs HEVC");
        CODEC_MODE_CEILING.store(saved.0, Ordering::Relaxed);
        set_hdr_encode_supported(saved.1);
        HDR_CAPTURE.store(saved.2, Ordering::Relaxed);
    }

    use super::*;

    #[test]
    fn av1_is_withheld_from_the_codec_mask_without_an_av1_encoder() {
        // 0x1301 = H.264 | HEVC Main8 | HEVC Main10 | AV1 Main8.
        assert_eq!(codec_modes_for(0x1301, true), 0x1301);
        assert_eq!(codec_modes_for(0x1301, false), 0x0301, "H.264 + HEVC (incl. Main10/HDR) stay");
        assert_eq!(codec_modes_for(0x0301, true), 0x0301, "never ADDS a codec the ceiling lacks");
    }

    /// Locks the congestion-signal arithmetic. Every assertion lives in ONE
    /// test on purpose: `STREAM_BITRATE_KBPS`/`CONGESTION_BITRATE_KBPS` are
    /// process-global atomics, and `cargo test` runs test fns in parallel
    /// threads — split across two tests these would race each other.
    ///
    /// No FFI is touched here (no `reconfigure_bitrate`), so this runs without
    /// a GPU, an encoder session, or nova_shim.dll being loadable.
    #[test]
    fn congestion_signal_cuts_20_percent_and_collapses_bursts() {
        // No session (bitrate 0) ⇒ signalling must be a no-op. This is exactly
        // the state the Worker was stuck in before it published its bitrate,
        // which silently disabled dynamic QoS for the whole split deployment.
        set_stream_bitrate_kbps(0);
        let _ = take_congestion_bitrate(); // clear any leftover
        signal_congestion_reduction();
        assert_eq!(take_congestion_bitrate(), None, "no session ⇒ no reduction");

        // Active session: a loss report cuts to 80% of the current target.
        set_stream_bitrate_kbps(90_400);
        signal_congestion_reduction();
        // A burst of further reports must collapse into the SAME pending
        // reduction rather than stacking down toward the floor.
        signal_congestion_reduction();
        signal_congestion_reduction();
        assert_eq!(take_congestion_bitrate(), Some(72_320));

        // Claiming clears the signal — the ramp-back branch relies on this.
        assert_eq!(take_congestion_bitrate(), None);

        // The cut is floored so congestion can never collapse the stream to
        // an unusable bitrate.
        set_stream_bitrate_kbps(1_100);
        signal_congestion_reduction();
        assert_eq!(take_congestion_bitrate(), Some(1_000));

        set_stream_bitrate_kbps(0); // leave the global clean for other tests
    }
}
