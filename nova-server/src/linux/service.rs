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
//! **A packaged unit.** The `.deb` (and `nova-install.sh --system`) ship the
//! same unit as `/usr/lib/systemd/user/nova.service`, pointing at
//! `/usr/bin/nova-server`. When the unit there names *this* binary, nothing
//! is written to `~/.config`: `install` and the tray only `enable` it, and a
//! unit left in `~/.config` by an earlier per-user install (which would
//! shadow the packaged one) is removed. `uninstall` then disables it and
//! leaves the file to the package manager.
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

/// Where packages put user units, in systemd's search order (an admin's
/// `/etc` copy first).
const PACKAGED_UNIT_DIRS: &[&str] = &["/etc/systemd/user", "/usr/local/lib/systemd/user", "/usr/lib/systemd/user"];

/// The marker every unit Nova writes carries, so only our own file in
/// `~/.config` is ever removed.
const UNIT_DESCRIPTION: &str = "Description=Nova game-streaming host";

/// Does this unit text start `exe`?
fn unit_runs(text: &str, exe: &Path) -> bool {
    text.lines().any(|line| {
        let Some(cmd) = line.trim().strip_prefix("ExecStart=") else { return false };
        let cmd = cmd.trim();
        cmd == quote_exec(exe) || cmd == exe.to_string_lossy() || cmd.split_whitespace().next() == Some(&*exe.to_string_lossy())
    })
}

/// A unit installed by a package that starts this binary.
fn packaged_unit_for(exe: &Path) -> Option<PathBuf> {
    PACKAGED_UNIT_DIRS.iter().map(|d| Path::new(d).join(UNIT_NAME)).find(|p| {
        std::fs::read_to_string(p).map(|t| unit_runs(&t, exe)).unwrap_or(false)
    })
}

fn packaged_unit() -> Option<PathBuf> {
    packaged_unit_for(&this_exe().ok()?)
}

/// The unit file in `~/.config`, if Nova wrote it.
fn our_user_unit() -> Option<PathBuf> {
    let path = unit_path();
    std::fs::read_to_string(&path).ok().filter(|t| t.contains(UNIT_DESCRIPTION)).map(|_| path)
}

pub fn is_installed() -> bool {
    unit_path().is_file() || packaged_unit().is_some()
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
    if let Some(packaged) = packaged_unit_for(&exe) {
        // The package's unit is the one to use; ours would shadow it.
        if let Some(stale) = our_user_unit() {
            std::fs::remove_file(&stale).map_err(|e| format!("{}: {e}", stale.display()))?;
            println!("🧹 Removed {} (an earlier install's unit; the package provides {}).", stale.display(), packaged.display());
        }
        systemctl(&["daemon-reload"])?;
        return Ok(packaged);
    }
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
            if our_user_unit().is_none() {
                if let Some(packaged) = packaged_unit() {
                    let _ = systemctl(&["disable", "--now", UNIT_NAME]);
                    let _ = std::fs::remove_file(enabled_link());
                    println!(
                        "✅ Nova no longer starts at sign-in. ({} belongs to the package and stays until it is removed.)",
                        packaged.display()
                    );
                    return 0;
                }
            }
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
            match (our_user_unit(), packaged_unit()) {
                (Some(p), _) => println!("unit:      {}", p.display()),
                (None, Some(p)) => println!("unit:      {} (from the package)", p.display()),
                (None, None) => println!("unit:      {} (not installed)", unit_path().display()),
            }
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

    #[test]
    fn a_packaged_unit_is_recognised_by_its_exec_line() {
        let exe = Path::new("/usr/bin/nova-server");
        assert!(unit_runs(&unit_text(exe), exe));
        assert!(unit_runs("[Service]\nExecStart=/usr/bin/nova-server\n", exe));
        assert!(unit_runs("ExecStart=/usr/bin/nova-server --flag\n", exe));
        assert!(!unit_runs(&unit_text(Path::new("/home/u/.local/lib/nova/nova-server")), exe));
        assert!(!unit_runs("ExecStartPre=/usr/bin/nova-server\n", exe));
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
