//! The Master's audio network-send half: RTP-audio header, AES-128-CBC and
//! the UDP send. Platform-neutral (moved verbatim out of `audio.rs`, which
//! re-exports it), so the Linux Master can carry audio the same way the
//! Windows one does. Capture and Opus encode stay platform-specific.

use std::net::{SocketAddr, UdpSocket};

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};

/// AES-128-CBC with PKCS7 padding — GameStream audio encryption
/// (Sunshine crypto::cipher::cbc_t with padding=true).
fn aes_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let cipher = aes::Aes128::new(GenericArray::from_slice(key));
    let pad = 16 - (data.len() % 16); // PKCS7: 1..=16 bytes, always present
    let mut buf = data.to_vec();
    buf.extend(std::iter::repeat(pad as u8).take(pad));
    let mut prev = *iv;
    for chunk in buf.chunks_mut(16) {
        for i in 0..16 {
            chunk[i] ^= prev[i];
        }
        cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
        prev.copy_from_slice(chunk);
    }
    buf
}

// ── Network-send relay (Phase 3 — Master-side, reused by the monolithic
// path too) ──────────────────────────────────────────────────────────────
//
// Owns exactly what `send_pcm_loop` used to build in-process: the RTP-audio
// header, AES-128-CBC encryption, seq/timestamp continuity, and the actual
// UDP send — the network-facing half of the audio pipeline, as opposed to
// the WASAPI-capture/Opus-encode half above, which stays wherever the
// capture thread runs (the Worker, under the split architecture; still
// in-process for the monolithic `run()`). Relocating ONLY this half mirrors
// exactly how `rtp.rs`'s `RtpSender` already owns video's network-send
// independently of wherever encoding happens.
//
// A fresh instance's `target`/`seq`/`timestamp` all start at their "no
// session yet" defaults; `reconfigure` (called once per new session, before
// any frames arrive) resets them again so a reconnect never inherits a
// stale session's sequence numbers or a stale learned address — the same
// reasoning `RtpSender::reset()` follows for video's `frame_index`.
pub struct AudioTxState {
    socket: UdpSocket,
    target: Option<SocketAddr>,
    seq: u16,
    timestamp: u32,
    rikey: [u8; 16],
    rikeyid: u32,
    encrypt: bool,
    packet_duration_ms: u32,
}

impl AudioTxState {
    pub fn new(socket: UdpSocket) -> Self {
        Self {
            socket,
            target: None,
            seq: 0,
            timestamp: 0,
            rikey: [0; 16],
            rikeyid: 0,
            encrypt: false,
            packet_duration_ms: 5,
        }
    }

    /// Call once per new session (mirrors the old fused `send_pcm_loop`
    /// building a brand new `AudioTxState` per `audio_send_loop` call).
    pub fn reconfigure(&mut self, rikey: [u8; 16], rikeyid: u32, encrypt: bool, packet_duration_ms: u32) {
        self.rikey = rikey;
        self.rikeyid = rikeyid;
        self.encrypt = encrypt;
        self.packet_duration_ms = packet_duration_ms.max(1);
        self.seq = 0;
        self.timestamp = 0;
        self.target = None;
    }

    /// Drains any pending client pings, learning/refreshing the target
    /// address — mirrors `rtp::RtpSender::try_learn_target`. Called from
    /// `send_frame` itself (below) rather than on a separate timer: audio
    /// frames arrive every 5-20ms, far more often than any tick would fire,
    /// so piggybacking here is both simpler and more responsive.
    fn learn_target(&mut self) {
        let mut buf = [0u8; 64];
        while let Ok((_n, addr)) = self.socket.recv_from(&mut buf) {
            if self.target != Some(addr) {
                println!("🎵 Learned client audio address: {addr}");
                self.target = Some(addr);
            }
        }
    }

    /// Encrypts (if configured) and sends one Opus-encoded audio frame as an
    /// RTP audio packet — the exact wire format the old fused
    /// `send_pcm_loop` built in-process, just relocated here. A no-op until
    /// the target is learned (mirrors the old `if let Some(t) = tx_state.target`
    /// gate).
    pub fn send_frame(&mut self, opus_payload: &[u8]) {
        self.learn_target();
        let Some(target) = self.target else { return };

        // IV = 16 zero bytes, first 4 = BE(rikeyid + seq) — Sunshine
        // stream.cpp:1630 / moonlight-common-c AudioStream.c.
        let payload: Vec<u8> = if self.encrypt {
            let mut iv = [0u8; 16];
            iv[..4].copy_from_slice(&self.rikeyid.wrapping_add(self.seq as u32).to_be_bytes());
            aes_cbc_encrypt(&self.rikey, &iv, opus_payload)
        } else {
            opus_payload.to_vec()
        };

        let mut pkt = Vec::with_capacity(12 + payload.len());
        pkt.push(0x80); // V=2
        pkt.push(97);   // packetType: opus audio
        pkt.extend_from_slice(&self.seq.to_be_bytes());
        pkt.extend_from_slice(&self.timestamp.to_be_bytes());
        pkt.extend_from_slice(&[0u8; 4]); // ssrc
        pkt.extend_from_slice(&payload);
        let _ = self.socket.send_to(&pkt, target);

        self.seq = self.seq.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(self.packet_duration_ms);
    }
}
