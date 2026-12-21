//! VB-CABLE: the virtual audio cable Echo's microphone passthrough renders into.
//!
//! VB-CABLE is donationware by VB-Audio Software (www.vb-cable.com). Nova does
//! not ship it: it downloads VB-Audio's own driver pack from vb-audio.com,
//! checks the file against a pinned SHA-256 and VB-Audio's code signature, and
//! opens VB-Audio's own setup window, which the user clicks through. Without it
//! the Master has nowhere to play the remote microphone, so microphone
//! passthrough does not work; nothing else depends on it.
//!
//! Two callers: the installer (`nova-server --install-vbcable`, from nova.iss)
//! and the Worker, when the Master reports an Echo client's microphone is on
//! and the cable is missing (`ControlMsg::PromptInstallVbCable`).
//!
//! Installing VB-CABLE can make it the default playback and/or recording
//! device. That would silence the host (playback) and hand every app a
//! microphone that carries nothing (recording), so the defaults are saved
//! before setup and put back after it — only where the cable took them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// VB-Audio's driver pack, pinned. A new pack means a new hash here.
const PACK_URL: &str = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip";
const PACK_SHA256: &str = "BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90";
/// The subject VB-Audio signs its setup with.
const SETUP_SIGNER: &str = "BUREL VINCENT";
const SETUP_EXE: &str = "VBCABLE_Setup_x64.exe";
/// Where a user can get it by hand.
pub const HOME_PAGE: &str = "https://vb-audio.com/Cable/";

/// How `install` ended. The numbers are the `--install-vbcable` exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Installed = 0,
    AlreadyInstalled = 3,
    /// Setup ran but no "CABLE Input" appeared (cancelled, or needs a restart).
    NotDetected = 2,
    /// Download, checksum, unpack or signature check failed.
    DownloadFailed = 1,
    /// Setup could not be started.
    SetupFailed = 4,
}

fn note(log: Option<&Path>, line: &str) {
    println!("🎤 VB-CABLE: {line}");
    if let Some(path) = log {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// PowerShell single-quoted literal.
fn ps_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "''"))
}

/// Download, verify and run VB-Audio's setup. Blocks until setup closes.
pub fn install(log: Option<&Path>) -> Outcome {
    if crate::mic::cable_installed() {
        note(log, "already installed");
        return Outcome::AlreadyInstalled;
    }

    // A fresh, empty folder of our own for the download.
    let dir: PathBuf = std::env::temp_dir().join(format!("nova-vbcable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        note(log, &format!("cannot create {}: {e}", dir.display()));
        return Outcome::DownloadFailed;
    }
    let zip = dir.join("VBCABLE_Driver_Pack.zip");
    let pack = dir.join("pack");
    let setup = pack.join(SETUP_EXE);

    note(log, &format!("downloading {PACK_URL}"));
    let script = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; \
         [Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12; \
         try {{ Invoke-WebRequest -UseBasicParsing -Uri '{PACK_URL}' -OutFile {zip} }} catch {{ exit 10 }}; \
         if ((Get-FileHash -Algorithm SHA256 -LiteralPath {zip}).Hash -ne '{PACK_SHA256}') {{ exit 11 }}; \
         try {{ Expand-Archive -LiteralPath {zip} -DestinationPath {pack} -Force }} catch {{ exit 12 }}; \
         $s = Get-AuthenticodeSignature -LiteralPath {setup}; \
         if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch '{SETUP_SIGNER}') {{ exit 13 }}; \
         exit 0",
        zip = ps_quote(&zip),
        pack = ps_quote(&pack),
        setup = ps_quote(&setup),
    );
    let code = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code());
    let why = match code {
        Some(0) => None,
        Some(10) => Some("the download failed (is the PC online?)"),
        Some(11) => Some("the download does not match the expected checksum"),
        Some(12) => Some("the download could not be unpacked"),
        Some(13) => Some("the setup program is not signed by VB-Audio"),
        _ => Some("PowerShell could not run the download"),
    };
    if let Some(why) = why {
        note(log, why);
        let _ = std::fs::remove_dir_all(&dir);
        return Outcome::DownloadFailed;
    }

    // Keep the cable from taking the host's speakers or microphone.
    let saved = dir.join("defaults.txt");
    let saved_s = saved.display().to_string();
    let log_s = log.map(|p| p.display().to_string()).unwrap_or_default();
    crate::audio::save_defaults_for_installer(&saved_s, &log_s);

    note(log, "running VB-Audio's setup (click \"Install Driver\")");
    let ran = std::process::Command::new(&setup).current_dir(&pack).status();
    crate::audio::restore_defaults_for_installer(&saved_s, &log_s);
    if let Err(e) = ran {
        note(log, &format!("setup could not start: {e}"));
        let _ = std::fs::remove_dir_all(&dir);
        return Outcome::SetupFailed;
    }

    // The endpoints appear a moment after the driver loads.
    let deadline = Instant::now() + Duration::from_secs(20);
    let found = loop {
        if crate::mic::cable_installed() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    // The cable's arrival can move the defaults after setup returns, too.
    crate::audio::restore_defaults_for_installer(&saved_s, &log_s);
    let _ = std::fs::remove_dir_all(&dir);
    if found {
        note(log, "installed — \"CABLE Input\" is present");
        Outcome::Installed
    } else {
        note(log, "setup closed but \"CABLE Input\" did not appear (cancelled, or a restart is needed)");
        Outcome::NotDetected
    }
}

/// Asked at most once per Worker: the Master repeats the request while the
/// client's microphone is on, and a "No" should hold until the next sign-in.
static OFFERED: AtomicBool = AtomicBool::new(false);

/// Worker: an Echo client's microphone is on and VB-CABLE is missing. Ask.
pub fn offer_install() {
    if OFFERED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("nova-vbcable-offer".into())
        .spawn(|| {
            if crate::mic::cable_installed() {
                return;
            }
            let yes = message(
                "Nova — Microphone",
                "A device streaming from this PC has its microphone turned on, but VB-CABLE \
                 is not installed. VB-CABLE is the free virtual audio cable from VB-Audio \
                 Software that Nova plays the remote microphone into.\n\n\
                 Without VB-CABLE, microphone passthrough will not work. Video, sound, \
                 controllers, mouse and keyboard are not affected.\n\n\
                 VB-CABLE is donationware by VB-Audio Software (www.vb-cable.com). Nova will \
                 download it from VB-Audio's website and open VB-Audio's own setup: click \
                 \"Install Driver\" there.\n\n\
                 Download and install VB-CABLE now?",
                true,
            );
            if !yes {
                println!("🎤 VB-CABLE install declined — microphone passthrough stays off (asked again after the next sign-in)");
                return;
            }
            let text = match install(None) {
                Outcome::Installed | Outcome::AlreadyInstalled => format!(
                    "VB-CABLE is installed. The microphone starts working within a few seconds; \
                     no restart is needed.\n\n\
                     VB-CABLE is donationware by VB-Audio Software. If you find it useful, \
                     consider supporting them: www.vb-cable.com"
                ),
                Outcome::NotDetected => format!(
                    "VB-Audio's setup has closed, but the cable has not appeared yet. If you \
                     clicked \"Install Driver\", restart the PC to finish.\n\n\
                     Until VB-CABLE is installed, microphone passthrough will not work. You can \
                     also install it yourself from {HOME_PAGE}"
                ),
                Outcome::DownloadFailed | Outcome::SetupFailed => format!(
                    "VB-CABLE could not be downloaded or installed (details are in nova.log).\n\n\
                     Until VB-CABLE is installed, microphone passthrough will not work. You can \
                     install it yourself from {HOME_PAGE}"
                ),
            };
            message("Nova — Microphone", &text, false);
        })
        .ok();
}

/// A top-most message box. `question` = Yes/No, returns true on Yes.
fn message(title: &str, text: &str, question: bool) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND,
        MB_TOPMOST, MB_YESNO,
    };
    let style = if question { MB_YESNO | MB_ICONQUESTION } else { MB_OK | MB_ICONINFORMATION };
    let r = unsafe {
        MessageBoxW(
            HWND(std::ptr::null_mut()),
            &HSTRING::from(text),
            &HSTRING::from(title),
            style | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    r == IDYES
}
