//! Linux twin of `audio.rs`, mounted as `crate::audio` (see `linux/mod.rs`).
//!
//! Only the Master's half exists so far: the RTP-audio send
//! (`audio_tx::AudioTxState`, shared with Windows). Capture becomes a
//! PipeWire monitor stream into the same Opus encoder, in the Worker thread.

pub use crate::audio_tx::AudioTxState;
