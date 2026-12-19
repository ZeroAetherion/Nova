//! The Linux host process: the real Master, in-process, with the Worker
//! (`worker.rs`) as a task beside it.
//!
//! One process, as `linux/mod.rs` explains, but the Master and the Worker
//! still talk over `ipc`'s Unix sockets rather than a shortcut: the Worker's
//! connection is accepted, uid-checked and handshaked exactly as a separate
//! Worker process's would be, so the IPC is proven by every session and a
//! later out-of-process Worker (or the `nova-kms` split) changes nothing here.
//!
//! Also here: the PIN socket behind `nova-server pin`, and `nova-server
//! browse`, which checks what the host advertises over mDNS.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use super::worker::{self, Backend, PinEntry};
use crate::ipc::{self, ControlMsg};

/// Beside `control.sock`/`media.sock`, so it inherits the directory's 0700
/// mode and ownership checks.
const PIN_SOCKET_NAME: &str = "pin.sock";

/// How long a connecting Worker has to say `WorkerReady`.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Run the host until SIGINT, SIGTERM or the tray's Quit. Returns the exit
/// code: 0, 1 when it could not start, or
/// [`super::service::EXIT_ALREADY_RUNNING`].
pub fn run() -> i32 {
    // Before the log opens: a second start must not write its banner into
    // the running host's log. (The socket lock in `serve` is the real guard.)
    if is_running() {
        eprintln!(
            "ℹ️  A Nova host is already running for this user — look for its icon by the clock. Its log: {}",
            crate::debug::log_path().display()
        );
        return super::service::EXIT_ALREADY_RUNNING;
    }
    // First: everything after this line also lands in nova.log.
    crate::debug::init_debug_logger();
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("❌ Could not start the async runtime: {e}");
            return 1;
        }
    };
    let code = rt.block_on(serve());
    // The RTSP, control and pairing listeners never return on their own;
    // don't wait for them.
    rt.shutdown_timeout(Duration::from_secs(1));
    // Close the router holes `spawn_upnp` opened (outside the runtime: it
    // builds its own, time-boxed). A missed release still expires with the lease.
    crate::upnp::release_port_mappings();
    code
}

async fn serve() -> i32 {
    println!("🚀 Nova {} for Linux", env!("CARGO_PKG_VERSION"));
    println!("📁 State: {}", crate::config::data_dir().display());

    let dir = ipc::socket_dir();
    let sockets = match ipc::create_master_sockets_in(&dir) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            eprintln!(
                "ℹ️  A Nova host is already running for this user ({}) — look for its icon by the \
                 clock, or run `nova-server service status`.",
                dir.display()
            );
            return super::service::EXIT_ALREADY_RUNNING;
        }
        Err(e) => {
            eprintln!("❌ Could not create the IPC sockets in {}: {e}", dir.display());
            return 1;
        }
    };
    // After the Master sockets: holding their lock is what makes removing a
    // leftover pin socket safe.
    let pin_listener = match bind_pin_socket(&dir) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("❌ Could not create the PIN socket in {}: {e}", dir.display());
            return 1;
        }
    };
    println!("🔌 IPC: {}", dir.display());

    // Under the single-host lock: a host that died mid-stream may have left
    // its ghost sink named as the default output.
    let _ = tokio::task::spawn_blocking(crate::audio::heal_default_output).await;

    // Before the Master: the backend decides which codecs it offers.
    let backend = Arc::new(choose_backend().await);
    let handles = crate::start_master_network().await;

    let (pin_tx, pin_rx) = mpsc::unbounded_channel();
    // The tray's pairing dialog answers through the same channel as
    // `nova-server pin`.
    crate::tray::set_pin_sender(pin_tx.clone());
    tokio::spawn(serve_pins(pin_listener, pin_tx));
    tokio::spawn(adopt_workers(sockets, handles));
    let (tray_tx, mut tray_rx) = mpsc::unbounded_channel();
    tokio::spawn(crate::tray::run(tray_tx));
    let (action_tx, action_rx) = mpsc::unbounded_channel();
    let worker = tokio::spawn(worker::run(dir, pin_rx, action_rx, backend));
    let quit = async move {
        while let Some(request) = tray_rx.recv().await {
            match request {
                crate::tray::Request::Quit => return,
                crate::tray::Request::Master(action) => {
                    let _ = action_tx.send(action);
                }
            }
        }
        // No tray (no session bus): never quits from here.
        std::future::pending::<()>().await
    };

    tokio::select! {
        signal = wait_for_signal() => println!("🛑 {signal} — stopping"),
        _ = worker => println!("🛑 The Worker stopped — stopping"),
        _ = quit => println!("🛑 Quit from the tray — stopping"),
    }
    0
}

/// A host answers on its PIN socket while it runs.
pub(super) fn is_running() -> bool {
    std::os::unix::net::UnixStream::connect(ipc::socket_dir().join(PIN_SOCKET_NAME)).is_ok()
}

/// Which GPU encoder `[stream] encoder` lets the host use. Windows' names are
/// accepted: "amf" and "qsv" mean VA-API here (AMD and Intel both go through
/// it), so one nova.toml works on both systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncoderPreference {
    Auto,
    Nvenc,
    Vaapi,
}

fn encoder_preference() -> EncoderPreference {
    let configured = crate::config::NovaConfig::load().stream.encoder.to_ascii_lowercase();
    match configured.trim() {
        "nvenc" | "nvidia" => EncoderPreference::Nvenc,
        "vaapi" | "va-api" | "amf" | "amd" | "qsv" | "intel" => EncoderPreference::Vaapi,
        "auto" | "" => EncoderPreference::Auto,
        other => {
            println!("⚠️  [stream] encoder = \"{other}\" is not known here — using \"auto\"");
            EncoderPreference::Auto
        }
    }
}

/// The encoder half of a hardware backend, before the portal is checked.
enum GpuEncoder {
    Nvenc { name: String, codecs: u32 },
    Vaapi(super::vaapi::Gpu),
}

/// NVENC's codec bits, by probing a throwaway session per codec. None when
/// NVENC cannot run here or cannot even encode H.264.
fn nvenc_encoder() -> Result<(String, u32), String> {
    use crate::encoder::Codec;
    if !super::nvenc::available() {
        return Err("no NVIDIA driver with CUDA and NVENC".into());
    }
    let name = super::nvenc::device_name();
    let mut codecs = 0;
    for (codec, bit) in [(Codec::H264, 0x0001), (Codec::Hevc, 0x0100), (Codec::Av1, crate::encoder::SCM_AV1_MAIN8)] {
        if super::nvenc::probe(codec) {
            codecs |= bit;
        }
    }
    if codecs & 0x0001 == 0 {
        return Err(format!("{name}: NVENC would not open an H.264 session"));
    }
    // 0x0200 here means "HEVC Main10 HDR10 opens": a capability, which the
    // ceiling only shows once the desktop's capture is HDR (encoder::hdr_offered).
    if codecs & 0x0100 != 0 && super::nvenc::probe_hdr(Codec::Hevc) {
        codecs |= 0x0200;
    }
    Ok((name, codecs))
}

/// The GPU encoder to use, by `[stream] encoder`: NVENC first under "auto"
/// (an NVIDIA card is the faster encoder and repairs losses without a
/// keyframe), then VA-API. A preference that cannot be met falls back to the
/// other, as Windows' does, and says why.
async fn choose_gpu_encoder() -> Result<GpuEncoder, String> {
    let pref = encoder_preference();
    let mut why_not = vec![];
    if pref != EncoderPreference::Vaapi {
        match tokio::task::spawn_blocking(nvenc_encoder).await {
            Ok(Ok((name, codecs))) => return Ok(GpuEncoder::Nvenc { name, codecs }),
            Ok(Err(e)) => why_not.push(format!("NVENC: {e}")),
            Err(e) => why_not.push(format!("NVENC: the probe failed ({e})")),
        }
        if pref == EncoderPreference::Nvenc {
            println!("⚠️  [stream] encoder = \"nvenc\", but {} — trying VA-API", why_not[0]);
        }
    }
    match tokio::task::spawn_blocking(super::vaapi::best_gpu).await {
        Ok(Ok(gpu)) => {
            if pref == EncoderPreference::Auto && !why_not.is_empty() {
                println!("ℹ️  {} — using VA-API", why_not[0]);
            }
            return Ok(GpuEncoder::Vaapi(gpu));
        }
        Ok(Err(e)) => why_not.push(format!("VA-API: {e}")),
        Err(e) => why_not.push(format!("VA-API: the probe failed ({e})")),
    }
    if pref == EncoderPreference::Vaapi {
        // An explicit VA-API preference still uses an NVIDIA card rather
        // than nothing.
        if let Ok(Ok((name, codecs))) = tokio::task::spawn_blocking(nvenc_encoder).await {
            println!("⚠️  [stream] encoder = VA-API, but {} — using NVENC", why_not.last().unwrap());
            return Ok(GpuEncoder::Nvenc { name, codecs });
        }
    }
    Err(why_not.join("; "))
}

/// Hardware mode needs a GPU encoder (NVENC or VA-API) that encodes H.264 and
/// a ScreenCast portal; anything less streams the test pattern, so a host
/// always comes up. `NOVA_CAPTURE=test-pattern` forces the pattern.
async fn choose_backend() -> Backend {
    let pattern = |why: String| {
        println!("🧪 Video: streaming the test pattern — {why}");
        crate::encoder::set_codec_mode_ceiling(0x0001);
        Backend::TestPattern
    };
    if std::env::var("NOVA_CAPTURE").is_ok_and(|v| v == "test-pattern") {
        return pattern("NOVA_CAPTURE=test-pattern".into());
    }
    let gpu = match choose_gpu_encoder().await {
        Ok(gpu) => gpu,
        Err(e) => return pattern(format!("no GPU encoder ({e})")),
    };
    let portal = match super::portal::probe().await {
        Ok(p) => p,
        Err(e) => return pattern(e),
    };
    // The first run asks for the screen-share grant here, on the host's own
    // screen, so a remote session later starts without a dialog.
    let native = match super::portal::has_saved_token() {
        true => None,
        false => {
            println!("🖥️  Nova needs permission to share this screen (asked once; it is remembered)");
            match super::portal::ScreenCast::start(true).await {
                Ok(cast) => {
                    let size = cast.size;
                    cast.close().await;
                    size
                }
                Err(e) => {
                    println!("⚠️  Portal: {e} — the dialog will be shown again when a client connects");
                    None
                }
            }
        }
    };
    let native = native
        .map(|(w, h)| (w.max(2) as u32, h.max(2) as u32))
        .unwrap_or((1920, 1080));
    let (bits, describe) = match &gpu {
        GpuEncoder::Nvenc { name, codecs } => (*codecs, format!("NVENC on {name}")),
        GpuEncoder::Vaapi(g) => (g.codec_mode_bits(), format!("VA-API on {}", g.describe())),
    };
    crate::encoder::set_hdr_encode_supported(bits & 0x0200 != 0);
    crate::encoder::set_codec_mode_ceiling(bits);
    crate::encoder::set_av1_encode_supported(bits & crate::encoder::SCM_AV1_MAIN8 != 0);
    // Before the Master starts: it decides whether the SDP offers RFI.
    crate::encoder::set_nvenc_backend(matches!(gpu, GpuEncoder::Nvenc { .. }));
    println!(
        "🎥 Video: screen capture (ScreenCast portal v{}) → {describe} — offering {:#06x}{}",
        portal.version,
        crate::encoder::codec_mode_ceiling(),
        if crate::encoder::rfi_enabled() { ", losses repaired by reference invalidation" } else { "" },
    );
    match gpu {
        GpuEncoder::Nvenc { name, codecs } => Backend::Nvenc { name, codecs, native },
        GpuEncoder::Vaapi(gpu) => Backend::Vaapi { gpu, native },
    }
}

async fn wait_for_signal() -> &'static str {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return "SIGINT";
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => "SIGINT",
        _ = term.recv() => "SIGTERM",
    }
}

/// The Master's half of the Windows `spawn_host_with_ipc` handshake: accept a
/// Worker on both sockets, require `WorkerReady` first, then hand the streams
/// to the long-lived supervisors. Loops for the next Worker.
async fn adopt_workers(sockets: ipc::MasterSockets, handles: crate::MasterHandles) {
    loop {
        let (mut control, media) = match ipc::accept_worker(&sockets).await {
            Ok(pair) => pair,
            // Nobody connected within the accept window — keep listening.
            Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
            Err(e) => {
                println!("⚠️  Master: a Worker connection was refused: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        match tokio::time::timeout(READY_TIMEOUT, ipc::recv_control(&mut control)).await {
            Ok(Ok(ControlMsg::WorkerReady)) => {
                println!("🔗 Master: Worker connected over the IPC sockets");
                handles.adopt_worker_pipes(control, media);
            }
            Ok(Ok(other)) => println!("⚠️  Master: a Worker's first message was {other:?}, not WorkerReady — dropped"),
            Ok(Err(e)) => println!("⚠️  Master: a Worker failed its handshake: {e}"),
            Err(_) => println!("⚠️  Master: a Worker never said WorkerReady — dropped"),
        }
    }
}

fn bind_pin_socket(dir: &Path) -> io::Result<UnixListener> {
    let path = dir.join(PIN_SOCKET_NAME);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    UnixListener::bind(&path)
}

async fn serve_pins(listener: UnixListener, tx: mpsc::UnboundedSender<PinEntry>) {
    loop {
        match ipc::accept_own_uid(&listener).await {
            Ok(stream) => {
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = answer_pin(stream, tx).await {
                        println!("⚠️  PIN socket: {e}");
                    }
                });
            }
            Err(e) => println!("⚠️  PIN socket: {e}"),
        }
    }
}

/// One request: `<PIN>\t<device name>\n`, answered `ok` or `error: …`.
async fn answer_pin(stream: tokio::net::UnixStream, tx: mpsc::UnboundedSender<PinEntry>) -> io::Result<()> {
    let (rd, mut wr) = stream.into_split();
    let mut line = String::new();
    BufReader::new(rd.take(512)).read_line(&mut line).await?;
    if line.is_empty() {
        // Connected and closed without a word: `nova-server running` (and
        // the launchers) asking whether a host is up. Nothing to answer.
        return Ok(());
    }
    let (pin, device) = line.trim_end_matches(['\r', '\n']).split_once('\t').unwrap_or((line.trim(), ""));
    let (pin, device) = (pin.trim(), device.trim());
    if !is_pin(pin) {
        return wr.write_all(b"error: a pairing PIN is four digits\n").await;
    }
    if tx.send((pin.to_string(), device.to_string())).is_err() {
        return wr.write_all(b"error: the Worker is not running\n").await;
    }
    wr.write_all(b"ok\n").await
}

fn is_pin(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// `nova-server pin <PIN> [device name]`: answer a pairing request on the
/// running host. Returns the exit code.
pub fn send_pin(pin: &str, device: &str) -> i32 {
    use std::io::{BufRead, Write};
    if !is_pin(pin) {
        eprintln!("❌ A pairing PIN is four digits, as the client shows it.");
        return 2;
    }
    let dir = ipc::socket_dir();
    // The PIN is a secret: only send it into a directory that is ours and
    // closed to everyone else, the same checks the host applied.
    if let Err(e) = ipc::prepare_socket_dir(&dir) {
        eprintln!("❌ {}: {e}", dir.display());
        return 1;
    }
    let path = dir.join(PIN_SOCKET_NAME);
    let mut stream = match std::os::unix::net::UnixStream::connect(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ No Nova host is running for this user ({}: {e}).", path.display());
            return 1;
        }
    };
    let device = device.replace(['\t', '\r', '\n'], " ");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reply = String::new();
    let sent = writeln!(stream, "{pin}\t{device}")
        .and_then(|()| std::io::BufReader::new(&stream).read_line(&mut reply).map(|_| ()));
    match (sent, reply.trim()) {
        (Ok(()), "ok") => {
            println!("🔑 PIN {pin} handed to Nova. The client should report that pairing succeeded.");
            0
        }
        (Ok(()), other) => {
            eprintln!("❌ Nova refused the PIN: {}", other.trim_start_matches("error: "));
            1
        }
        (Err(e), _) => {
            eprintln!("❌ Could not reach the host: {e}");
            1
        }
    }
}

/// `nova-server probe`: what `choose_backend` would find, without starting a
/// host or asking for screen-share permission. Exit 0 = hardware mode is
/// available, 1 = the host would stream the test pattern, 2 = the VA-API
/// library is missing or broken and there is no NVENC to use instead.
pub fn probe() -> i32 {
    // NVENC first: it needs no library of Nova's own, only NVIDIA's driver.
    let nvenc = nvenc_encoder();
    match &nvenc {
        Ok((name, codecs)) => {
            println!("✅ NVENC: {name} → ServerCodecModeSupport {:#06x}", codecs & !0x0200);
            if codecs & 0x0200 != 0 {
                println!("✅ NVENC HDR10: HEVC Main10 — offered while the desktop's capture is HDR (BT.2020 PQ)");
            }
            let mods = super::nvenc::dmabuf_modifiers(0x3432_5258);
            if mods.is_empty() {
                println!("➖ NVENC zero-copy: unavailable — capture is copied through shared memory");
            } else {
                println!("✅ NVENC zero-copy: DMA-BUF import, {} buffer layout(s) for XRGB8888", mods.len());
            }
        }
        Err(e) => println!("➖ NVENC: {e} (fine on an AMD or Intel GPU)"),
    }
    let lib = super::vaapi::library();
    match &lib {
        Ok(lib) => println!("✅ VA-API library: {} (ABI ok)", lib.path.display()),
        Err(e) if nvenc.is_ok() => println!("➖ VA-API library: {e} (not needed: NVENC encodes)"),
        Err(e) => {
            println!("❌ VA-API library: {e}");
            return 2;
        }
    }
    let gpu = match &lib {
        Ok(_) => super::vaapi::best_gpu(),
        Err(e) => Err(e.to_string()),
    };
    match &gpu {
        Ok(g) => println!("✅ Encoder GPU: {} → ServerCodecModeSupport {:#06x}", g.describe(), g.codec_mode_bits()),
        Err(_) if nvenc.is_ok() => {}
        Err(e) => println!("❌ Encoder GPU: {e}"),
    }
    let portal = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt.block_on(super::portal::probe()),
        Err(e) => Err(e.to_string()),
    };
    match &portal {
        Ok(p) => println!(
            "✅ Screen capture: ScreenCast portal v{}{}",
            p.version,
            if super::portal::has_saved_token() { ", permission saved" } else { ", permission not granted yet" }
        ),
        Err(e) => println!("❌ Screen capture: {e}"),
    }
    match std::fs::OpenOptions::new().write(true).open("/dev/uinput") {
        Ok(_) => println!("✅ Input: /dev/uinput is writable"),
        Err(e) => println!("❌ Input: /dev/uinput: {e} (install packaging/linux/60-nova-uinput.rules)"),
    }
    if (gpu.is_ok() || nvenc.is_ok()) && portal.is_ok() { 0 } else { 1 }
}

/// `nova-server browse [SECONDS]`: list the Nova hosts advertised on this
/// network — both records, the GameStream one Moonlight browses for and
/// Echo's. Exits 0 once both have been seen, 1 if the time runs out first.
pub fn browse(seconds: u64) -> i32 {
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    const TYPES: [&str; 2] = ["_nvstream._tcp.local.", "_echo._tcp.local."];

    let daemon = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("❌ mDNS: {e}");
            return 1;
        }
    };
    let receivers: Vec<_> = match TYPES.iter().map(|t| daemon.browse(t)).collect() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("❌ mDNS browse: {e}");
            return 1;
        }
    };
    println!("🔎 Browsing for {seconds} s: {}", TYPES.join(", "));
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    let mut seen = [false; TYPES.len()];
    while std::time::Instant::now() < deadline && !seen.iter().all(|s| *s) {
        for (i, rx) in receivers.iter().enumerate() {
            while let Ok(event) = rx.recv_timeout(Duration::from_millis(50)) {
                if let ServiceEvent::ServiceResolved(info) = event {
                    let mut addrs: Vec<String> = info.get_addresses().iter().map(|a| a.to_string()).collect();
                    addrs.sort();
                    let txt: Vec<String> = info
                        .get_properties()
                        .iter()
                        .map(|p| format!("{}={}", p.key(), p.val_str()))
                        .collect();
                    println!(
                        "📡 {} at {}:{}  [{}]",
                        info.get_fullname(),
                        addrs.join(","),
                        info.get_port(),
                        txt.join(" ")
                    );
                    seen[i] = true;
                }
            }
        }
    }
    let _ = daemon.shutdown();
    if seen.iter().all(|s| *s) {
        0
    } else {
        for (t, s) in TYPES.iter().zip(seen) {
            if !s {
                eprintln!("❌ Nothing answered for {t}");
            }
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_exactly_four_digits() {
        assert!(is_pin("0042"));
        for bad in ["", "123", "12345", "12a4", " 1234"] {
            assert!(!is_pin(bad), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn the_pin_socket_relays_a_valid_pin_and_refuses_a_bad_one() {
        let dir = std::env::temp_dir().join(format!("nova-pin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        ipc::prepare_socket_dir(&dir).unwrap();
        let listener = bind_pin_socket(&dir).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(serve_pins(listener, tx));

        let ask = |line: &'static str| {
            let path = dir.join(PIN_SOCKET_NAME);
            async move {
                let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
                s.write_all(line.as_bytes()).await.unwrap();
                let mut reply = String::new();
                s.read_to_string(&mut reply).await.unwrap();
                reply
            }
        };
        assert_eq!(ask("1234\tLiving room\n").await, "ok\n");
        assert_eq!(rx.recv().await.unwrap(), ("1234".to_string(), "Living room".to_string()));
        assert!(ask("12x4\tPhone\n").await.starts_with("error:"));
        assert_eq!(ask("5678\n").await, "ok\n", "the device name is optional");
        assert_eq!(rx.recv().await.unwrap(), ("5678".to_string(), String::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
