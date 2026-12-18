//! Linux twin of `mic.rs`, mounted as `crate::mic` (see `linux/mod.rs`).
//!
//! Phase 0 stubs. The Linux microphone becomes a virtual PipeWire *source*
//! node, which applications record from directly — so the VB-CABLE feedback
//! trap the Windows ghost-sink lists guard against has no Linux equivalent.

/// A session is live: open the virtual microphone. Phase 0: none exists.
pub fn session_started() {}

/// No session holds the microphone: release it. Phase 0: none exists.
pub fn session_ended() {}
