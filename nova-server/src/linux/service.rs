//! The `systemd --user` unit that starts the host when the user signs in.
//!
//! `nova-server service install` writes `~/.config/systemd/user/nova.service`
//! pointing at this binary, enables it and starts it; `uninstall` stops,
//! disables and removes it; `status` says which of those is true. The tray's
//! "Start Nova when I sign in" item enables and disables the same unit.
//!
//! The unit is bound to `graphical-session.target`, which GNOME and KDE
//! Plasma both reach once the desktop is up and has exported
//! `WAYLAND_DISPLAY`/`DISPLAY` to the user manager — the host needs the
//! session's D-Bus for the portal and the tray, and the display for its
//! dialogs. It is not a system service on purpose: screen capture goes
//! through the user's portal, and nothing here needs root.
//!
//! Its logs go to `nova.log` (the host writes it itself, `crate::debug`), and
//! the journal gets a copy: `journalctl --user -u nova`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const UNIT_NAME: &str = "nova.service";

/// The host's exit code when another host already runs for this user. The
/// unit does not restart on it, so a host started by hand (Nova Host) and the
/// unit never fight over the sockets.
pub const EXIT_ALREADY_RUNNING: i32 = 3;

fn user_unit_dir() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    config.join("systemd/user")
}

pub fn unit_path() -> PathBuf {
    user_unit_dir().join(UNIT_NAME)
}

/// `systemctl --user enable` links the unit here; reading the link is how the
/// tray knows the checkbox state without running systemctl every time the
/// menu opens.
fn enabled_link() -> PathBuf {
    user_unit_dir().join("graphical-session.target.wants").join(UNIT_NAME)
}

pub fn is_installed() -> bool {
    unit_path().is_file()
}

pub fn is_enabled() -> bool {
    enabled_link().symlink_metadata().is_ok()
}

/// systemd's quoting for an `ExecStart=` path: double quotes, with `\` and `"`
/// escaped, and `%` doubled (it introduces specifiers).
fn quote_exec(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn unit_text(exe: &Path) -> String {
    format!(
        "\
[Unit]
Description=Nova game-streaming host
Documentation=https://github.com/ZeroAetherion/Nova
# The desktop has to be up: screen capture asks the portal, and the tray and
# the pairing dialog need the session.
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=exec
ExecStart={exec}
# A crash restarts the host; Quit in the tray (exit 0) and \"already running\"
# ({already}) do not.
Restart=on-failure
RestartSec=5
RestartPreventExitStatus={already}
# The host writes ~/.config/nova/nova.log itself; this keeps the journal copy
# from being rate-limited during a session.
LogRateLimitIntervalSec=0

[Install]
WantedBy=graphical-session.target
",
        exec = quote_exec(exe),
        already = EXIT_ALREADY_RUNNING,
    )
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("systemctl: {e} (is this a systemd desktop?)"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`systemctl --user {}` failed ({status})", args.join(" ")))
    }
}

fn this_exe() -> Result<PathBuf, String> {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot tell where nova-server is: {e}"))
}

/// Write the unit for this binary, and reload systemd. Rewrites an existing
/// unit, so re-running it after moving the binary points the unit at the new
/// place.
fn write_unit() -> Result<PathBuf, String> {
    let exe = this_exe()?;
    let path = unit_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, unit_text(&exe)).map_err(|e| format!("{}: {e}", path.display()))?;
    systemctl(&["daemon-reload"])?;
    Ok(path)
}

/// Start at sign-in from now on (the tray's checkbox). Does not start a
/// second host: the one running is the one the user is looking at.
pub fn enable() -> Result<(), String> {
    write_unit()?;
    systemctl(&["enable", UNIT_NAME])
}

/// Stop starting at sign-in. Leaves a running host alone, even when the unit
/// started it: unticking the box is not "quit".
pub fn disable() -> Result<(), String> {
    if !is_installed() {
        return Ok(());
    }
    systemctl(&["disable", UNIT_NAME])
}

/// `nova-server service <install|uninstall|status>`. Returns the exit code.
pub fn command(action: &str) -> i32 {
    match action {
        "install" => match write_unit().and_then(|path| {
            systemctl(&["enable", UNIT_NAME])?;
            Ok(path)
        }) {
            Ok(path) => {
                println!("✅ {} installed and enabled: Nova starts when you sign in.", path.display());
                if systemctl(&["is-active", "--quiet", UNIT_NAME]).is_ok() {
                    println!("▶️  Already running as the unit. Its log: {}", crate::debug::log_path().display());
                    return 0;
                }
                if super::host::is_running() {
                    println!("ℹ️  A Nova host started by hand is running; the unit takes over at your next sign-in.");
                    return 0;
                }
                match systemctl(&["start", UNIT_NAME]) {
                    Ok(()) => println!("▶️  Started. Its log: {}", crate::debug::log_path().display()),
                    Err(e) => println!("ℹ️  Not started now ({e}); it will start at your next sign-in."),
                }
                0
            }
            Err(e) => {
                eprintln!("❌ {e}");
                1
            }
        },
        "uninstall" => {
            if !is_installed() {
                println!("ℹ️  No {} to remove.", unit_path().display());
                return 0;
            }
            let _ = systemctl(&["disable", "--now", UNIT_NAME]);
            // In case systemctl could not (no user manager running).
            let _ = std::fs::remove_file(enabled_link());
            if let Err(e) = std::fs::remove_file(unit_path()) {
                eprintln!("❌ {}: {e}", unit_path().display());
                return 1;
            }
            let _ = systemctl(&["daemon-reload"]);
            println!("✅ Removed {}: Nova no longer starts at sign-in.", unit_path().display());
            0
        }
        "status" => {
            let active = systemctl(&["is-active", "--quiet", UNIT_NAME]).is_ok();
            println!("unit:      {}{}", unit_path().display(), if is_installed() { "" } else { " (not installed)" });
            println!("at sign-in: {}", if is_enabled() { "yes" } else { "no" });
            println!("running:   {}", if active { "yes (as the unit)" } else { "not as the unit" });
            println!("log:       {}", crate::debug::log_path().display());
            0
        }
        _ => {
            eprintln!("usage: nova-server service <install|uninstall|status>");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exec_path_is_quoted_for_systemd() {
        assert_eq!(quote_exec(Path::new("/opt/nova/nova-server")), "\"/opt/nova/nova-server\"");
        assert_eq!(
            quote_exec(Path::new("/home/a b/50%\"x\\/nova-server")),
            "\"/home/a b/50%%\\\"x\\\\/nova-server\""
        );
    }

    #[test]
    fn the_unit_names_the_binary_and_the_exit_it_must_not_restart_on() {
        let text = unit_text(Path::new("/home/u/.local/lib/nova/nova-server"));
        assert!(text.contains("ExecStart=\"/home/u/.local/lib/nova/nova-server\"\n"));
        assert!(text.contains(&format!("RestartPreventExitStatus={EXIT_ALREADY_RUNNING}\n")));
        assert!(text.contains("WantedBy=graphical-session.target\n"));
    }

    /// `systemd-analyze verify` on the generated unit, where it exists (CI
    /// installs systemd). Run with `--ignored`.
    #[test]
    #[ignore]
    fn systemd_accepts_the_unit() {
        let dir = std::env::temp_dir().join(format!("nova-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // verify needs the ExecStart binary to exist.
        let exe = dir.join("nova server");
        std::fs::copy("/bin/true", &exe).unwrap();
        let unit = dir.join(UNIT_NAME);
        std::fs::write(&unit, unit_text(&exe)).unwrap();
        let out = Command::new("systemd-analyze").args(["verify", "--user"]).arg(&unit).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !stderr.contains(UNIT_NAME), "{out:?}");
    }
}
