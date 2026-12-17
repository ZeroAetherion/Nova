//! The Linux host.
//!
//! **Phase 0 (2026-12-16): the protocol core builds and tests on Linux; there
//! is no Linux backend yet.** Pairing, RTSP, ENet control, RTP + FEC, QoS,
//! Echo, UPnP and the Master↔Worker IPC compile here unchanged; capture,
//! encode, input injection, audio and the tray do not exist yet, so the binary
//! has nothing to host and says so.
//!
//! ## How the platform split is laid out
//!
//! - **Shared types** that protocol code needs moved into small neutral
//!   modules — `encoder_state`, `input_types`, `tray_types` — and the Windows
//!   modules re-export them, so every `crate::encoder::X` / `crate::input::X` /
//!   `crate::tray::X` path is unchanged on Windows.
//! - **Platform modules the protocol code calls** have a Linux twin in this
//!   directory, mounted at the SAME crate path with `#[path]` in `lib.rs`:
//!   `encoder.rs`, `input.rs`, `tray.rs`, `wol.rs`, `mic.rs`. Each starts as a
//!   stub and becomes the real backend (VA-API/NVENC, uinput, a
//!   StatusNotifierItem, sysfs, a PipeWire source) without a call site moving.
//!   They are deliberately NOT children of this module.
//! - **Mostly-neutral modules** with a little Windows in them are gated item by
//!   item in place (`app_launcher.rs`, `rtp.rs`, `ipc.rs`).
//! - **Windows-only modules** (capture, the VDD, the service, the shim FFI…)
//!   are simply not compiled here.
//!
//! The process model this is heading for is ONE process — Master tasks plus a
//! Worker thread joined by `tokio::io::duplex` (or `ipc`'s Unix sockets) —
//! because none of the three Windows boundaries (WGC vs SYSTEM, the Winlogon
//! ACL, UIPI) exists on Linux. The only planned exception is a tiny
//! `CAP_SYS_ADMIN` helper for KMS capture that hands DMA-BUF descriptors over
//! `SCM_RIGHTS`, so the host itself never holds the privilege.

/// The Linux binary's entry point. Returns the process exit code.
pub fn main() -> i32 {
    if std::env::args().skip(1).any(|a| a == "--version" || a == "-V") {
        println!("nova-server {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    eprintln!(
        "Nova {} for Linux is a Phase 0 build: the protocol core is here, but there is no \
         capture, encoder, input or audio backend yet, so there is nothing to host.",
        env!("CARGO_PKG_VERSION")
    );
    1
}
