//! Linux twin of `encoder.rs`, mounted as `crate::encoder` (see `linux/mod.rs`).
//!
//! The FFI-free half is shared verbatim (`encoder_state`). What the protocol
//! code calls — `request_idr_global`, `queue_repair`, `reconfigure_bitrate` —
//! records a request here; the Worker's encode loop (`linux/worker.rs`) reads
//! them before each frame and drives the VA-API encoder (`linux/vaapi.rs`),
//! exactly as the shim's encode thread drains its queues on Windows.
//!
//! Two backends, chosen once at start-up (`host::choose_backend`):
//!
//! - **VA-API** has no reference invalidation and no long-term references, so
//!   the repair ladder is the AMF/QSV one: every repair is an IDR, and repair
//!   IDRs are rate-limited by [`IdrGate`] (250 ms, the Master's storm gate rate).
//! - **NVENC** (`linux/nvenc.rs`) keeps Windows' ladder — RFI, then a
//!   long-term reference, then an IDR — so requests go straight to the shim's
//!   queue, which the encode drains, exactly as on Windows. [`rfi_enabled`]
//!   is true only for it, which is what makes the Master advertise
//!   reference-frame invalidation to Moonlight.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::linux::nvenc;
use std::time::{Duration, Instant};

pub use crate::encoder_state::*;

/// The NVENC backend is streaming (set once, before the Master starts).
static NVENC_BACKEND: AtomicBool = AtomicBool::new(false);

/// Choose where encode requests go for the life of the process. Called by
/// `host::choose_backend` before the Master starts, so the SDP the Master
/// builds later already knows whether RFI is on.
pub(crate) fn set_nvenc_backend(on: bool) {
    NVENC_BACKEND.store(on, Ordering::Relaxed);
}

fn nvenc_backend() -> bool {
    NVENC_BACKEND.load(Ordering::Relaxed)
}

/// Reference-frame invalidation: NVENC has it, VA-API (and the test pattern)
/// do not. Windows' twin is the constant `RFI_ENABLED`.
pub fn rfi_enabled() -> bool {
    nvenc_backend()
}

static FORCE_IDR: AtomicBool = AtomicBool::new(false);
static REPAIR_PENDING: AtomicBool = AtomicBool::new(false);
/// 0 = no change pending.
static PENDING_BITRATE_KBPS: AtomicU32 = AtomicU32::new(0);

/// Force the next encoded frame to be an IDR: session start, a client's
/// keyframe request (already storm-gated by the Master), a rebind. Never
/// delayed — some of these follow frames the client never received.
pub fn request_idr_global() {
    if nvenc_backend() {
        nvenc::request_idr();
    } else {
        FORCE_IDR.store(true, Ordering::Relaxed);
    }
}

/// A client-reported lost range. With no reference invalidation the repair is
/// an IDR, rate-limited by [`IdrGate`]; overlapping reports merge into one.
///
/// Under NVENC the range goes to the shim, which repairs it on the next
/// encode by RFI, then a long-term reference, then an IDR; `local` (the
/// client's own queue overflowed) keeps an IDR fallback from counting as
/// congestion, as on Windows.
pub fn queue_repair(first_frame: u64, last_frame: u64, local: bool) {
    if nvenc_backend() {
        nvenc::queue_repair(first_frame, last_frame, !local);
        return;
    }
    if !REPAIR_PENDING.swap(true, Ordering::Relaxed) {
        println!(
            "🩹 Repair: frames {first_frame}-{last_frame} lost{} → keyframe",
            if local { " (client queue overflow)" } else { "" }
        );
    }
}

/// Retarget the encoder's CBR rate (called by `qos::QosController`). Applied
/// by the encode loop under [`BitratePolicy`]; the latest value wins.
pub fn reconfigure_bitrate(bitrate_kbps: u32, _fps: u32) {
    PENDING_BITRATE_KBPS.store(bitrate_kbps.max(1), Ordering::Relaxed);
}

/// A forced IDR or a repair is waiting for the next encoded frame (Windows'
/// name): a still screen must encode a slot for it rather than wait for the
/// next keep-alive.
pub fn encode_request_pending() -> bool {
    if nvenc_backend() {
        return nvenc::request_pending();
    }
    FORCE_IDR.load(Ordering::Relaxed) || REPAIR_PENDING.load(Ordering::Relaxed)
}

/// Echo: the client has decoded everything up to `frame_index`, which lets an
/// NVENC long-term-reference repair use the newest confirmed frame. VA-API
/// has no long-term references.
pub fn notify_ltr_acked(frame_index: u64) {
    if nvenc_backend() {
        nvenc::ltr_acked(frame_index);
    }
}

pub(crate) fn take_force_idr() -> bool {
    FORCE_IDR.swap(false, Ordering::Relaxed)
}

pub(crate) fn repair_pending() -> bool {
    REPAIR_PENDING.load(Ordering::Relaxed)
}

/// Any IDR supersedes every lost range reported before it.
pub(crate) fn clear_repair() {
    REPAIR_PENDING.store(false, Ordering::Relaxed);
}

pub(crate) fn take_pending_bitrate() -> Option<u32> {
    match PENDING_BITRATE_KBPS.swap(0, Ordering::Relaxed) {
        0 => None,
        k => Some(k),
    }
}

/// Forget requests left over from a previous session.
pub(crate) fn reset_requests() {
    FORCE_IDR.store(false, Ordering::Relaxed);
    REPAIR_PENDING.store(false, Ordering::Relaxed);
    PENDING_BITRATE_KBPS.store(0, Ordering::Relaxed);
}

/// The HDR10 mastering-display / content-light values (`[hdr]` in nova.toml).
/// The VA-API path is 8-bit SDR, so nothing consumes them.
pub fn set_hdr_metadata(_max_luminance_nits: u16, _max_cll_nits: u16, _max_fall_nits: u16) {}

/// `[stream] allow_level6_dpb`. VA-API runs one reference; no DPB policy.
pub fn set_deep_dpb_authorized(_authorized: bool) {}

/// The minimum gap between a repair keyframe and the IDR before it — the
/// Master's storm gate allows 4 keyframes a second. Windows'
/// `kHwRepairIdrMinGapMs`.
pub const REPAIR_IDR_MIN_GAP: Duration = Duration::from_millis(250);

/// What the encode loop does with the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdrDecision {
    /// A P-frame.
    No,
    /// An IDR. `deferred` = frames a repair waited for the gate (0 = none).
    Yes { deferred: u32 },
}

/// Rate-limits REPAIR keyframes, the AMF/QSV rule of 2026-12-16: a repair
/// within [`REPAIR_IDR_MIN_GAP`] of the previous IDR is deferred, never
/// dropped; forced IDRs are never delayed; the session's first IDR does not
/// start the clock (the client's first repair usually follows it closely).
#[derive(Debug, Default)]
pub struct IdrGate {
    last_idr: Option<Instant>,
    first_sent: bool,
    deferred: u32,
}

impl IdrGate {
    pub fn decide(&mut self, forced: bool, repair: bool, now: Instant) -> IdrDecision {
        if forced {
            return IdrDecision::Yes { deferred: std::mem::take(&mut self.deferred) };
        }
        if !repair {
            return IdrDecision::No;
        }
        match self.last_idr {
            Some(t) if now.saturating_duration_since(t) < REPAIR_IDR_MIN_GAP => {
                if self.deferred == 0 {
                    println!("⏳ VA-API: repair keyframe deferred (an IDR went out {} ms ago)",
                        now.saturating_duration_since(t).as_millis());
                }
                self.deferred += 1;
                IdrDecision::No
            }
            _ => IdrDecision::Yes { deferred: std::mem::take(&mut self.deferred) },
        }
    }

    /// Record an IDR that went out (for any reason).
    pub fn idr_sent(&mut self, now: Instant) {
        if self.first_sent {
            self.last_idr = Some(now);
        }
        self.first_sent = true;
    }
}

/// When a QoS bitrate change reaches the encoder. FFmpeg's VA-API encoders
/// send rate-control parameters with each IDR's sequence header only, so a
/// change means reopening the codec, and the reopen IS an IDR. A cut applies
/// at once (the link is struggling, and the IDR the old rate would have sent
/// costs more). A raise waits: it rides the next IDR that is due anyway, or
/// goes alone once [`RAISE_HOLD`] has passed since the last reopen, so a QoS
/// ramp of 10 % every few seconds is not a keyframe every few seconds.
#[derive(Debug)]
pub struct BitratePolicy {
    pending: Option<u32>,
    last_reopen: Instant,
}

/// How long a raise may wait for a free IDR.
pub const RAISE_HOLD: Duration = Duration::from_secs(10);

impl BitratePolicy {
    pub fn new(now: Instant) -> Self {
        Self { pending: None, last_reopen: now }
    }

    pub fn request(&mut self, kbps: u32) {
        self.pending = Some(kbps);
    }

    /// The rate to reopen at before this frame, if any. `idr_due`: the frame
    /// is an IDR already, so a reopen costs nothing extra.
    pub fn take_due(&mut self, current_kbps: u32, idr_due: bool, now: Instant) -> Option<u32> {
        let kbps = self.pending?;
        if kbps == current_kbps {
            self.pending = None;
            return None;
        }
        let due = idr_due || kbps < current_kbps || now.saturating_duration_since(self.last_reopen) >= RAISE_HOLD;
        if due {
            self.pending = None;
            self.last_reopen = now;
            Some(kbps)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn forced_idrs_are_never_delayed() {
        let t = Instant::now();
        let mut g = IdrGate::default();
        g.idr_sent(t);
        g.idr_sent(ms(t, 10));
        assert_eq!(g.decide(true, false, ms(t, 20)), IdrDecision::Yes { deferred: 0 });
        assert_eq!(g.decide(false, false, ms(t, 20)), IdrDecision::No);
    }

    #[test]
    fn a_repair_inside_the_gap_is_deferred_then_sent() {
        let t = Instant::now();
        let mut g = IdrGate::default();
        g.idr_sent(t); // the session's first IDR: does not start the clock
        assert_eq!(g.decide(false, true, ms(t, 50)), IdrDecision::Yes { deferred: 0 });
        g.idr_sent(ms(t, 50));
        assert_eq!(g.decide(false, true, ms(t, 100)), IdrDecision::No);
        assert_eq!(g.decide(false, true, ms(t, 200)), IdrDecision::No);
        assert_eq!(g.decide(false, true, ms(t, 300)), IdrDecision::Yes { deferred: 2 });
    }

    #[test]
    fn a_forced_idr_carries_a_deferred_repair_with_it() {
        let t = Instant::now();
        let mut g = IdrGate::default();
        g.idr_sent(t);
        g.idr_sent(ms(t, 1));
        assert_eq!(g.decide(false, true, ms(t, 5)), IdrDecision::No);
        assert_eq!(g.decide(true, true, ms(t, 6)), IdrDecision::Yes { deferred: 1 });
    }

    #[test]
    fn the_request_atomics_merge_and_clear() {
        reset_requests();
        queue_repair(5, 7, false);
        queue_repair(8, 9, true);
        assert!(repair_pending());
        clear_repair();
        assert!(!repair_pending());
        request_idr_global();
        assert!(take_force_idr());
        assert!(!take_force_idr());
        reconfigure_bitrate(10_000, 60);
        reconfigure_bitrate(8_000, 60);
        assert_eq!(take_pending_bitrate(), Some(8_000), "the latest value wins");
        assert_eq!(take_pending_bitrate(), None);
    }

    #[test]
    fn cuts_apply_at_once_and_raises_wait_for_a_free_idr() {
        let t = Instant::now();
        let mut p = BitratePolicy::new(t);
        p.request(8_000);
        assert_eq!(p.take_due(10_000, false, ms(t, 100)), Some(8_000), "a cut");

        p.request(9_000);
        assert_eq!(p.take_due(8_000, false, ms(t, 200)), None, "a raise waits");
        assert_eq!(p.take_due(8_000, true, ms(t, 300)), Some(9_000), "…for an IDR due anyway");

        p.request(10_000);
        assert_eq!(p.take_due(9_000, false, ms(t, 5_000)), None);
        assert_eq!(p.take_due(9_000, false, ms(t, 300 + 10_000)), Some(10_000), "…or the hold");

        p.request(10_000);
        assert_eq!(p.take_due(10_000, false, ms(t, 20_000)), None, "no change, no reopen");
        assert_eq!(p.take_due(9_000, true, ms(t, 20_001)), None, "and nothing stays pending");
    }
}
