//! Linux twin of `audio.rs`, mounted as `crate::audio` (see `linux/mod.rs`).
//!
//! The Master's half is shared with Windows (`audio_tx::AudioTxState`: RTP,
//! AES-CBC, UDP). The Worker's half is here: a PipeWire stream on the
//! default output's **monitor** (`stream.capture.sink = true`), converted by
//! PipeWire to 48 kHz stereo float, Opus-encoded exactly as on Windows
//! (LowDelay, 128 kbps, the negotiated packet duration) and handed to the
//! Worker loop as raw Opus packets for `MediaMsg::AudioFrame`.
//!
//! Following the default output is PipeWire's job: an autoconnected sink
//! capture moves with the default sink, so no routing watchdog is needed.
//!
//! **The ghost sink** (`host_audio = false`, "stream audio only to the
//! client", the default): Linux's twin of Windows' ghost sink. For the
//! session, Nova creates a null sink ("Nova — streaming to a client") on its
//! own PipeWire connection, makes it the default output through the session
//! manager's `default` metadata, and captures that sink's monitor, so the
//! host's speakers fall silent and every app that follows the default plays
//! into the stream. At the end the previous default is written back; the
//! sink itself dies with the connection (`object.linger = false`), so even a
//! crash cannot leave it behind. The previous default is also saved to disk,
//! and [`heal_default_output`] puts it back at the next host start if Nova
//! died mid-stream. With no session manager to ask (no `default` metadata),
//! the host keeps playing and the default output's monitor is captured.

pub use crate::audio_tx::AudioTxState;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::Duration;

use audiopus::coder::Encoder as OpusEncoder;
use audiopus::{Application, Bitrate, Channels, SampleRate};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::{Object, Pod, Value};
use tokio::sync::mpsc::UnboundedSender;

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;

/// The ghost sink's node name.
const GHOST_SINK: &str = "nova_ghost_sink";
/// Where the session manager keeps the user's chosen output (WirePlumber's
/// `default` metadata; pavucontrol and GNOME Settings write the same key).
const DEFAULT_SINK_KEY: &str = "default.configured.audio.sink";
/// The output that was the default before the stream, while a ghost sink is
/// in place: `heal_default_output` restores it after a crash.
const SAVED_DEFAULT_FILE: &str = "audio_default_before_stream";

/// Opus packets for the Worker loop.
pub type PacketSender = UnboundedSender<Vec<u8>>;

/// Monitor capture for one session. Stops (and joins) on drop.
pub struct AudioCapture {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapture {
    /// `host_audio = false` streams through a ghost sink (the host goes quiet);
    /// `true` captures the default output's monitor and the host keeps playing.
    pub fn start(packet_duration_ms: u32, host_audio: bool, out: PacketSender) -> Result<Self, String> {
        let packet_ms = packet_duration_ms.clamp(5, 60);
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("nova-pw-audio".into())
            .spawn(move || {
                if let Err(e) = run(packet_ms, host_audio, out, quit_rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        // A ghost sink costs up to three 2 s roundtrips before capture is ready.
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {
                println!("🎵 Audio: Opus 48kHz stereo 128kbps, {packet_ms}ms packets");
                Ok(AudioCapture { quit, thread: Some(thread) })
            }
            Ok(Err(e)) => Err(e),
            Err(_) => {
                let _ = quit.send(());
                Err("the PipeWire audio thread did not start".into())
            }
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct State {
    encoder: OpusEncoder,
    samples_per_packet: usize,
    pcm: Vec<f32>,
    out: PacketSender,
    opus: [u8; 1400],
}

impl State {
    /// Encode every whole packet buffered. False once the Worker is gone.
    fn drain(&mut self) -> bool {
        let n = self.samples_per_packet * CHANNELS;
        let mut start = 0;
        while self.pcm.len() - start >= n {
            match self.encoder.encode_float(&self.pcm[start..start + n], &mut self.opus) {
                Ok(len) => {
                    if self.out.send(self.opus[..len].to_vec()).is_err() {
                        return false;
                    }
                }
                Err(e) => println!("🎵 Opus encode error: {e:?}"),
            }
            start += n;
        }
        self.pcm.drain(..start);
        true
    }
}

/// Run the loop until the server has answered everything asked so far (or
/// two seconds pass). True = answered.
fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> bool {
    let Ok(pending) = core.sync(0) else { return false };
    let done = Rc::new(Cell::new(false));
    let _listener = core
        .add_listener_local()
        .done({
            let done = done.clone();
            let ml = mainloop.downgrade();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    done.set(true);
                    if let Some(l) = ml.upgrade() {
                        l.quit();
                    }
                }
            }
        })
        .register();
    let ml = mainloop.downgrade();
    let timer = mainloop.loop_().add_timer(move |_| {
        if let Some(l) = ml.upgrade() {
            l.quit();
        }
    });
    let _ = timer.update_timer(Some(Duration::from_secs(2)), None);
    mainloop.run();
    done.get()
}

/// The session manager's `default` metadata: where the default output is
/// chosen.
struct DefaultOutput {
    _registry: pw::registry::RegistryRc,
    metadata: pw::metadata::Metadata,
    _listener: pw::metadata::MetadataListener,
    /// The value of [`DEFAULT_SINK_KEY`] (JSON, `{"name":"…"}`), if set.
    configured: Rc<RefCell<Option<String>>>,
    /// The output the session manager actually routes to
    /// (`default.audio.sink`), which follows `configured` when it exists.
    #[cfg_attr(not(test), allow(dead_code))]
    effective: Rc<RefCell<Option<String>>>,
}

impl DefaultOutput {
    fn find(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Option<DefaultOutput> {
        let registry = core.get_registry_rc().ok()?;
        let found: Rc<RefCell<Option<pw::registry::GlobalObject<pw::properties::PropertiesBox>>>> = Rc::default();
        let _globals = registry
            .add_listener_local()
            .global({
                let found = found.clone();
                move |g| {
                    let named_default = g.props.and_then(|p| p.get("metadata.name")) == Some("default");
                    if g.type_ == pw::types::ObjectType::Metadata && named_default {
                        *found.borrow_mut() = Some(g.to_owned());
                    }
                }
            })
            .register();
        roundtrip(mainloop, core);
        let global = found.borrow_mut().take()?;
        let metadata: pw::metadata::Metadata = registry.bind(&global).ok()?;
        let configured: Rc<RefCell<Option<String>>> = Rc::default();
        let effective: Rc<RefCell<Option<String>>> = Rc::default();
        let listener = metadata
            .add_listener_local()
            .property({
                let configured = configured.clone();
                let effective = effective.clone();
                move |subject, key, _type, value| {
                    if subject == 0 && key == Some(DEFAULT_SINK_KEY) {
                        *configured.borrow_mut() = value.map(str::to_owned);
                    }
                    if subject == 0 && key == Some("default.audio.sink") {
                        *effective.borrow_mut() = value.map(str::to_owned);
                    }
                    0
                }
            })
            .register();
        roundtrip(mainloop, core);
        Some(DefaultOutput { _registry: registry, metadata, _listener: listener, configured, effective })
    }

    fn configured(&self) -> Option<String> {
        self.configured.borrow().clone()
    }

    /// Set (or, with `None`, clear) the configured default output.
    fn set(&self, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc, value: Option<&str>) {
        self.metadata.set_property(0, DEFAULT_SINK_KEY, value.map(|_| "Spa:String:JSON"), value);
        roundtrip(mainloop, core);
    }
}

fn is_ghost(configured: &str) -> bool {
    configured.contains(GHOST_SINK)
}

fn saved_default_path() -> std::path::PathBuf {
    crate::config::data_dir().join(SAVED_DEFAULT_FILE)
}

/// "-" in the file = there was no configured default (the session manager
/// chose one itself).
fn save_previous_default(previous: Option<&str>) {
    let _ = std::fs::write(saved_default_path(), previous.unwrap_or("-"));
}

fn take_saved_default() -> Option<Option<String>> {
    let path = saved_default_path();
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let text = text.trim();
    Some(if text == "-" || text.is_empty() { None } else { Some(text.to_owned()) })
}

/// At host start: if Nova died while its ghost sink was the default output,
/// put the user's output back (the sink itself vanished with Nova's
/// connection, but the session manager still names it as the choice).
pub fn heal_default_output() {
    let Some(saved) = take_saved_default() else { return };
    pw::init();
    let Ok(mainloop) = pw::main_loop::MainLoopRc::new(None) else { return };
    let Ok(context) = pw::context::ContextRc::new(&mainloop, None) else { return };
    let Ok(core) = context.connect_rc(None) else { return };
    let Some(default) = DefaultOutput::find(&mainloop, &core) else { return };
    if default.configured().as_deref().is_some_and(is_ghost) {
        default.set(&mainloop, &core, saved.as_deref());
        println!(
            "🔊 Audio: the last stream ended without restoring the default output — restored {}",
            saved.as_deref().unwrap_or("the session manager's own choice"),
        );
    }
}

/// The ghost sink for one session; the previous default is restored by
/// [`Ghost::restore`].
struct Ghost {
    _node: pw::node::Node,
    default: DefaultOutput,
    previous: Option<String>,
}

impl Ghost {
    fn install(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<Ghost, String> {
        let default = DefaultOutput::find(mainloop, core)
            .ok_or("no session manager answers for the default output (is WirePlumber running?)")?;
        let node: pw::node::Node = core
            .create_object(
                "adapter",
                &pw::properties::properties! {
                    *pw::keys::FACTORY_NAME => "support.null-audio-sink",
                    *pw::keys::NODE_NAME => GHOST_SINK,
                    *pw::keys::NODE_DESCRIPTION => "Nova — streaming to a client",
                    *pw::keys::MEDIA_CLASS => "Audio/Sink",
                    "audio.position" => "FL,FR",
                    *pw::keys::OBJECT_LINGER => "false",
                },
            )
            .map_err(|e| format!("could not create the ghost sink: {e}"))?;
        if !roundtrip(mainloop, core) {
            return Err("PipeWire did not answer while creating the ghost sink".into());
        }
        // A configured default that already names the ghost is a crash
        // leftover, not the user's choice.
        let previous = default.configured().filter(|c| !is_ghost(c));
        save_previous_default(previous.as_deref());
        default.set(mainloop, core, Some(&format!("{{\"name\":\"{GHOST_SINK}\"}}")));
        Ok(Ghost { _node: node, default, previous })
    }

    fn restore(self, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
        self.default.set(mainloop, core, self.previous.as_deref());
        let _ = std::fs::remove_file(saved_default_path());
        println!("🔊 Audio: the host's default output is back");
    }
}

fn run(
    packet_ms: u32,
    host_audio: bool,
    out: PacketSender,
    quit: pw::channel::Receiver<()>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let mut encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::LowDelay)
        .map_err(|e| format!("Opus encoder: {e:?}"))?;
    let _ = encoder.set_bitrate(Bitrate::BitsPerSecond(128_000));
    let samples_per_packet = (RATE * packet_ms / 1000) as usize;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire main loop: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("PipeWire context: {e}"))?;
    let core = context.connect_rc(None).map_err(|e| format!("PipeWire is not running ({e})"))?;

    let ghost = if host_audio {
        println!("🔊 Audio: capturing the default output — the host keeps playing too ([audio] host_audio)");
        None
    } else {
        match Ghost::install(&mainloop, &core) {
            Ok(g) => {
                println!("🔇 Audio: the host's speakers are muted for the stream — apps play into the Nova ghost sink");
                Some(g)
            }
            Err(e) => {
                println!("⚠️  Audio: no ghost sink ({e}) — capturing the default output; the host keeps playing");
                None
            }
        }
    };

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Game",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_NAME => "nova-audio-capture",
        // A latency near one packet keeps the capture from adding a buffer
        // of its own on top of the client's jitter buffer.
        *pw::keys::NODE_LATENCY => format!("{samples_per_packet}/{RATE}"),
    };
    if ghost.is_some() {
        // The ghost's monitor by name, not "whatever is default": the capture
        // must not wander if the user picks another output mid-stream.
        props.insert("target.object", GHOST_SINK);
    }
    let stream = pw::stream::StreamRc::new(core.clone(), "nova-audio", props).map_err(|e| format!("PipeWire stream: {e}"))?;

    let state = State {
        encoder,
        samples_per_packet,
        pcm: Vec::with_capacity(samples_per_packet * CHANNELS * 4),
        out,
        opus: [0; 1400],
    };
    let weak_loop = mainloop.downgrade();
    let _listener = stream
        .add_local_listener_with_user_data(state)
        .process(move |stream, st| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let offset = d.chunk().offset() as usize;
            let Some(bytes) = d.data() else { return };
            let end = (offset + size).min(bytes.len());
            for s in bytes[offset.min(end)..end].chunks_exact(4) {
                st.pcm.push(f32::from_le_bytes([s[0], s[1], s[2], s[3]]));
            }
            if !st.drain() {
                if let Some(l) = weak_loop.upgrade() {
                    l.quit();
                }
            }
        })
        .register()
        .map_err(|e| format!("PipeWire listener: {e}"))?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS as u32);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|e| format!("{e:?}"))?
        .0
        .into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or("bad audio format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| format!("PipeWire audio connect: {e}"))?;

    // Every roundtrip happened before this point, so `run` returns only on a
    // quit request or when the Worker's receiver is gone (drain()).
    let weak_loop = mainloop.downgrade();
    let _quit = quit.attach(mainloop.loop_(), move |()| {
        if let Some(l) = weak_loop.upgrade() {
            l.quit();
        }
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    if let Some(g) = ghost {
        g.restore(&mainloop, &core);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_packets_are_encoded_and_the_remainder_kept() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::LowDelay).unwrap();
        let mut st = State { encoder, samples_per_packet: 240, pcm: Vec::new(), out: tx, opus: [0; 1400] };
        st.pcm.extend(std::iter::repeat(0.25f32).take(240 * 2 * 2 + 10));
        assert!(st.drain());
        assert_eq!(st.pcm.len(), 10, "a partial packet waits for more samples");
        let mut packets = 0;
        while let Ok(p) = rx.try_recv() {
            assert!(!p.is_empty());
            packets += 1;
        }
        assert_eq!(packets, 2);
        drop(rx);
        st.pcm.extend(std::iter::repeat(0.0f32).take(480));
        assert!(!st.drain(), "a closed receiver stops the capture");
    }

    /// One PipeWire connection for the test's own reads and writes.
    struct Probe {
        mainloop: pw::main_loop::MainLoopRc,
        core: pw::core::CoreRc,
        _context: pw::context::ContextRc,
    }

    impl Probe {
        fn new() -> Probe {
            pw::init();
            let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
            let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
            let core = context.connect_rc(None).expect("no PipeWire daemon");
            Probe { mainloop, core, _context: context }
        }

        fn configured(&self) -> Option<String> {
            DefaultOutput::find(&self.mainloop, &self.core).expect("no `default` metadata (WirePlumber?)").configured()
        }

        /// What the session manager routes new playback to, once it has
        /// caught up (it reacts to `configured` asynchronously).
        fn effective_after_settling(&self, want: &str) -> Option<String> {
            let mut last = None;
            for _ in 0..20 {
                last = DefaultOutput::find(&self.mainloop, &self.core).unwrap().effective.borrow().clone();
                if last.as_deref().is_some_and(|v| v.contains(want)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            last
        }

        fn set_configured(&self, value: Option<&str>) {
            DefaultOutput::find(&self.mainloop, &self.core).unwrap().set(&self.mainloop, &self.core, value);
        }
    }

    /// Against a live PipeWire + WirePlumber (CI starts both): a session with
    /// `host_audio = false` makes the ghost sink the default output, captures
    /// it, and puts the user's output back at the end; a crash leftover is
    /// healed at the next start. Run with `NOVA_DATA_DIR` pointing somewhere
    /// disposable.
    #[test]
    #[ignore = "needs a running PipeWire daemon and session manager"]
    fn ghost_sink_live() {
        let probe = Probe::new();
        // The user's "speakers", for as long as this connection lives.
        let _speakers: pw::node::Node = probe
            .core
            .create_object(
                "adapter",
                &pw::properties::properties! {
                    *pw::keys::FACTORY_NAME => "support.null-audio-sink",
                    *pw::keys::NODE_NAME => "nova_test_speakers",
                    *pw::keys::MEDIA_CLASS => "Audio/Sink",
                    "audio.position" => "FL,FR",
                },
            )
            .unwrap();
        assert!(roundtrip(&probe.mainloop, &probe.core));
        let speakers = r#"{"name":"nova_test_speakers"}"#;
        probe.set_configured(Some(speakers));
        assert_eq!(probe.configured().as_deref(), Some(speakers));

        // A session: the ghost becomes the default and audio flows from it.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let capture = AudioCapture::start(10, false, tx).expect("capture starts");
        let during = probe.configured();
        println!("during the stream: {during:?}");
        assert!(during.as_deref().is_some_and(is_ghost), "the ghost sink is the default while streaming");
        let routed = probe.effective_after_settling(GHOST_SINK);
        println!("the session manager routes playback to: {routed:?}");
        assert!(routed.as_deref().is_some_and(is_ghost), "new playback goes to the ghost, not the speakers");
        assert!(saved_default_path().exists(), "the user's output is saved in case Nova dies");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut packets = 0;
        while std::time::Instant::now() < deadline && packets < 10 {
            while rx.try_recv().is_ok() {
                packets += 1;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("Opus packets from the ghost's monitor: {packets}");
        assert!(packets > 0, "the ghost sink's monitor is captured");

        // End of the session: the user's output is back.
        drop(capture);
        assert_eq!(probe.configured().as_deref(), Some(speakers));
        assert!(!saved_default_path().exists());
        let routed = probe.effective_after_settling("nova_test_speakers");
        assert!(routed.as_deref().is_some_and(|v| v.contains("nova_test_speakers")), "playback is back on the speakers: {routed:?}");

        // A host that died mid-stream: the ghost is still named, the file
        // says what to restore, and the next start puts it back.
        std::fs::write(saved_default_path(), speakers).unwrap();
        probe.set_configured(Some(r#"{"name":"nova_ghost_sink"}"#));
        heal_default_output();
        assert_eq!(probe.configured().as_deref(), Some(speakers));
        assert!(!saved_default_path().exists());

        // host_audio = true leaves the default alone.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let capture = AudioCapture::start(10, true, tx).expect("capture starts");
        assert_eq!(probe.configured().as_deref(), Some(speakers));
        drop(capture);
    }
}
