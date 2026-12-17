//! The Linux host.
//!
//! **Phase 1 (2026-12-17): the real Master runs on Linux, fed by a test
//! pattern.** Pairing, mDNS, RTSP, ENet control, RTP + FEC, QoS, Echo (RPC,
//! sealing, the WAN path layer) and UPnP are the same code as on Windows and
//! run in this process; the Worker is [`fake_worker`], which speaks the real
//! IPC over the real Unix sockets and encodes [`test_pattern`] — a hand-written
//! H.264 bitstream — instead of a captured desktop. Capture, hardware encode,
//! input injection, audio and the tray are the next phases.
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

mod fake_worker;
mod host;
mod test_pattern;

const USAGE: &str = "\
Usage:
  nova-server                     run the host (until Ctrl-C or SIGTERM)
  nova-server pin <PIN> [NAME]    answer a pairing request with the PIN the client shows
  nova-server browse [SECONDS]    list the Nova hosts advertised on this network
  nova-server --version";

/// The Linux binary's entry point. Returns the process exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => host::run(),
        ["--version" | "-V"] => {
            println!("nova-server {}", env!("CARGO_PKG_VERSION"));
            0
        }
        ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            0
        }
        ["pin", pin, name @ ..] => host::send_pin(pin, &name.join(" ")),
        ["browse"] => host::browse(5),
        ["browse", secs] => match secs.parse() {
            Ok(secs) => host::browse(secs),
            Err(_) => {
                eprintln!("{USAGE}");
                2
            }
        },
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}
