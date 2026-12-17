//! Linux twin of `debug.rs`, mounted as `crate::debug`: the host's log file.
//!
//! `nova-server` (the host) writes everything it prints to
//! `data_dir()/nova.log` — `~/.config/nova/nova.log` unless `$NOVA_DATA_DIR`
//! or `$XDG_CONFIG_HOME` say otherwise — beside `nova.toml` and the pairing
//! store, so one folder holds everything worth sending with a bug report.
//! `nova-server log-path` prints where it is; the tray and the Nova Log
//! launcher open it.
//!
//! Same design as Windows, for the same reason (a log line once froze the
//! stream there, 2026-10-14): **no thread that prints ever waits on the
//! disk.** File descriptors 1 and 2 become the write end of a pipe;
//! `nova-log-drain` empties it into a bounded memory backlog and
//! `nova-log-writer` is the only thread that touches the file. Redirecting the
//! descriptors (not just Rust's `println!`) catches the C++ NVENC shim and
//! FFmpeg inside `libnova_vaapi.so` too, which write to `stderr` directly.
//!
//! Unlike Windows, each line in the file starts with the local time, and the
//! output is still copied to wherever stdout pointed before (the terminal of
//! Nova Host, or the journal under systemd), so starting from a terminal
//! looks the same as before.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::os::fd::{FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Rotate once the log passes this size (Windows' figure).
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
/// `nova.log.1`, `nova.log.2`.
const KEPT_GENERATIONS: usize = 2;
const ROTATE_CHECK: Duration = Duration::from_secs(60);
/// Output held in memory while the file is slow; past it, bytes are counted
/// and reported instead of blocking whoever printed them.
const MAX_BACKLOG_BYTES: usize = 8 * 1024 * 1024;
/// Asked of the kernel for the pipe (the default is 64 KiB). Only has to cover
/// what arrives between two reads by the drain thread.
const PIPE_BUFFER_BYTES: libc::c_int = 1024 * 1024;

/// Where the host's log goes.
pub fn log_path() -> PathBuf {
    crate::config::data_dir().join("nova.log")
}

struct Backlog {
    chunks: VecDeque<Vec<u8>>,
    bytes: usize,
    dropped: u64,
    /// The writer has taken a batch and not finished writing it.
    writing: bool,
}

struct LogSink {
    pipe_read: RawFd,
    backlog: Mutex<Backlog>,
    ready: Condvar,
    active: AtomicBool,
}

static SINK: OnceLock<LogSink> = OnceLock::new();

impl LogSink {
    fn lock(&self) -> MutexGuard<'_, Backlog> {
        self.backlog.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn active_sink() -> Option<&'static LogSink> {
    SINK.get().filter(|s| s.active.load(Ordering::Acquire))
}

fn generation_path(path: &Path, n: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

fn rotate(path: &Path) {
    let _ = std::fs::remove_file(generation_path(path, KEPT_GENERATIONS));
    for n in (1..KEPT_GENERATIONS).rev() {
        let _ = std::fs::rename(generation_path(path, n), generation_path(path, n + 1));
    }
    let _ = std::fs::rename(path, generation_path(path, 1));
}

fn oversized(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false)
}

fn open_log_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // 0600: the log names paired devices and addresses.
    std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path)
}

/// Start logging to [`log_path`]. Call once, first thing, in the host only
/// (`pin`, `probe` and `browse` keep printing to the terminal). Returns false
/// — leaving stdout alone — if the file or the pipe cannot be set up.
pub fn init_debug_logger() -> bool {
    init_logger_to(log_path())
}

fn init_logger_to(path: PathBuf) -> bool {
    if active_sink().is_some() {
        return true;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if oversized(&path) {
        rotate(&path);
    }
    let file = match open_log_file(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("⚠️  Cannot open the log file {}: {e} — logging to the terminal only", path.display());
            return false;
        }
    };
    if !start_sink(path.clone(), file) {
        eprintln!("⚠️  Cannot redirect output into {} — logging to the terminal only", path.display());
        return false;
    }
    println!();
    println!("══════════════════════════════════════════════════════════");
    println!("  Nova {} started at {}", env!("CARGO_PKG_VERSION"), local_time(true));
    println!("  Log   {}", path.display());
    println!("  PID   {}", std::process::id());
    println!("  Cap   {} MB, {} rotated generation(s) kept", MAX_LOG_BYTES / (1024 * 1024), KEPT_GENERATIONS);
    println!("══════════════════════════════════════════════════════════");
    true
}

fn start_sink(path: PathBuf, file: File) -> bool {
    let mut fds = [0 as RawFd; 2];
    // O_CLOEXEC: a helper Nova spawns (zenity, xdg-open, systemctl) must not
    // hold the pipe, or its output would land in the log and it could keep
    // the write end alive.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return false;
    }
    let (read, write) = (fds[0], fds[1]);
    unsafe {
        libc::fcntl(write, libc::F_SETPIPE_SZ, PIPE_BUFFER_BYTES);
    }
    // Where stdout pointed before: the terminal, the journal, or /dev/null.
    let tee = unsafe { libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3) };
    let tee = (tee >= 0).then(|| unsafe { File::from_raw_fd(tee) });

    let sink = LogSink {
        pipe_read: read,
        backlog: Mutex::new(Backlog { chunks: VecDeque::new(), bytes: 0, dropped: 0, writing: false }),
        ready: Condvar::new(),
        active: AtomicBool::new(false),
    };
    if SINK.set(sink).is_err() {
        unsafe {
            libc::close(read);
            libc::close(write);
        }
        return active_sink().is_some();
    }
    let sink = SINK.get().expect("just set");
    let started = std::thread::Builder::new()
        .name("nova-log-writer".into())
        .spawn(move || writer_loop(sink, path, file, tee))
        .is_ok()
        && std::thread::Builder::new().name("nova-log-drain".into()).spawn(move || drain_loop(sink)).is_ok();
    if !started {
        return false;
    }
    sink.active.store(true, Ordering::Release);
    // Flush what Rust has buffered for the old stdout before it moves.
    let _ = std::io::stdout().flush();
    unsafe {
        libc::dup2(write, 1);
        libc::dup2(write, 2);
        libc::close(write);
    }
    install_panic_flush();
    true
}

fn drain_loop(sink: &'static LogSink) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = unsafe { libc::read(sink.pipe_read, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if n == 0 {
            return; // every write end is closed: the process is exiting
        }
        let n = n as usize;
        {
            let mut b = sink.lock();
            if b.bytes + n > MAX_BACKLOG_BYTES {
                b.dropped += n as u64;
            } else {
                b.bytes += n;
                b.chunks.push_back(buf[..n].to_vec());
            }
        }
        sink.ready.notify_one();
    }
}

/// Puts the local time in front of each line written to the file.
struct Stamper {
    at_line_start: bool,
}

impl Stamper {
    fn write(&mut self, file: &mut File, chunk: &[u8]) {
        let mut out = Vec::with_capacity(chunk.len() + 64);
        for line in chunk.split_inclusive(|b| *b == b'\n') {
            if self.at_line_start {
                out.extend_from_slice(local_time(false).as_bytes());
                out.push(b' ');
            }
            out.extend_from_slice(line);
            self.at_line_start = line.ends_with(b"\n");
        }
        let _ = file.write_all(&out);
    }
}

fn writer_loop(sink: &'static LogSink, path: PathBuf, mut file: File, mut tee: Option<File>) {
    let mut stamper = Stamper { at_line_start: true };
    let mut last_rotate_check = Instant::now();
    loop {
        let (batch, dropped) = {
            let mut b = sink.lock();
            while b.chunks.is_empty() && b.dropped == 0 {
                let wait = ROTATE_CHECK.saturating_sub(last_rotate_check.elapsed());
                if wait.is_zero() {
                    break;
                }
                b = sink.ready.wait_timeout(b, wait).unwrap_or_else(|p| p.into_inner()).0;
            }
            let batch: Vec<Vec<u8>> = b.chunks.drain(..).collect();
            b.bytes = 0;
            let dropped = std::mem::take(&mut b.dropped);
            b.writing = !batch.is_empty() || dropped > 0;
            (batch, dropped)
        };
        for chunk in &batch {
            stamper.write(&mut file, chunk);
            // A terminal that went away stops the copy, never the file.
            if let Some(t) = tee.as_mut() {
                if t.write_all(chunk).is_err() {
                    tee = None;
                }
            }
        }
        if dropped > 0 {
            let line = format!(
                "⚠️  Logger: {dropped} byte(s) of log output discarded — the log file stalled for longer \
                 than a {} MB backlog could cover\n",
                MAX_BACKLOG_BYTES / (1024 * 1024)
            );
            stamper.write(&mut file, line.as_bytes());
        }
        sink.lock().writing = false;

        if last_rotate_check.elapsed() >= ROTATE_CHECK {
            last_rotate_check = Instant::now();
            if oversized(&path) {
                rotate(&path);
                if let Ok(fresh) = open_log_file(&path) {
                    file = fresh;
                    let line = format!(
                        "🗂️  Log rotated (cap {} MB, keeping {} generation(s))\n",
                        MAX_LOG_BYTES / (1024 * 1024),
                        KEPT_GENERATIONS
                    );
                    stamper.at_line_start = true;
                    stamper.write(&mut file, line.as_bytes());
                }
            }
        }
    }
}

/// Wait (bounded) until everything printed so far is in the file. Unlike
/// Windows, asking a pipe how much it holds (`FIONREAD`) does not queue
/// behind the drain thread's blocking read, so it is safe to ask.
pub fn flush_log(timeout: Duration) {
    let Some(sink) = active_sink() else { return };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let deadline = Instant::now() + timeout;
    let mut idle_readings = 0;
    while Instant::now() < deadline {
        let mut pending: libc::c_int = 0;
        let in_pipe = unsafe { libc::ioctl(sink.pipe_read, libc::FIONREAD, &mut pending) } == 0 && pending > 0;
        let idle = {
            let b = sink.lock();
            b.chunks.is_empty() && b.dropped == 0 && !b.writing
        };
        if !in_pipe && idle {
            idle_readings += 1;
            if idle_readings >= 2 {
                return;
            }
        } else {
            idle_readings = 0;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// [`flush_log`], then exit.
pub fn exit(code: i32) -> ! {
    flush_log(Duration::from_secs(2));
    std::process::exit(code)
}

fn install_panic_flush() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        flush_log(Duration::from_secs(2));
    }));
}

/// `2026-12-17 21:04:05` with `date`, else `21:04:05.123`, in local time.
fn local_time(date: bool) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return format!("{}", now.as_secs());
    }
    if date {
        format!(
            "{}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    } else {
        format!("{:02}:{:02}:{:02}.{:03}", tm.tm_hour, tm.tm_min, tm.tm_sec, now.subsec_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_gets_a_time_even_when_split_across_chunks() {
        let path = std::env::temp_dir().join(format!("nova-log-stamp-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        let mut s = Stamper { at_line_start: true };
        s.write(&mut file, b"one\ntw");
        s.write(&mut file, b"o\nthree\n");
        drop(file);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text:?}");
        for (line, want) in lines.iter().zip(["one", "two", "three"]) {
            // "HH:MM:SS.mmm <text>"
            assert_eq!(line.len(), 13 + want.len(), "{line:?}");
            assert_eq!(&line[13..], want);
            assert_eq!(&line[2..3], ":");
        }
    }

    #[test]
    fn rotation_keeps_two_generations() {
        let dir = std::env::temp_dir().join(format!("nova-log-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("nova.log");
        for gen in ["a", "b", "c"] {
            std::fs::write(&log, gen).unwrap();
            rotate(&log);
        }
        assert!(!log.exists());
        assert_eq!(std::fs::read_to_string(generation_path(&log, 1)).unwrap(), "c");
        assert_eq!(std::fs::read_to_string(generation_path(&log, 2)).unwrap(), "b");
        assert!(!generation_path(&log, 3).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole path, in a child process: fd 1 and 2 into the pipe, the C
    /// side of stderr included, and everything in the file before exit.
    #[test]
    fn a_child_logs_rust_and_raw_fd_output_to_the_file() {
        if std::env::var("NOVA_LOG_CHILD").is_ok() {
            let path = PathBuf::from(std::env::var("NOVA_LOG_CHILD").unwrap());
            assert!(init_logger_to(path));
            println!("from println");
            eprintln!("from eprintln");
            let raw = b"from the raw stderr fd\n";
            unsafe { libc::write(2, raw.as_ptr().cast(), raw.len()) };
            exit(0);
        }
        let path = std::env::temp_dir().join(format!("nova-log-child-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "debug::tests::a_child_logs_rust_and_raw_fd_output_to_the_file", "--nocapture"])
            .env("NOVA_LOG_CHILD", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        for want in ["Nova ", "from println", "from eprintln", "from the raw stderr fd"] {
            assert!(text.contains(want), "{want:?} missing from {text:?}");
        }
        // The copy to the old stdout (here, the test's pipe) still happens.
        assert!(String::from_utf8_lossy(&out.stdout).contains("from println"), "{out:?}");
    }
}
