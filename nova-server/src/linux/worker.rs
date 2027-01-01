//! The Linux Worker: speaks the real Master↔Worker protocol over the real
//! Unix-socket IPC, and streams either a captured desktop or a test pattern.
//!
//! **Hardware mode** (a GPU encoder and a ScreenCast portal were found at
//! start-up, see `host.rs`): each session opens a portal screen cast (no
//! dialog once a restore token is saved), streams its PipeWire node through
//! [`super::capture`], converts and encodes on the GPU with
//! [`super::nvenc`] (NVIDIA, through CUDA) or [`super::vaapi`] (AMD, Intel),
//! captures the session's audio with [`crate::audio`], and injects input
//! through uinput ([`crate::input`]).
//! Until the first captured frame arrives the session streams black, so a
//! client never times out waiting for a permission dialog.
//!
//! **Test-pattern mode** (no usable GPU or portal, or `NOVA_CAPTURE=test-pattern`):
//! the Phase 1 hand-written H.264 [`TestPattern`], unchanged — still what CI
//! runs end to end.
//!
//! The pacing and repair rules are the Windows Worker's, shared code:
//! [`crate::StaticRefine`] (duplicates refine a still picture, then drop to a
//! keep-alive), [`crate::StillKeyframe`] (Echo's still-screen keyframe),
//! [`crate::qos::QosController`] (congestion cuts and ramps). Repairs follow
//! the backend: NVENC walks Windows' ladder (RFI, a long-term reference,
//! then an IDR) inside the shim; VA-API uses the AMF/QSV rule — every repair
//! is an IDR, at most one per 250 ms — in [`crate::encoder::IdrGate`].
//!
//! **Frame indices.** A frame's index is the wire index the Master sends it
//! under, and NVENC repairs by index, so the NVENC path encodes every frame
//! with the index it will carry and sends every frame it encodes.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Interval, MissedTickBehavior};

use super::capture::{Capture, DmabufOffer, FrameData};
use super::nvenc;
use super::portal::ScreenCast;
use super::test_pattern::TestPattern;
use super::vaapi::{self, DmabufRef, Gpu, Rect};
use crate::encoder::{self, BitratePolicy, Codec, EncoderConfig, IdrDecision, IdrGate};
use crate::ipc::{self, ControlMsg, MediaMsg, WireCodec};
use crate::qos::QosController;
use crate::{frame_budget_bytes, StaticRefine, StillKeyframe, STILL_KEYFRAME_SESSION};

/// A PIN and device name from `nova-server pin`.
pub type PinEntry = (String, String);

/// What the Worker streams. Decided once, before the Master starts, because
/// it decides the codecs the Master offers.
pub enum Backend {
    TestPattern,
    Vaapi { gpu: Gpu, native: (u32, u32) },
    /// `codecs`: the ServerCodecModeSupport bits the GPU's NVENC probed.
    Nvenc { name: String, codecs: u32, native: (u32, u32) },
}

impl Backend {
    fn describe(&self) -> String {
        match self {
            Backend::TestPattern => "test pattern, H.264".into(),
            Backend::Vaapi { gpu, .. } => format!("screen capture → VA-API on {}", gpu.describe()),
            Backend::Nvenc { name, .. } => format!("screen capture → NVENC on {name}"),
        }
    }
}

/// What the test pattern claims as its "native" display. It can draw any
/// size, so it also reports `vdd_capable`: the Master may negotiate whatever
/// the client asks for.
const PATTERN_NATIVE: (u32, u32) = (1920, 1080);

/// How often the Worker prints its frame counters while streaming.
const STATS_EVERY: Duration = Duration::from_secs(10);

/// Run the Worker for the life of the process, reconnecting whenever the
/// Master drops it (as the Windows service respawns a Worker).
pub async fn run(
    dir: PathBuf,
    mut pins: mpsc::UnboundedReceiver<PinEntry>,
    mut tray: mpsc::UnboundedReceiver<crate::tray::TrayAction>,
    backend: Arc<Backend>,
) {
    loop {
        match serve(&dir, &mut pins, &mut tray, &backend).await {
            Ok(()) => {
                println!("🛑 Worker: the Master asked the Worker to stop");
                return;
            }
            Err(e) => {
                println!("⚠️  Worker: lost the Master ({e}) — reconnecting");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

fn frame_ticker(fps: u32) -> Interval {
    let mut t = tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(fps.max(1))));
    // A late tick is a late frame, not a reason to send a burst of them.
    t.set_missed_tick_behavior(MissedTickBehavior::Skip);
    t
}

fn wire_codec(c: Codec) -> WireCodec {
    match c {
        Codec::H264 => WireCodec::H264,
        Codec::Hevc => WireCodec::Hevc,
        Codec::Av1 => WireCodec::Av1,
    }
}

fn codec_of(c: WireCodec) -> Codec {
    match c {
        WireCodec::H264 => Codec::H264,
        WireCodec::Hevc => Codec::Hevc,
        WireCodec::Av1 => Codec::Av1,
    }
}

/// Counters behind the periodic `🎞 Worker:` line.
struct Counters {
    frames: u64,
    idrs: u64,
    bytes: u64,
    since: Instant,
    /// Encoded bytes this second, for the QoS probe.
    second_bytes: u64,
    second_since: Instant,
    /// Frames and bytes since the last `crate::stats` sample (the tray).
    stat_frames: u32,
    stat_bytes: u64,
    stat_since: Instant,
}

impl Counters {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            frames: 0,
            idrs: 0,
            bytes: 0,
            since: now,
            second_bytes: 0,
            second_since: now,
            stat_frames: 0,
            stat_bytes: 0,
            stat_since: now,
        }
    }

    fn count(&mut self, bytes: usize, idr: bool) {
        self.frames += 1;
        self.idrs += u64::from(idr);
        self.bytes += bytes as u64;
        self.second_bytes += bytes as u64;
        self.stat_frames += 1;
        self.stat_bytes += bytes as u64;
        let elapsed = self.stat_since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let target = encoder::get_stream_bitrate_kbps().max(0) as u32;
            crate::stats::sample(self.stat_frames, self.stat_bytes, elapsed.as_millis() as u64, target);
            (self.stat_frames, self.stat_bytes, self.stat_since) = (0, 0, Instant::now());
        }
    }

    fn maybe_log(&mut self, last_index: u32) {
        if self.since.elapsed() >= STATS_EVERY {
            println!(
                "🎞 Worker: {} frame(s) ({} IDR), {:.1} Kbps, last #{last_index}",
                self.frames,
                self.idrs,
                self.bytes as f64 * 8.0 / self.since.elapsed().as_secs_f64() / 1000.0,
            );
            (self.frames, self.idrs, self.bytes, self.since) = (0, 0, 0, Instant::now());
        }
    }
}

/// The test-pattern session (Phase 1, unchanged behaviour).
struct PatternStream {
    pattern: TestPattern,
}

/// Where a hardware session's pictures come from right now.
enum Source {
    /// The portal session is being opened (maybe waiting on its dialog).
    Starting(JoinHandle<Result<(ScreenCast, Capture), String>>),
    Live { _cast: ScreenCast, capture: Capture },
    /// Capture could not start, or stopped; the session streams black.
    Down,
}

/// The GPU encoder of a captured-desktop session.
enum HwEnc {
    /// VA-API: repairs are IDRs under `gate`; a bitrate change reopens the
    /// encoder (an IDR), so `policy` decides when.
    Vaapi { enc: vaapi::Encoder, gate: IdrGate, policy: BitratePolicy },
    /// NVENC: repairs and forced IDRs live in the shim; bitrate changes apply
    /// in place.
    Nvenc(nvenc::Encoder),
}

impl HwEnc {
    fn size(&self) -> (u32, u32) {
        match self {
            HwEnc::Vaapi { enc, .. } => (enc.width, enc.height),
            HwEnc::Nvenc(enc) => (enc.width, enc.height),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            HwEnc::Vaapi { .. } => "VA-API",
            HwEnc::Nvenc(_) => "NVENC",
        }
    }
}

/// `XB24` / `AB24` (and the 10-bit `XB30` / `AB30`): red in the low bits
/// (BGRx is `XR24` / `AR24` / `XR30` / `AR30`). For SHARED MEMORY only, whose
/// bytes the scaler reads as they lie; a DMA-BUF's order is the importer's
/// business (it converts by the label on the GPU).
fn rgb_byte_order_is_rgbx(drm_fourcc: u32) -> bool {
    matches!(drm_fourcc, 0x3432_4258 | 0x3432_4241 | 0x3033_4258 | 0x3033_4241)
}

/// A captured-desktop session.
struct HwStream {
    enc: HwEnc,
    config: EncoderConfig,
    source: Source,
    last_seq: u64,
    /// The encoder holds a picture (black or captured) to re-encode.
    have_picture: bool,
    refine: StaticRefine,
    still: StillKeyframe,
    first_idr_sent: bool,
    encode_errors: u32,
    _audio: Option<crate::audio::AudioCapture>,
}

enum Session {
    Pattern(PatternStream),
    Hw(Box<HwStream>),
}

struct Stream {
    session: Session,
    fps: u32,
    width: u32,
    height: u32,
    codec: Codec,
    next_index: u32,
    paused: bool,
    counters: Counters,
}

impl Stream {
    fn configured(&self) -> ControlMsg {
        let c = match &self.session {
            // What the encoder was actually opened with.
            Session::Hw(hw) => ipc::WorkerConfigured {
                width: hw.config.width as u32,
                height: hw.config.height as u32,
                fps: hw.config.fps as u32,
                codec: wire_codec(hw.config.codec),
                is_hdr: hw.config.is_hdr,
            },
            Session::Pattern(_) => ipc::WorkerConfigured {
                width: self.width,
                height: self.height,
                fps: self.fps,
                codec: wire_codec(self.codec),
                is_hdr: false,
            },
        };
        ControlMsg::WorkerConfigured(c)
    }

    fn request_idr(&mut self) {
        match &mut self.session {
            Session::Pattern(p) => p.pattern.request_idr(),
            Session::Hw(_) => encoder::request_idr_global(),
        }
    }

    fn repair(&mut self, first: u32, last: u32, local: bool) {
        match &mut self.session {
            Session::Pattern(p) => p.pattern.request_idr(),
            Session::Hw(_) => encoder::queue_repair(u64::from(first), u64::from(last), local),
        }
    }
}

/// Open the portal session and its PipeWire stream (interactive: the share
/// dialog may be shown on the host when no restore token is saved).
/// `dmabuf = None` asks for shared memory only; `ten_bit` also offers the
/// 10-bit formats (an encoder that takes them).
async fn start_capture(dmabuf: Option<DmabufOffer>, ten_bit: bool) -> Result<(ScreenCast, Capture), String> {
    let cast = ScreenCast::start(true).await?;
    let remote = cast.open_pipewire_remote().await?;
    let node = cast.node_id;
    let capture = tokio::task::spawn_blocking(move || Capture::start(remote, node, dmabuf, ten_bit))
        .await
        .map_err(|e| e.to_string())??;
    Ok((cast, capture))
}

fn start_session(
    backend: &Backend,
    cs: &ipc::ConfigureStart,
    audio_tx: &mpsc::UnboundedSender<Vec<u8>>,
) -> Result<Stream, String> {
    let fps = cs.fps.clamp(1, 240);
    let start_index = cs.start_frame_index.max(1); // the client discards index 0
    let kind = if cs.echo_session { "Echo" } else { "GameStream" };
    match backend {
        Backend::TestPattern => {
            if cs.codec != WireCodec::H264 {
                println!("⚠️  Worker: the Master negotiated {:?}, but the test pattern is H.264 only — sending H.264", cs.codec);
            }
            let pattern = TestPattern::new(cs.width, cs.height, fps);
            let (width, height) = (pattern.width(), pattern.height());
            println!(
                "🎬 Worker: streaming a {width}x{height}@{fps} H.264 test pattern to \"{}\" ({kind} session, frames from #{start_index})",
                cs.device_name
            );
            Ok(Stream {
                session: Session::Pattern(PatternStream { pattern }),
                fps,
                width,
                height,
                codec: Codec::H264,
                next_index: start_index,
                paused: false,
                counters: Counters::new(),
            })
        }
        Backend::Vaapi { .. } | Backend::Nvenc { .. } => {
            let codec = codec_of(cs.codec);
            // 4:2:0 needs even dimensions.
            let (width, height) = (cs.width.max(2) & !1, cs.height.max(2) & !1);
            let kbps = cs.bitrate_kbps.max(500);
            let cfg = crate::config::NovaConfig::load();
            let enc = match backend {
                Backend::Nvenc { .. } => {
                    // Windows' per-session rules (apply_configure_start): the
                    // intra-refresh sweep for Echo only, long-term references
                    // off for Echo unless [echo] long_term_refs.
                    let tuning = nvenc::Tuning {
                        preset: cfg.stream.nvenc_preset(),
                        aq_mode: cfg.stream.nvenc_aq_mode(),
                        aq_strength: i32::from(cfg.stream.nvenc_aq_strength),
                    };
                    // HDR10 when the client confirmed it and it is offered at
                    // all (an HDR capture, HEVC): never up-converted SDR.
                    let hdr = cs.hdr_confirmed && codec == Codec::Hevc && crate::encoder::hdr_offered();
                    if cs.hdr_confirmed && !hdr {
                        println!("🎨 Worker: the client asked for HDR10, but this desktop's capture is SDR — encoding SDR");
                    }
                    nvenc::set_hdr_metadata(cfg.hdr.max_luminance_nits, cfg.hdr.max_cll_nits, cfg.hdr.max_fall_nits);
                    let mut enc = nvenc::Encoder::open_hdr(
                        codec,
                        width,
                        height,
                        fps,
                        kbps,
                        cs.echo_session && cfg.echo.intra_refresh,
                        !cs.echo_session || cfg.echo.long_term_refs,
                        tuning,
                        hdr,
                    )?;
                    // SDR white between SDR and HDR, both ways (an SDR window
                    // in an HDR session, an HDR desktop in an SDR one).
                    enc.set_sdr_white_nits(f32::from(cfg.hdr.sdr_white_nits.max(80)));
                    HwEnc::Nvenc(enc)
                }
                Backend::Vaapi { gpu, .. } => {
                    let enc = vaapi::Encoder::open(gpu, codec, width, height, fps, kbps).map_err(|e| {
                        format!("VA-API could not open {} {width}x{height}@{fps}: {e}", codec.as_str())
                    })?;
                    HwEnc::Vaapi { enc, gate: IdrGate::default(), policy: BitratePolicy::new(Instant::now()) }
                }
                Backend::TestPattern => unreachable!(),
            };
            encoder::reset_requests();
            encoder::set_stream_bitrate_kbps(kbps as i32);
            STILL_KEYFRAME_SESSION.store(cs.echo_session && cfg.echo.still_keyframe, Ordering::Relaxed);
            let audio = match crate::audio::AudioCapture::start(cs.audio_packet_duration_ms, cs.host_audio, audio_tx.clone()) {
                Ok(a) => Some(a),
                Err(e) => {
                    println!("⚠️  Audio: no capture this session: {e}");
                    None
                }
            };
            // What the encoder's GPU can import: LINEAR for VA-API; for
            // NVENC whatever EGL on the NVIDIA GPU reports (its tiled
            // layouts), none when EGL or the CUDA interop is missing.
            let (dmabuf, ten_bit) = match &enc {
                HwEnc::Vaapi { .. } => (Some(DmabufOffer::linear()), false),
                HwEnc::Nvenc(_) => (DmabufOffer::query(nvenc::dmabuf_modifiers, true), true),
            };
            let is_hdr = matches!(&enc, HwEnc::Nvenc(e) if e.hdr);
            println!(
                "🎬 Worker: streaming the desktop as {width}x{height}@{fps} {}{} at {kbps} Kbps ({}) to \"{}\" \
                 ({kind} session, frames from #{start_index})",
                codec.as_str(),
                if is_hdr { " HDR10" } else { "" },
                enc.name(),
                cs.device_name,
            );
            let now = Instant::now();
            Ok(Stream {
                session: Session::Hw(Box::new(HwStream {
                    enc,
                    config: EncoderConfig {
                        width: width as i32,
                        height: height as i32,
                        fps: fps as i32,
                        bitrate_kbps: kbps as i32,
                        codec,
                        is_hdr,
                    },
                    source: Source::Starting(tokio::spawn(start_capture(dmabuf, ten_bit))),
                    last_seq: 0,
                    have_picture: false,
                    refine: StaticRefine::new(),
                    still: StillKeyframe::new(now),
                    first_idr_sent: false,
                    encode_errors: 0,
                    _audio: audio,
                })),
                fps,
                width,
                height,
                codec,
                next_index: start_index,
                paused: false,
                counters: Counters::new(),
            })
        }
    }
}

/// One encoded frame for the Master.
struct Encoded {
    data: Vec<u8>,
    idr: bool,
    /// Repaired a loss without a keyframe (NVENC's RFI / long-term reference):
    /// wire frame type 5, as on Windows.
    recovery: bool,
}

impl Encoded {
    fn frame_type(&self) -> u8 {
        if self.idr {
            2
        } else if self.recovery {
            5
        } else {
            1
        }
    }
}

impl HwStream {
    /// Move the capture along: adopt a finished start, notice a stopped stream.
    async fn poll_source(&mut self) {
        if let Source::Starting(h) = &mut self.source {
            if !h.is_finished() {
                return;
            }
            self.source = match h.await {
                Ok(Ok((cast, capture))) => {
                    println!("✅ Worker: screen capture is live (portal node {})", cast.node_id);
                    Source::Live { _cast: cast, capture }
                }
                Ok(Err(e)) => {
                    println!("❌ Worker: screen capture did not start: {e} — streaming black");
                    Source::Down
                }
                Err(e) => {
                    println!("❌ Worker: screen capture task failed: {e} — streaming black");
                    Source::Down
                }
            };
            return;
        }
        if let Source::Live { capture, .. } = &self.source {
            if let Some(why) = capture.failure() {
                println!("❌ Worker: screen capture stopped: {why} — streaming black");
                self.source = Source::Down;
            }
        }
    }

    /// Upload the newest captured frame if there is one. True = new content.
    fn upload_fresh(&mut self) -> bool {
        let Source::Live { capture, .. } = &self.source else { return false };
        let Some(frame) = capture.latest() else { return false };
        if frame.seq == self.last_seq {
            return false;
        }
        self.last_seq = frame.seq;
        // What the desktop delivers decides whether HDR10 is offered to the
        // next session.
        crate::encoder::set_hdr_capture(frame.hdr);
        let dst = Rect::fit((frame.width, frame.height), self.enc.size());
        let result = match (&mut self.enc, &frame.data) {
            (HwEnc::Vaapi { enc, .. }, FrameData::Dmabuf { modifier, planes }) => enc.upload_dmabuf(
                &DmabufRef { drm_fourcc: frame.fourcc, width: frame.width, height: frame.height, modifier: *modifier, planes },
                dst,
            ),
            (HwEnc::Vaapi { enc, .. }, FrameData::Shm { bytes, stride }) => {
                enc.upload_shm(bytes, *stride, frame.fourcc, frame.width, frame.height, dst)
            }
            (HwEnc::Nvenc(enc), FrameData::Shm { bytes, stride }) => enc.upload_pixels(
                bytes,
                *stride,
                frame.width,
                frame.height,
                rgb_byte_order_is_rgbx(frame.fourcc),
                nvenc::Pixels::of(frame.fourcc, frame.hdr),
                (dst.x, dst.y, dst.width, dst.height),
            ),
            (HwEnc::Nvenc(enc), FrameData::Dmabuf { modifier, planes }) => {
                let frame_ref = DmabufRef {
                    drm_fourcc: frame.fourcc,
                    width: frame.width,
                    height: frame.height,
                    modifier: *modifier,
                    planes,
                };
                match enc.upload_dmabuf(
                    &frame_ref,
                    frame.hdr,
                    (dst.x, dst.y, dst.width, dst.height),
                ) {
                    Ok(()) => Ok(()),
                    Err(nvenc::DmabufError::Unimportable) => {
                        // Not this GPU's memory, or a layout it advertised and
                        // refused: stop offering it (shared memory at worst).
                        println!(
                            "⚠️  Worker: NVENC cannot import the compositor's buffers (modifier 0x{modifier:016x}) — renegotiating capture"
                        );
                        capture.drop_modifier(*modifier);
                        Err("an unimportable DMA-BUF".into())
                    }
                    Err(nvenc::DmabufError::Failed) => Err("the zero-copy import failed (logged)".into()),
                }
            }
        };
        match result {
            Ok(()) => {
                self.have_picture = true;
                true
            }
            Err(e) => {
                self.encode_errors += 1;
                if self.encode_errors == 1 || self.encode_errors % 300 == 0 {
                    println!("⚠️  Worker: could not upload a captured frame ({e}) — {} so far", self.encode_errors);
                }
                false
            }
        }
    }

    /// Give the encoder a black picture to stream while capture is not live.
    fn upload_black(&mut self) {
        const W: u32 = 16;
        let black = vec![0u8; (W * W * 4) as usize];
        let (width, height) = self.enc.size();
        let result = match &mut self.enc {
            // 'XR24'
            HwEnc::Vaapi { enc, .. } => {
                enc.upload_shm(&black, W * 4, 0x3432_5258, W, W, Rect { x: 0, y: 0, width, height })
            }
            HwEnc::Nvenc(enc) => enc.upload_rgb(&black, W * 4, W, W, false, (0, 0, width, height)),
        };
        match result {
            Ok(()) => self.have_picture = true,
            Err(e) => {
                self.encode_errors += 1;
                if self.encode_errors == 1 {
                    println!("❌ Worker: {} refused even a black frame: {e}", self.enc.name());
                }
            }
        }
    }

    /// The frame for this tick, if one is due. `frame_index` is the wire
    /// index the frame will carry if one is returned.
    fn tick(&mut self, now: Instant, qos: &mut QosController, frame_index: u32) -> Option<Encoded> {
        qos.tick(self.config.bitrate_kbps.max(0) as u32, self.config.fps.max(1) as u32);

        let fresh = self.upload_fresh();
        if fresh {
            self.refine.restart();
            self.still.content_changed(now);
        } else if !self.have_picture && !matches!(self.source, Source::Live { .. }) {
            self.upload_black();
        }
        if !self.have_picture {
            return None;
        }
        let still_due = STILL_KEYFRAME_SESSION.load(Ordering::Relaxed) && self.still.take_due(now);
        if still_due {
            println!(
                "🧊 Echo: picture still for {} s — keyframe to reset any silent client-side reference drift",
                StillKeyframe::STILL_FOR.as_secs()
            );
            encoder::request_idr_global();
        }
        let duplicate = !fresh;
        if duplicate
            && self.first_idr_sent
            && !still_due
            && !self.refine.is_due(now, encoder::encode_request_pending())
        {
            return None;
        }

        let encoded = match &mut self.enc {
            HwEnc::Vaapi { enc, gate, policy } => {
                Self::encode_vaapi(enc, gate, policy, self.first_idr_sent, &mut self.encode_errors, now)?
            }
            HwEnc::Nvenc(enc) => {
                Self::encode_nvenc(enc, &mut self.config, self.first_idr_sent, &mut self.encode_errors, frame_index)?
            }
        };
        let budget = frame_budget_bytes(&self.config);
        if encoded.idr {
            self.still.idr_sent(now);
            self.refine.restart();
        } else if duplicate {
            if let Some(line) = self.refine.duplicate_encoded(encoded.data.len(), budget, now) {
                println!("{line}");
            }
        } else {
            self.still.real_frame_encoded(encoded.data.len(), budget);
        }
        if !self.first_idr_sent && !encoded.idr {
            // The client cannot start on a P-frame; ask again. NVENC still
            // sends it (its index is spent; the Master drops it and asks too).
            encoder::request_idr_global();
            if matches!(self.enc, HwEnc::Vaapi { .. }) {
                return None;
            }
        }
        self.first_idr_sent |= encoded.idr;
        Some(encoded)
    }

    /// VA-API: the IDR decision (forced, or a repair under the 250 ms gate)
    /// and the bitrate policy are made here.
    fn encode_vaapi(
        enc: &mut vaapi::Encoder,
        gate: &mut IdrGate,
        policy: &mut BitratePolicy,
        first_idr_sent: bool,
        encode_errors: &mut u32,
        now: Instant,
    ) -> Option<Encoded> {
        if let Some(kbps) = encoder::take_pending_bitrate() {
            policy.request(kbps);
        }
        let forced = encoder::take_force_idr() || !first_idr_sent;
        let decision = gate.decide(forced, encoder::repair_pending(), now);
        let mut want_idr = matches!(decision, IdrDecision::Yes { .. });
        if let Some(kbps) = policy.take_due(enc.bitrate_kbps, want_idr, now) {
            match enc.set_bitrate(kbps) {
                Ok(()) => want_idr = true, // a reopened encoder starts with an IDR
                Err(e) => println!("⚠️  Worker: VA-API bitrate change to {kbps} Kbps failed: {e}"),
            }
        }
        let (data, idr) = match enc.encode(want_idr) {
            Ok(Some(p)) => p,
            Ok(None) => return None,
            Err(e) => {
                *encode_errors += 1;
                if *encode_errors == 1 || *encode_errors % 300 == 0 {
                    println!("⚠️  Worker: VA-API encode failed ({e}) — {} so far", encode_errors);
                }
                return None;
            }
        };
        if idr {
            gate.idr_sent(now);
            encoder::clear_repair();
            if let IdrDecision::Yes { deferred } = decision {
                if deferred > 0 {
                    println!("🔑 VA-API: deferred repair keyframe sent after {deferred} frame(s)");
                }
            }
        }
        Some(Encoded { data, idr, recovery: false })
    }

    /// NVENC: forced IDRs and repairs were queued in the shim, which decides
    /// on this encode; a bitrate change applies in place, with no keyframe.
    fn encode_nvenc(
        enc: &mut nvenc::Encoder,
        config: &mut EncoderConfig,
        first_idr_sent: bool,
        encode_errors: &mut u32,
        frame_index: u32,
    ) -> Option<Encoded> {
        if let Some(kbps) = encoder::take_pending_bitrate() {
            if kbps != enc.bitrate_kbps {
                match enc.set_bitrate(kbps) {
                    Ok(()) => {
                        config.bitrate_kbps = kbps as i32;
                        encoder::set_stream_bitrate_kbps(kbps as i32);
                    }
                    Err(e) => println!("⚠️  Worker: NVENC bitrate change to {kbps} Kbps failed: {e}"),
                }
            }
        }
        if !first_idr_sent {
            nvenc::request_idr();
        }
        let out = match enc.encode(frame_index) {
            Ok(Some(out)) => out,
            Ok(None) => return None,
            Err(e) => {
                *encode_errors += 1;
                if *encode_errors == 1 || *encode_errors % 300 == 0 {
                    println!("⚠️  Worker: NVENC encode failed ({e}) — {} so far", encode_errors);
                }
                // This index is never sent, and the encoder may have kept the
                // picture as a reference: restart the chain on a keyframe.
                nvenc::request_idr();
                return None;
            }
        };
        // A repair that could not be done without a keyframe is the
        // congestion signal, as in Windows' Encoder::encode_frame.
        if nvenc::take_repair_idr_fallbacks() > 0 {
            encoder::signal_congestion_reduction();
        }
        Some(Encoded { data: out.data, idr: out.idr, recovery: out.recovery })
    }

    /// Once a second: what the link carried, for the QoS probe.
    fn second(&mut self, counters: &mut Counters, qos: &mut QosController) {
        let elapsed = counters.second_since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let output_kbps = (counters.second_bytes * 8 / (elapsed.as_millis() as u64).max(1)) as u32;
            let applied_kbps = encoder::get_stream_bitrate_kbps().max(0) as u32;
            qos.note_output(output_kbps, applied_kbps);
            counters.second_bytes = 0;
            counters.second_since = Instant::now();
        }
    }
}

async fn serve(
    dir: &std::path::Path,
    pins: &mut mpsc::UnboundedReceiver<PinEntry>,
    tray: &mut mpsc::UnboundedReceiver<crate::tray::TrayAction>,
    backend: &Arc<Backend>,
) -> io::Result<()> {
    let (control, mut media) = ipc::connect_to_master_in(dir).await?;
    let (mut rd, mut wr) = tokio::io::split(control);
    ipc::send_control(&mut wr, &ControlMsg::WorkerReady).await?;
    let caps = match &**backend {
        Backend::TestPattern => ControlMsg::WorkerCapabilities {
            vdd_capable: true,
            native_width: PATTERN_NATIVE.0,
            native_height: PATTERN_NATIVE.1,
            av1_encode: false,
        },
        // A real desktop has one size; the encoder scales it into whatever the
        // client negotiated, so there is no display to re-mode.
        Backend::Vaapi { gpu, native } => ControlMsg::WorkerCapabilities {
            vdd_capable: false,
            native_width: native.0,
            native_height: native.1,
            av1_encode: gpu.encodes(Codec::Av1),
        },
        Backend::Nvenc { codecs, native, .. } => ControlMsg::WorkerCapabilities {
            vdd_capable: false,
            native_width: native.0,
            native_height: native.1,
            av1_encode: codecs & encoder::SCM_AV1_MAIN8 != 0,
        },
    };
    ipc::send_control(&mut wr, &caps).await?;
    println!("✅ Worker: connected to the Master ({})", backend.describe());

    // `recv_control` is not cancel-safe (a partly read frame would be lost if
    // a `select!` dropped it), so it runs on its own task, as on Windows.
    let (in_tx, mut in_rx) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        loop {
            let msg = ipc::recv_control(&mut rd).await;
            let failed = msg.is_err();
            if in_tx.send(msg).is_err() || failed {
                return;
            }
        }
    });
    let (audio_tx, mut audio_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    // A game rumbling a virtual pad: relayed to the Master, which sends it to
    // Moonlight and Echo (the Windows Worker's sink). The pad threads must
    // never wait on the pipe, hence the channel.
    let (rumble_tx, mut rumble_rx) = mpsc::unbounded_channel::<crate::input::Rumble>();
    crate::input::set_rumble_sink(move |r| {
        let _ = rumble_tx.send(r);
    });

    let mut stream: Option<Stream> = None;
    // One per Worker connection, reset per session (the Windows Worker's model).
    let mut qos = QosController::new();
    let mut ticker = frame_ticker(1);
    let result = loop {
        tokio::select! {
            msg = in_rx.recv() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => break Err(e),
                    None => break Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                };
                match msg {
                    ControlMsg::ConfigureStart(cs) => {
                        stream = None; // the previous session's capture and audio stop first
                        qos.reset();
                        match start_session(backend, &cs, &audio_tx) {
                            Ok(s) => {
                                // The tray's state and menu.
                                if let ControlMsg::WorkerConfigured(c) = s.configured() {
                                    crate::stats::session_started(
                                        c.width,
                                        c.height,
                                        c.fps,
                                        codec_of(c.codec),
                                        c.is_hdr,
                                        cs.bitrate_kbps,
                                    );
                                }
                                ticker = frame_ticker(s.fps);
                                ipc::send_control(&mut wr, &s.configured()).await?;
                                stream = Some(s);
                            }
                            Err(e) => {
                                println!("❌ Worker: {e}");
                                ipc::send_control(&mut wr, &ControlMsg::WorkerError(e)).await?;
                            }
                        }
                    }
                    ControlMsg::RequestIdr => {
                        if let Some(s) = stream.as_mut() {
                            s.request_idr();
                        }
                    }
                    ControlMsg::InvalidateRefFrames { first, last, local } => {
                        if let Some(s) = stream.as_mut() {
                            s.repair(first, last, local);
                        }
                    }
                    ControlMsg::CongestionReduce => encoder::signal_congestion_reduction(),
                    ControlMsg::KeyframeStorm { active } => encoder::note_keyframe_storm(active),
                    ControlMsg::SetDisplayMode { width, height, refresh_hz, .. } => {
                        // Only the test pattern can re-mode (it reports
                        // `vdd_capable`; a captured desktop does not, so the
                        // Master refuses these before they get here).
                        if let Some(s) = stream.as_mut() {
                            if let Session::Pattern(_) = s.session {
                                let fps = if refresh_hz > 0 { refresh_hz.clamp(1, 240) } else { s.fps };
                                println!("🖥️  Worker: display mode → {width}x{height}@{fps}");
                                let pattern = TestPattern::new(width, height, fps);
                                (s.width, s.height, s.fps) = (pattern.width(), pattern.height(), fps);
                                s.session = Session::Pattern(PatternStream { pattern });
                                ticker = frame_ticker(fps);
                                ipc::send_control(&mut wr, &s.configured()).await?;
                            }
                        }
                    }
                    ControlMsg::PauseEncode { paused } => {
                        if let Some(s) = stream.as_mut() {
                            s.paused = paused;
                            if !paused {
                                s.request_idr();
                            }
                        }
                    }
                    ControlMsg::Deactivate { cancelled } => {
                        crate::stats::session_ended();
                        if stream.take().is_some() {
                            crate::input::release_all();
                            encoder::reset_requests();
                            encoder::set_stream_bitrate_kbps(0);
                            println!("⏹️  Worker: session {}", if cancelled { "ended" } else { "suspended" });
                        }
                    }
                    // A client asked to pair: the PIN dialog (the tray's), or
                    // the command to type when there is no desktop to show it.
                    ControlMsg::OpenPairDialog => crate::tray::open_pair_dialog(),
                    ControlMsg::InjectInput(bytes) => crate::input::handle_input_packet(&bytes),
                    // Echo's decoded-up-to watermark: NVENC's long-term
                    // reference repairs use it (VA-API has none; ignored there).
                    ControlMsg::LtrAck { frame_index } => encoder::notify_ltr_acked(u64::from(frame_index)),
                    ControlMsg::Stop => break Ok(()),
                    _ => {}
                }
            }
            Some(action) = tray.recv() => {
                use crate::tray::TrayAction;
                let msg = match action {
                    TrayAction::EndStream | TrayAction::ReleaseDisplay => ControlMsg::EndSession,
                    TrayAction::ClearPairedDevices => ControlMsg::ClearPaired,
                };
                ipc::send_control(&mut wr, &msg).await?;
            }
            Some(r) = rumble_rx.recv() => {
                ipc::send_control(&mut wr, &ControlMsg::Rumble { pad: r.pad, low: r.low, high: r.high }).await?;
            }
            Some((pin, device)) = pins.recv() => {
                println!("🔑 Worker: PIN entered for \"{device}\" — relaying to the Master");
                ipc::send_control(&mut wr, &ControlMsg::PinRelay { pin, device }).await?;
            }
            Some(data) = audio_rx.recv() => {
                if stream.as_ref().is_some_and(|s| !s.paused) {
                    ipc::send_media(&mut media, &MediaMsg::AudioFrame { data }).await?;
                }
            }
            _ = ticker.tick(), if stream.as_ref().is_some_and(|s| !s.paused) => {
                let Some(s) = stream.as_mut() else { continue };
                let encoded = match &mut s.session {
                    Session::Pattern(p) => {
                        let f = p.pattern.next_frame();
                        Some(Encoded { data: f.data, idr: f.idr, recovery: false })
                    }
                    Session::Hw(hw) => {
                        hw.poll_source().await;
                        // GPU calls block for milliseconds: tell the runtime,
                        // so the Master's tasks move to other threads meanwhile.
                        let index = s.next_index;
                        let out = tokio::task::block_in_place(|| hw.tick(Instant::now(), &mut qos, index));
                        hw.second(&mut s.counters, &mut qos);
                        out
                    }
                };
                let Some(frame) = encoded else { continue };
                s.counters.count(frame.data.len(), frame.idr);
                let frame_index = s.next_index;
                s.next_index = s.next_index.wrapping_add(1).max(1);
                let frame_type = frame.frame_type();
                ipc::send_media(&mut media, &MediaMsg::VideoFrame {
                    frame_index,
                    frame_type,
                    data: frame.data,
                })
                .await?;
                s.counters.maybe_log(frame_index);
            }
        }
    };
    reader.abort();
    crate::stats::session_ended();
    result
}
