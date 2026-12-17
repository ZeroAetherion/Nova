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

/// Run the host until SIGINT or SIGTERM. Returns the exit code.
pub fn run() -> i32 {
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
            eprintln!("❌ A Nova host is already running for this user ({}).", dir.display());
            return 1;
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

    // Before the Master: the backend decides which codecs it offers.
    let backend = Arc::new(choose_backend().await);
    let handles = crate::start_master_network().await;

    let (pin_tx, pin_rx) = mpsc::unbounded_channel();
    tokio::spawn(serve_pins(pin_listener, pin_tx));
    tokio::spawn(adopt_workers(sockets, handles));
    let worker = tokio::spawn(worker::run(dir, pin_rx, backend));

    tokio::select! {
        signal = wait_for_signal() => println!("🛑 {signal} — stopping"),
        _ = worker => println!("🛑 The Worker stopped — stopping"),
    }
    0
}

/// Hardware mode needs a VA-API GPU that encodes H.264 and a ScreenCast
/// portal; anything less streams the test pattern, so a host always comes up.
/// `NOVA_CAPTURE=test-pattern` forces the pattern.
async fn choose_backend() -> Backend {
    let pattern = |why: String| {
        println!("🧪 Video: streaming the test pattern — {why}");
        crate::encoder::set_codec_mode_ceiling(0x0001);
        Backend::TestPattern
    };
    if std::env::var("NOVA_CAPTURE").is_ok_and(|v| v == "test-pattern") {
        return pattern("NOVA_CAPTURE=test-pattern".into());
    }
    let gpu = match tokio::task::spawn_blocking(super::vaapi::best_gpu).await {
        Ok(Ok(gpu)) => gpu,
        Ok(Err(e)) => return pattern(format!("no VA-API encoder ({e})")),
        Err(e) => return pattern(format!("the VA-API probe failed ({e})")),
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
    let bits = gpu.codec_mode_bits();
    crate::encoder::set_codec_mode_ceiling(bits);
    crate::encoder::set_av1_encode_supported(gpu.encodes(crate::encoder::Codec::Av1));
    println!(
        "🎥 Video: screen capture (ScreenCast portal v{}) → VA-API on {} — offering {:#06x}",
        portal.version,
        gpu.describe(),
        crate::encoder::codec_mode_ceiling(),
    );
    Backend::Vaapi { gpu, native }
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
/// library itself is missing or broken.
pub fn probe() -> i32 {
    let lib = match super::vaapi::library() {
        Ok(lib) => lib,
        Err(e) => {
            println!("❌ VA-API library: {e}");
            return 2;
        }
    };
    println!("✅ VA-API library: {} (ABI ok)", lib.path.display());
    let gpu = super::vaapi::best_gpu();
    match &gpu {
        Ok(g) => println!("✅ Encoder GPU: {} → ServerCodecModeSupport {:#06x}", g.describe(), g.codec_mode_bits()),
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
    if gpu.is_ok() && portal.is_ok() { 0 } else { 1 }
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
