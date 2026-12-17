//! The Phase 1 Worker: speaks the real Master↔Worker protocol over the real
//! Unix-socket IPC, and streams [`TestPattern`] instead of a captured desktop.
//!
//! Everything the Master does is unchanged and real — negotiation, the
//! config hold, `RtpSender`, FEC, Echo sealing, IDR repair, PIN relay. Only
//! the far end of the IPC is a stand-in, so a session that works here proves
//! the Linux Master end to end and leaves capture + encode as the one missing
//! piece. It is replaced by the PipeWire/VA-API Worker, behind the same IPC.
//!
//! It plays the Windows Worker's three roles the Master relies on:
//! - **encoder** — `ConfigureStart` → frames at the negotiated size and rate,
//!   starting at the wire index the Master stamps; `RequestIdr` and
//!   `InvalidateRefFrames` → an IDR (VA-API has no reference invalidation
//!   either, so this is also what the real Linux encoder will do);
//! - **the tray's PIN dialog** — `OpenPairDialog` is answered by
//!   `nova-server pin <PIN>`, relayed here and sent on as `PinRelay`;
//! - **input** — `InjectInput` goes to `crate::input`, a no-op until uinput.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::time::{Interval, MissedTickBehavior};

use super::test_pattern::TestPattern;
use crate::ipc::{self, ControlMsg, MediaMsg, WireCodec};

/// A PIN and device name from `nova-server pin`.
pub type PinEntry = (String, String);

/// What the test pattern claims as its "native" display. It can draw any
/// size, so the Worker also reports `vdd_capable`: the Master may negotiate
/// whatever the client asks for.
const NATIVE: (u32, u32) = (1920, 1080);

/// How often the Worker prints its frame counters while streaming.
const STATS_EVERY: Duration = Duration::from_secs(10);

/// Run the Worker for the life of the process, reconnecting whenever the
/// Master drops it (as the Windows service respawns a Worker).
pub async fn run(dir: PathBuf, mut pins: mpsc::UnboundedReceiver<PinEntry>) {
    loop {
        match serve(&dir, &mut pins).await {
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

struct Stream {
    pattern: TestPattern,
    fps: u32,
    next_index: u32,
    paused: bool,
    frames: u64,
    idrs: u64,
    bytes: u64,
    since: Instant,
}

impl Stream {
    fn new(width: u32, height: u32, fps: u32, start_index: u32) -> Self {
        Self {
            pattern: TestPattern::new(width, height, fps),
            fps,
            // The client discards any frame before index 1 (moonlight-common-c
            // starts at 1), so 0 is never a valid first index.
            next_index: start_index.max(1),
            paused: false,
            frames: 0,
            idrs: 0,
            bytes: 0,
            since: Instant::now(),
        }
    }

    fn configured(&self) -> ControlMsg {
        ControlMsg::WorkerConfigured(ipc::WorkerConfigured {
            width: self.pattern.width(),
            height: self.pattern.height(),
            fps: self.fps,
            codec: WireCodec::H264,
            is_hdr: false,
        })
    }
}

fn frame_ticker(fps: u32) -> Interval {
    let mut t = tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(fps)));
    // A late tick is a late frame, not a reason to send a burst of them.
    t.set_missed_tick_behavior(MissedTickBehavior::Skip);
    t
}

async fn serve(dir: &std::path::Path, pins: &mut mpsc::UnboundedReceiver<PinEntry>) -> io::Result<()> {
    let (control, mut media) = ipc::connect_to_master_in(dir).await?;
    let (mut rd, mut wr) = tokio::io::split(control);
    ipc::send_control(&mut wr, &ControlMsg::WorkerReady).await?;
    ipc::send_control(
        &mut wr,
        &ControlMsg::WorkerCapabilities {
            vdd_capable: true,
            native_width: NATIVE.0,
            native_height: NATIVE.1,
            av1_encode: false,
        },
    )
    .await?;
    println!("✅ Worker: connected to the Master (test pattern, H.264)");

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

    let mut stream: Option<Stream> = None;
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
                        if cs.codec != WireCodec::H264 {
                            println!("⚠️  Worker: the Master negotiated {:?}, but the test pattern is \
                                H.264 only — sending H.264", cs.codec);
                        }
                        let fps = cs.fps.clamp(1, 240);
                        let s = Stream::new(cs.width, cs.height, fps, cs.start_frame_index);
                        println!(
                            "🎬 Worker: streaming a {}x{}@{fps} H.264 test pattern to \"{}\" \
                             ({} session, frames from #{})",
                            s.pattern.width(), s.pattern.height(), cs.device_name,
                            if cs.echo_session { "Echo" } else { "GameStream" }, s.next_index,
                        );
                        ticker = frame_ticker(fps);
                        ipc::send_control(&mut wr, &s.configured()).await?;
                        stream = Some(s);
                    }
                    ControlMsg::RequestIdr | ControlMsg::InvalidateRefFrames { .. } => {
                        if let Some(s) = stream.as_mut() {
                            s.pattern.request_idr();
                        }
                    }
                    ControlMsg::SetDisplayMode { width, height, refresh_hz, .. } => {
                        if let Some(s) = stream.as_mut() {
                            let fps = if refresh_hz > 0 { refresh_hz.clamp(1, 240) } else { s.fps };
                            println!("🖥️  Worker: display mode → {width}x{height}@{fps}");
                            *s = Stream::new(width, height, fps, s.next_index);
                            ticker = frame_ticker(fps);
                            ipc::send_control(&mut wr, &s.configured()).await?;
                        }
                    }
                    ControlMsg::PauseEncode { paused } => {
                        if let Some(s) = stream.as_mut() {
                            s.paused = paused;
                            if !paused {
                                s.pattern.request_idr();
                            }
                        }
                    }
                    ControlMsg::Deactivate { cancelled } => {
                        if stream.take().is_some() {
                            println!("⏹️  Worker: session {}", if cancelled { "ended" } else { "suspended" });
                        }
                    }
                    ControlMsg::OpenPairDialog => {
                        println!("🔑 A device wants to pair. Enter the PIN it shows with:");
                        println!("       nova-server pin <PIN> [device name]");
                    }
                    ControlMsg::InjectInput(bytes) => crate::input::handle_input_packet(&bytes),
                    ControlMsg::Stop => break Ok(()),
                    // Congestion, keyframe storms and LTR acks steer a real
                    // encoder's rate and references; the pattern has neither.
                    _ => {}
                }
            }
            Some((pin, device)) = pins.recv() => {
                println!("🔑 Worker: PIN entered for \"{device}\" — relaying to the Master");
                ipc::send_control(&mut wr, &ControlMsg::PinRelay { pin, device }).await?;
            }
            _ = ticker.tick(), if stream.as_ref().is_some_and(|s| !s.paused) => {
                let Some(s) = stream.as_mut() else { continue };
                let frame = s.pattern.next_frame();
                s.frames += 1;
                s.idrs += u64::from(frame.idr);
                s.bytes += frame.data.len() as u64;
                let frame_index = s.next_index;
                s.next_index = s.next_index.wrapping_add(1).max(1);
                ipc::send_media(&mut media, &MediaMsg::VideoFrame {
                    frame_index,
                    frame_type: if frame.idr { 2 } else { 1 },
                    data: frame.data,
                })
                .await?;
                if s.since.elapsed() >= STATS_EVERY {
                    println!(
                        "🎞 Worker: {} frame(s) ({} IDR), {:.1} Kbps, last #{frame_index}",
                        s.frames, s.idrs,
                        s.bytes as f64 * 8.0 / s.since.elapsed().as_secs_f64() / 1000.0,
                    );
                    (s.frames, s.idrs, s.bytes, s.since) = (0, 0, 0, Instant::now());
                }
            }
        }
    };
    reader.abort();
    result
}
