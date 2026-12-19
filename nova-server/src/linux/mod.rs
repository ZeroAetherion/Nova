//! The Linux host.
//!
//! **Phase 2 (2026-12-17): a real desktop host.** The Master is the same code
//! as on Windows (pairing, mDNS, RTSP, ENet control, RTP + FEC, QoS, Echo,
//! UPnP) and runs in this process beside the [`worker`], which in hardware
//! mode captures the screen through the ScreenCast portal and PipeWire
//! ([`portal`], [`capture`]), encodes on the GPU through the `dlopen`'d
//! `libnova_vaapi.so` ([`vaapi`]), captures the default output's monitor into
//! Opus (`crate::audio`), and injects keyboard and mouse through `/dev/uinput`
//! (`crate::input`, [`uinput`], [`keymap`]). With no usable GPU or portal it
//! streams [`test_pattern`] instead — a hand-written H.264 bitstream, and what
//! CI runs end to end. Gamepads, the tray and systemd are the next phases.
//!
//! **Phase 4:** NVIDIA GPUs encode through NVENC on CUDA ([`nvenc`]): the
//! shim's portable NVENC core is compiled into this binary by `build.rs`
//! (libstdc++ linked statically), and `libcuda.so.1` /
//! `libnvidia-encode.so.1` are `dlopen`'d, so the binary still starts on a
//! machine without the NVIDIA driver. Unlike VA-API it keeps reference-frame
//! invalidation (`crate::encoder::rfi_enabled`). Audio streams through a
//! ghost sink so the host's speakers go quiet (`crate::audio`).
//!
//! **Phase 5:** the host behaves like an installed app. It logs to
//! `nova.log` in its data folder (`crate::debug`, the non-blocking pipe design
//! of Windows'), shows a StatusNotifierItem tray icon (`crate::tray`), and can
//! start at sign-in through a `systemd --user` unit ([`service`]).
//!
//! **Phase 6:** controllers. Each pad the client plugs in becomes a virtual
//! Xbox 360 pad through uinput ([`gamepad`]), declared as the kernel's `xpad`
//! driver declares one, with rumble relayed back like ViGEm's and controller
//! mouse mode (`gamepad_mouse`) in front of it, as on Windows.
//!
//! ## How the platform split is laid out
//!
//! - **Shared types** that protocol code needs moved into small neutral
//!   modules — `encoder_state`, `input_types`, `tray_types` — and the Windows
//!   modules re-export them, so every `crate::encoder::X` / `crate::input::X` /
//!   `crate::tray::X` path is unchanged on Windows.
//! - **Platform modules the protocol code calls** have a Linux twin in this
//!   directory, mounted at the SAME crate path with `#[path]` in `lib.rs`:
//!   `encoder.rs`, `input.rs`, `audio.rs`, `tray.rs`, `wol.rs`, `mic.rs`. Each
//!   started as a stub and becomes the real backend (VA-API, uinput, PipeWire,
//!   a StatusNotifierItem, …) without a call site moving.
//!   They are deliberately NOT children of this module.
//! - **Mostly-neutral modules** with a little Windows in them are gated item by
//!   item in place (`app_launcher.rs`, `rtp.rs`, `ipc.rs`).
//! - **Windows-only modules** (capture, the VDD, the service, the shim FFI…)
//!   are simply not compiled here.
//!
//! The process model this is heading for is ONE process — Master tasks plus a
//! Worker task joined by `ipc`'s Unix sockets —
//! because none of the three Windows boundaries (WGC vs SYSTEM, the Winlogon
//! ACL, UIPI) exists on Linux. The only planned exception is a tiny
//! `CAP_SYS_ADMIN` helper for KMS capture that hands DMA-BUF descriptors over
//! `SCM_RIGHTS`, so the host itself never holds the privilege.

mod capture;
mod host;
pub(crate) mod gamepad;
pub(crate) mod keymap;
pub(crate) mod nvenc;
mod portal;
pub(crate) mod service;
mod test_pattern;
pub(crate) mod uinput;
mod vaapi;
mod worker;

const USAGE: &str = "\
Usage:
  nova-server                     run the host (until Ctrl-C or SIGTERM)
  nova-server pin <PIN> [NAME]    answer a pairing request with the PIN the client shows
  nova-server browse [SECONDS]    list the Nova hosts advertised on this network
  nova-server probe               report the GPU encoders and screen capture Nova would use
  nova-server log-path            print where the host's log file is (nova.log)
  nova-server running             exit 0 if a host already runs for this user, else 1
  nova-server service install     start Nova when you sign in (a systemd user unit), and now
  nova-server service uninstall   stop starting it at sign-in, and remove the unit
  nova-server service status      say whether the unit is installed, enabled and running
  nova-server service unit <EXE>  print that unit for the binary EXE (for packagers)
  nova-server --version

The host logs to nova.log in its data folder (~/.config/nova unless
$NOVA_DATA_DIR or $XDG_CONFIG_HOME say otherwise) and to the terminal.";

/// The Linux binary's entry point. Returns the process exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {
            let code = host::run();
            crate::debug::flush_log(std::time::Duration::from_secs(2));
            code
        }
        ["log-path"] => {
            println!("{}", crate::debug::log_path().display());
            0
        }
        ["running"] => {
            if host::is_running() {
                println!("Nova is running.");
                0
            } else {
                println!("Nova is not running.");
                1
            }
        }
        ["service", "unit", exe] => {
            // For packagers: the unit `service install` would write, for `exe`.
            print!("{}", service::unit_text(std::path::Path::new(exe)));
            0
        }
        ["service", action] => service::command(action),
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
        ["probe"] => host::probe(),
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
