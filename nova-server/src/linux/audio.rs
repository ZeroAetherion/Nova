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
//! Not yet: `host_audio = false` (silencing the host's own speakers while it
//! streams), which needs a null sink made default for the session.

pub use crate::audio_tx::AudioTxState;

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

/// Opus packets for the Worker loop.
pub type PacketSender = UnboundedSender<Vec<u8>>;

/// Monitor capture for one session. Stops (and joins) on drop.
pub struct AudioCapture {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapture {
    pub fn start(packet_duration_ms: u32, out: PacketSender) -> Result<Self, String> {
        let packet_ms = packet_duration_ms.clamp(5, 60);
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("nova-pw-audio".into())
            .spawn(move || {
                if let Err(e) = run(packet_ms, out, quit_rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                println!("🎵 Audio: capturing the default output's monitor — Opus 48kHz stereo 128kbps, {packet_ms}ms packets");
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

fn run(
    packet_ms: u32,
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
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Game",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_NAME => "nova-audio-capture",
        // A latency near one packet keeps the capture from adding a buffer
        // of its own on top of the client's jitter buffer.
        *pw::keys::NODE_LATENCY => format!("{samples_per_packet}/{RATE}"),
    };
    let stream = pw::stream::StreamRc::new(core, "nova-audio", props).map_err(|e| format!("PipeWire stream: {e}"))?;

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

    let weak_loop = mainloop.downgrade();
    let _quit = quit.attach(mainloop.loop_(), move |()| {
        if let Some(l) = weak_loop.upgrade() {
            l.quit();
        }
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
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
}
