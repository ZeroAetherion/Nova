//! Linux twin of `priority.rs`, mounted as `crate::priority`.
//!
//! Phase 1: the scheduling class is left alone. The Linux equivalent of the
//! Windows HIGH class while streaming is a nice level (or `SCHED_RR` for the
//! send thread with `CAP_SYS_NICE`), decided once there is real capture and
//! encode work to protect.

/// Raise scheduling priority while a stream is live. Phase 1: no-op.
pub fn set_streaming(_live: bool) {}
