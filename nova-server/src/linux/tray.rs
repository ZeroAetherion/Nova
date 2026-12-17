//! Linux twin of `tray.rs`, mounted as `crate::tray`: Nova's icon by the clock.
//!
//! A StatusNotifierItem (`org.kde.StatusNotifierItem`) with its menu exported
//! over `com.canonical.dbusmenu` — what KDE Plasma shows natively and what
//! Ubuntu's GNOME shows through its AppIndicator extension (on by default
//! there; other GNOME desktops need the "AppIndicator and KStatusNotifierItem
//! Support" extension). Written directly on the `zbus` the portal code
//! already uses rather than through `ksni`, whose current release pulls in a
//! second, older zbus.
//!
//! **Nothing load-bearing lives here.** A desktop with no tray host, a
//! headless box and CI all run the host the same way: the item is served and
//! re-registers itself whenever a tray host (`StatusNotifierWatcher`) appears,
//! which is also how it survives GNOME restarting its extensions at every
//! screen lock.
//!
//! The menu mirrors Windows': the session's state, End Stream, Pair Device,
//! the log, start-at-sign-in (the `systemd --user` unit), Clear Paired
//! Devices and Quit. Dialogs are `zenity` (GNOME) or `kdialog` (KDE).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use tokio::sync::mpsc;
use zbus::object_server::SignalEmitter;
use zbus::proxy::{Builder, CacheProperties};
use zbus::wire::StructureBuilder;
use zbus::{interface, Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

pub use crate::tray_types::{TrayAction, TrayCmd};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// What the tray asks of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// For the Master, through the Worker (End Stream, Clear Paired Devices).
    Master(TrayAction),
    /// Quit Nova.
    Quit,
}

// ── Dialogs ─────────────────────────────────────────────────────────────────

/// Where a PIN typed into the tray's dialog goes (the same channel as
/// `nova-server pin`). Set by the host before the Worker starts.
static PIN_TX: OnceLock<mpsc::UnboundedSender<(String, String)>> = OnceLock::new();
/// One pairing dialog at a time.
static PAIR_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

pub fn set_pin_sender(tx: mpsc::UnboundedSender<(String, String)>) {
    let _ = PIN_TX.set(tx);
}

fn have_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
}

#[derive(Clone, Copy)]
enum DialogTool {
    Zenity,
    Kdialog,
}

fn dialog_tool() -> Option<DialogTool> {
    if !have_display() {
        return None;
    }
    if on_path("zenity") {
        Some(DialogTool::Zenity)
    } else if on_path("kdialog") {
        Some(DialogTool::Kdialog)
    } else {
        None
    }
}

/// Run a dialog; its stdout when it was accepted, None when cancelled.
fn run_dialog(cmd: &mut Command) -> Option<String> {
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string())
}

/// A yes/no question. Without a dialog tool the answer is `default`.
fn confirm(title: &str, text: &str, default: bool) -> bool {
    match dialog_tool() {
        Some(DialogTool::Zenity) => run_dialog(
            Command::new("zenity").args(["--question", "--width=380", "--title", title, "--text", text]),
        )
        .is_some(),
        Some(DialogTool::Kdialog) => {
            run_dialog(Command::new("kdialog").args(["--title", title, "--yesno", text])).is_some()
        }
        None => default,
    }
}

fn show_error(title: &str, text: &str) {
    match dialog_tool() {
        Some(DialogTool::Zenity) => {
            let _ = run_dialog(Command::new("zenity").args(["--error", "--width=380", "--title", title, "--text", text]));
        }
        Some(DialogTool::Kdialog) => {
            let _ = run_dialog(Command::new("kdialog").args(["--title", title, "--error", text]));
        }
        None => {}
    }
}

/// Ask for a PIN and a device name. None when cancelled or impossible.
fn ask_pin() -> Option<(String, String)> {
    let title = "Nova — Pair a device";
    let text = "Enter the 4-digit PIN that Moonlight or Echo shows.";
    let (pin, name) = match dialog_tool()? {
        DialogTool::Zenity => {
            let out = run_dialog(Command::new("zenity").args([
                "--forms",
                "--width=380",
                "--title",
                title,
                "--text",
                text,
                "--add-entry=PIN",
                "--add-entry=Device name (optional)",
                "--separator=\t",
            ]))?;
            let (pin, name) = out.split_once('\t').unwrap_or((out.as_str(), ""));
            (pin.to_string(), name.to_string())
        }
        DialogTool::Kdialog => {
            let pin = run_dialog(Command::new("kdialog").args(["--title", title, "--inputbox", text]))?;
            let name = run_dialog(Command::new("kdialog").args(["--title", title, "--inputbox", "Device name (optional)"]))
                .unwrap_or_default();
            (pin, name)
        }
    };
    let pin: String = pin.chars().filter(char::is_ascii_digit).collect();
    Some((pin, name.trim().to_string()))
}

/// Show the pairing dialog (a client asked to pair, or Pair Device was
/// clicked). Falls back to printing the `nova-server pin` command.
pub fn open_pair_dialog() {
    let Some(tx) = PIN_TX.get().cloned() else { return };
    if dialog_tool().is_none() {
        println!("🔑 A device wants to pair. Enter the PIN it shows with the Nova Pair launcher, or:");
        println!("       nova-server pin <PIN> [device name]");
        return;
    }
    if PAIR_DIALOG_OPEN.swap(true, Ordering::AcqRel) {
        return; // already showing
    }
    println!("🔑 A device wants to pair — showing the PIN dialog");
    std::thread::spawn(move || {
        loop {
            match ask_pin() {
                None => println!("🔑 Pairing dialog closed without a PIN"),
                Some((pin, name)) if pin.len() == 4 => {
                    let _ = tx.send((pin, name));
                }
                Some(_) => {
                    show_error("Nova — Pair a device", "A pairing PIN is four digits, as the client shows it.");
                    continue;
                }
            }
            break;
        }
        PAIR_DIALOG_OPEN.store(false, Ordering::Release);
    });
}

/// Open a file or folder in the desktop's default app, without waiting.
pub fn open_path(path: &Path) {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let opened = ["xdg-open", "gio"].iter().any(|tool| {
            let mut cmd = Command::new(tool);
            if *tool == "gio" {
                cmd.arg("open");
            }
            cmd.arg(&path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        if !opened {
            println!("⚠️  Tray: could not open {} (no xdg-open or gio)", path.display());
        }
    });
}

// ── Icons ───────────────────────────────────────────────────────────────────

/// `a(iiay)`: width, height, ARGB32 in network byte order.
type Pixmap = (i32, i32, Vec<u8>);

/// The Windows icon's 32-bit entries, as StatusNotifierItem pixmaps.
fn icon_pixmaps() -> Vec<Pixmap> {
    let ico: &[u8] = include_bytes!("../../assets/nova.ico");
    let le16 = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]) as usize;
    let le32 = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize;
    let mut out = vec![];
    if ico.len() < 6 {
        return out;
    }
    for i in 0..le16(ico, 4) {
        let dir = 6 + 16 * i;
        if dir + 16 > ico.len() {
            break;
        }
        let (size, offset) = (le32(ico, dir + 8), le32(ico, dir + 12));
        let Some(dib) = ico.get(offset..offset + size) else { continue };
        if let Some(p) = decode_dib(dib) {
            out.push(p);
        }
    }
    out
}

/// A 32-bit BGRA DIB (an ICO entry: bottom-up rows, double height, then the
/// 1-bit AND mask) to ARGB32. PNG entries are skipped.
fn decode_dib(dib: &[u8]) -> Option<Pixmap> {
    if dib.len() < 40 || u32::from_le_bytes(dib[0..4].try_into().ok()?) != 40 {
        return None;
    }
    let w = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let h = i32::from_le_bytes(dib[8..12].try_into().ok()?) / 2;
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    if bpp != 32 || w <= 0 || h <= 0 || w > 512 || h > 512 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let pixels = dib.get(40..40 + w * h * 4)?;
    let mask_stride = (w.div_ceil(8)).div_ceil(4) * 4;
    let mask = dib.get(40 + w * h * 4..);
    let has_alpha = pixels.chunks_exact(4).any(|p| p[3] != 0);
    let mut argb = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = h - 1 - y; // bottom-up
        for x in 0..w {
            let p = &pixels[(row * w + x) * 4..][..4];
            let alpha = if has_alpha {
                p[3]
            } else {
                // No alpha channel: the AND mask says which pixels are transparent.
                let bit = mask.and_then(|m| m.get(row * mask_stride + x / 8)).map(|b| b >> (7 - x % 8) & 1);
                if bit == Some(1) { 0 } else { 255 }
            };
            argb.extend_from_slice(&[alpha, p[2], p[1], p[0]]);
        }
    }
    Some((w as i32, h as i32, argb))
}

/// The streaming icon: the same picture with a green dot in the corner.
fn with_badge(pixmaps: &[Pixmap]) -> Vec<Pixmap> {
    pixmaps
        .iter()
        .map(|(w, h, data)| {
            let (wu, hu) = (*w as usize, *h as usize);
            let mut data = data.clone();
            let r = (wu.min(hu) as f32) * 0.22;
            let (cx, cy) = (wu as f32 - r - 0.5, hu as f32 - r - 0.5);
            for y in 0..hu {
                for x in 0..wu {
                    let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                    let px = &mut data[(y * wu + x) * 4..][..4];
                    if d <= r - 1.0 {
                        px.copy_from_slice(&[255, 0x2e, 0xcc, 0x71]);
                    } else if d <= r {
                        px.copy_from_slice(&[255, 0x10, 0x10, 0x10]);
                    }
                }
            }
            (*w, *h, data)
        })
        .collect()
}

// ── The StatusNotifierItem ──────────────────────────────────────────────────

struct Item {
    pixmaps: Vec<Pixmap>,
    tooltip: String,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "nova"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Nova"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.pixmaps.clone()
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        vec![]
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        vec![]
    }
    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (String::new(), vec![], "Nova".into(), self.tooltip.clone())
    }
    /// Left-click opens the menu too: there is no window to show.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("a valid path")
    }

    fn context_menu(&self, _x: i32, _y: i32) {}
    fn activate(&self, _x: i32, _y: i32) {}
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// ── The menu (com.canonical.dbusmenu) ───────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Status = 1,
    EndStream = 3,
    Pair = 4,
    ViewLog = 6,
    OpenLogFolder = 7,
    StartAtSignIn = 8,
    ClearPaired = 10,
    Quit = 11,
}

impl Entry {
    fn from_id(id: i32) -> Option<Self> {
        [
            Entry::Status,
            Entry::EndStream,
            Entry::Pair,
            Entry::ViewLog,
            Entry::OpenLogFolder,
            Entry::StartAtSignIn,
            Entry::ClearPaired,
            Entry::Quit,
        ]
        .into_iter()
        .find(|e| *e as i32 == id)
    }
}

/// What the menu shows; rebuilt whenever it changes.
#[derive(Debug, Clone, PartialEq)]
struct MenuState {
    status: String,
    streaming: bool,
    start_at_sign_in: bool,
    /// A `systemctl` to change it exists.
    can_autostart: bool,
}

enum Kind {
    Standard { label: String, enabled: bool },
    Check { label: String, checked: bool, enabled: bool },
    Separator,
}

/// The menu as (id, kind), in order. Ids are stable (`Entry`); separators
/// take the ids in between.
fn layout(state: &MenuState) -> Vec<(i32, Kind)> {
    let std = |e: Entry, label: &str, enabled: bool| (e as i32, Kind::Standard { label: label.into(), enabled });
    vec![
        std(Entry::Status, &state.status, false),
        (2, Kind::Separator),
        std(Entry::EndStream, "End Stream", state.streaming),
        std(Entry::Pair, "Pair Device…", true),
        (5, Kind::Separator),
        std(Entry::ViewLog, "View Log", true),
        std(Entry::OpenLogFolder, "Open Log Folder", true),
        (
            Entry::StartAtSignIn as i32,
            Kind::Check {
                label: "Start Nova When I Sign In".into(),
                checked: state.start_at_sign_in,
                enabled: state.can_autostart,
            },
        ),
        (9, Kind::Separator),
        std(Entry::ClearPaired, "Clear Paired Devices…", true),
        std(Entry::Quit, "Quit Nova", true),
    ]
}

fn variant<'a, T: Into<Variant<'a>>>(v: T) -> OwnedVariant {
    OwnedVariant::try_from(v.into()).expect("a plain value")
}

fn props(kind: &Kind) -> HashMap<String, OwnedVariant> {
    let mut p = HashMap::new();
    match kind {
        Kind::Separator => {
            p.insert("type".into(), variant("separator"));
        }
        Kind::Standard { label, enabled } => {
            p.insert("label".into(), variant(label.as_str()));
            p.insert("enabled".into(), variant(*enabled));
        }
        Kind::Check { label, checked, enabled } => {
            p.insert("label".into(), variant(label.as_str()));
            p.insert("enabled".into(), variant(*enabled));
            p.insert("toggle-type".into(), variant("checkmark"));
            p.insert("toggle-state".into(), variant(i32::from(*checked)));
        }
    }
    p
}

fn filtered(mut p: HashMap<String, OwnedVariant>, names: &[String]) -> HashMap<String, OwnedVariant> {
    if !names.is_empty() {
        p.retain(|k, _| names.iter().any(|n| n == k));
    }
    p
}

/// `(ia{sv}av)` as a variant, for the `av` of children.
fn node(id: i32, props: HashMap<String, OwnedVariant>, children: Vec<OwnedVariant>) -> OwnedVariant {
    let s = StructureBuilder::new().add_field(id).add_field(props).add_field(children).build().expect("three fields");
    variant(s)
}

struct Menu {
    state: MenuState,
    revision: u32,
    clicks: mpsc::UnboundedSender<Entry>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        vec![]
    }

    /// The whole menu is one level deep, so any parent but the root has no
    /// children.
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>)) {
        let items = layout(&self.state);
        if parent_id != 0 {
            let p = items.iter().find(|(id, _)| *id == parent_id).map(|(_, k)| props(k)).unwrap_or_default();
            return (self.revision, (parent_id, filtered(p, &property_names), vec![]));
        }
        let children = if recursion_depth == 0 {
            vec![]
        } else {
            items.iter().map(|(id, k)| node(*id, filtered(props(k), &property_names), vec![])).collect()
        };
        let mut root = HashMap::new();
        root.insert("children-display".to_string(), variant("submenu"));
        (self.revision, (0, filtered(root, &property_names), children))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedVariant>)> {
        layout(&self.state)
            .into_iter()
            .filter(|(id, _)| ids.is_empty() || ids.contains(id))
            .map(|(id, k)| (id, filtered(props(&k), &property_names)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedVariant> {
        layout(&self.state)
            .into_iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, k)| props(&k).remove(&name))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no property {name} on item {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedVariant, _timestamp: u32) {
        if event_id == "clicked" {
            if let Some(entry) = Entry::from_id(id) {
                let _ = self.clicks.send(entry);
            }
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        let mut unknown = vec![];
        for (id, event_id, _, _) in events {
            match Entry::from_id(id) {
                Some(entry) if event_id == "clicked" => {
                    let _ = self.clicks.send(entry);
                }
                Some(_) => {}
                None => unknown.push(id),
            }
        }
        unknown
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (vec![], vec![])
    }

    #[zbus(signal)]
    async fn layout_updated(emitter: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

// ── Running it ──────────────────────────────────────────────────────────────

fn menu_state() -> MenuState {
    let snap = crate::stats::snapshot();
    let status = if snap.streaming {
        format!("Streaming {} · {}", snap.resolution_text(), snap.codec)
    } else {
        "Idle — no client streaming".to_string()
    };
    MenuState {
        status,
        streaming: snap.streaming,
        start_at_sign_in: crate::linux::service::is_enabled(),
        can_autostart: on_path("systemctl"),
    }
}

async fn watcher_proxy(conn: &Connection) -> zbus::Result<Proxy<'static>> {
    Builder::<Proxy<'static>>::new(conn)
        .destination(WATCHER)
        .path("/StatusNotifierWatcher")
        .interface(WATCHER)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn register(conn: &Connection, name: &str) -> Result<(), String> {
    let watcher = watcher_proxy(conn).await.map_err(|e| e.to_string())?;
    watcher.call_method("RegisterStatusNotifierItem", &(name,)).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Serve the icon for the life of the host. Returns at once (after a log
/// line) when there is no session bus at all.
pub async fn run(requests: mpsc::UnboundedSender<Request>) {
    if let Err(e) = serve(requests).await {
        println!("ℹ️  Tray: {e} — running without a tray icon");
    }
}

async fn serve(requests: mpsc::UnboundedSender<Request>) -> Result<(), String> {
    let conn = Connection::session().await.map_err(|e| format!("no session bus ({e})"))?;
    let (click_tx, mut clicks) = mpsc::unbounded_channel();
    let idle = icon_pixmaps();
    let busy = with_badge(&idle);
    let mut state = menu_state();
    let server = conn.object_server();
    server
        .at(ITEM_PATH, Item { pixmaps: idle.clone(), tooltip: crate::stats::snapshot().tooltip_text() })
        .await
        .map_err(|e| e.to_string())?;
    server
        .at(MENU_PATH, Menu { state: state.clone(), revision: 1, clicks: click_tx })
        .await
        .map_err(|e| e.to_string())?;
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    conn.request_name(name.as_str()).await.map_err(|e| format!("cannot own {name}: {e}"))?;
    let item = server.interface::<_, Item>(ITEM_PATH).await.map_err(|e| e.to_string())?;
    let menu = server.interface::<_, Menu>(MENU_PATH).await.map_err(|e| e.to_string())?;

    // A tray host that appears later (or comes back after GNOME restarts its
    // extensions) gets the item again.
    let dbus = Builder::<Proxy<'static>>::new(&conn)
        .destination("org.freedesktop.DBus")
        .path("/org/freedesktop/DBus")
        .interface("org.freedesktop.DBus")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let mut owners = dbus.receive_signal("NameOwnerChanged").await.map_err(|e| e.to_string())?;
    match register(&conn, &name).await {
        Ok(()) => println!("🧷 Tray: icon registered with the desktop's tray"),
        Err(e) => println!(
            "ℹ️  Tray: no tray host yet ({e}). On GNOME the icon needs the AppIndicator extension \
             (Ubuntu has it on by default); it appears as soon as one is running"
        ),
    }

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut streaming = false;
    loop {
        let next_owner = std::future::poll_fn(|cx| {
            zbus::export::futures_core::Stream::poll_next(std::pin::Pin::new(&mut owners), cx)
        });
        tokio::select! {
            msg = next_owner => {
                let Some(msg) = msg else { return Err("the session bus went away".into()) };
                if let Ok((bus_name, _old, new)) = msg.body().deserialize::<(String, String, String)>() {
                    if bus_name == WATCHER && !new.is_empty() {
                        match register(&conn, &name).await {
                            Ok(()) => println!("🧷 Tray: a tray host appeared — icon registered"),
                            Err(e) => println!("⚠️  Tray: a tray host appeared but refused the icon: {e}"),
                        }
                    }
                }
            }
            Some(entry) = clicks.recv() => {
                handle_click(entry, &requests).await;
                tick.reset_immediately();
            }
            _ = tick.tick() => {
                let snap = crate::stats::snapshot();
                let fresh = menu_state();
                if fresh != state {
                    state = fresh;
                    let revision = {
                        let mut m = menu.get_mut().await;
                        m.state = state.clone();
                        m.revision += 1;
                        m.revision
                    };
                    let _ = Menu::layout_updated(menu.signal_emitter(), revision, 0).await;
                }
                let tooltip = snap.tooltip_text();
                let changed_icon = snap.streaming != streaming;
                let changed_tip = {
                    let mut i = item.get_mut().await;
                    let changed = i.tooltip != tooltip;
                    i.tooltip = tooltip;
                    if changed_icon {
                        i.pixmaps = if snap.streaming { busy.clone() } else { idle.clone() };
                    }
                    changed
                };
                if changed_icon {
                    streaming = snap.streaming;
                    let _ = Item::new_icon(item.signal_emitter()).await;
                }
                if changed_tip {
                    let _ = Item::new_tool_tip(item.signal_emitter()).await;
                }
            }
        }
    }
}

async fn handle_click(entry: Entry, requests: &mpsc::UnboundedSender<Request>) {
    let ask = |title: &'static str, text: &'static str, default: bool| async move {
        tokio::task::spawn_blocking(move || confirm(title, text, default)).await.unwrap_or(false)
    };
    match entry {
        Entry::Status => {}
        Entry::EndStream => {
            if ask("Nova — End Stream", "End the stream for the client that is watching?", true).await {
                println!("🛑 Tray: End Stream");
                let _ = requests.send(Request::Master(TrayAction::EndStream));
            }
        }
        Entry::Pair => open_pair_dialog(),
        Entry::ViewLog => open_path(&crate::debug::log_path()),
        Entry::OpenLogFolder => open_path(&log_folder()),
        Entry::StartAtSignIn => {
            let enable = !crate::linux::service::is_enabled();
            let result = tokio::task::spawn_blocking(move || {
                if enable { crate::linux::service::enable() } else { crate::linux::service::disable() }
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match result {
                Ok(()) => println!(
                    "🧷 Tray: Nova {} start when you sign in",
                    if enable { "will" } else { "will no longer" }
                ),
                Err(e) => {
                    println!("⚠️  Tray: start at sign-in: {e}");
                    let _ = tokio::task::spawn_blocking(move || show_error("Nova", &e)).await;
                }
            }
        }
        Entry::ClearPaired => {
            // No dialog to confirm with: do nothing rather than forget every
            // device on a single click.
            if ask(
                "Nova — Clear Paired Devices",
                "Forget every paired device? Each one will have to pair again with a PIN.",
                false,
            )
            .await
            {
                println!("🧹 Tray: Clear Paired Devices");
                let _ = requests.send(Request::Master(TrayAction::ClearPairedDevices));
            }
        }
        Entry::Quit => {
            println!("🛑 Tray: Quit Nova");
            let _ = requests.send(Request::Quit);
        }
    }
}

fn log_folder() -> PathBuf {
    crate::debug::log_path().parent().map(Path::to_path_buf).unwrap_or_else(crate::config::data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_decodes_to_argb_pixmaps() {
        let icons = icon_pixmaps();
        let sizes: Vec<(i32, i32)> = icons.iter().map(|(w, h, _)| (*w, *h)).collect();
        assert_eq!(sizes, [(16, 16), (32, 32), (48, 48)]);
        for (w, h, data) in &icons {
            assert_eq!(data.len(), (*w * *h * 4) as usize);
            assert!(data.chunks_exact(4).any(|p| p[0] >= 250), "some opaque pixels");
            assert!(data.chunks_exact(4).any(|p| p[0] == 0), "a transparent corner");
        }
        let badged = with_badge(&icons);
        let (w, _, data) = &badged[2];
        // The badge's centre, near the bottom-right corner, is green.
        let c = (*w as usize - 11) * *w as usize + (*w as usize - 11);
        assert_eq!(&data[c * 4..c * 4 + 4], &[255, 0x2e, 0xcc, 0x71]);
    }

    #[test]
    fn menu_ids_are_stable_and_end_stream_follows_the_session() {
        let mut state = MenuState { status: "Idle".into(), streaming: false, start_at_sign_in: true, can_autostart: true };
        let ids: Vec<i32> = layout(&state).iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, (1..=11).collect::<Vec<_>>());
        let end = |s: &MenuState| match &layout(s)[2].1 {
            Kind::Standard { enabled, .. } => *enabled,
            _ => panic!("End Stream is a plain item"),
        };
        assert!(!end(&state));
        state.streaming = true;
        assert!(end(&state));
        for (id, _) in layout(&state) {
            assert_eq!(Entry::from_id(id).map(|e| e as i32), Entry::from_id(id).map(|_| id));
        }
    }

    /// The tray on a private session bus, with a stand-in
    /// `StatusNotifierWatcher`: the item registers, its properties read back,
    /// the menu lays out, and clicks reach the host. Needs a session bus:
    /// `dbus-run-session -- cargo test … tray_live -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn tray_live() {
        use std::sync::{Arc, Mutex};

        struct Watcher {
            registered: Arc<Mutex<Vec<String>>>,
        }
        #[interface(name = "org.kde.StatusNotifierWatcher")]
        impl Watcher {
            fn register_status_notifier_item(&self, service: String) {
                self.registered.lock().unwrap().push(service);
            }
        }

        let registered = Arc::new(Mutex::new(vec![]));
        let _watcher = zbus::connection::Builder::session()
            .name(WATCHER)
            .serve_at("/StatusNotifierWatcher", Watcher { registered: registered.clone() })
            .build()
            .await
            .expect("a session bus (run under dbus-run-session)");

        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(run(tx));
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        for _ in 0..50 {
            if registered.lock().unwrap().contains(&name) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(*registered.lock().unwrap(), [name.clone()], "the item registered itself");

        let host = Connection::session().await.unwrap();
        let item = Builder::<Proxy<'static>>::new(&host)
            .destination(name.clone())
            .path(ITEM_PATH)
            .interface("org.kde.StatusNotifierItem")
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .unwrap();
        assert_eq!(item.get_property::<String>("Id").await.unwrap(), "nova");
        assert_eq!(item.get_property::<String>("Status").await.unwrap(), "Active");
        assert!(item.get_property::<bool>("ItemIsMenu").await.unwrap());
        let pixmaps: Vec<Pixmap> = item.get_property("IconPixmap").await.unwrap();
        assert_eq!(pixmaps.len(), 3);
        let menu_path: OwnedObjectPath = item.get_property("Menu").await.unwrap();
        assert_eq!(menu_path.as_str(), MENU_PATH);
        let (_, _, title, text): (String, Vec<Pixmap>, String, String) = item.get_property("ToolTip").await.unwrap();
        assert_eq!(title, "Nova");
        assert!(text.contains("idle"), "{text}");

        let menu = Builder::<Proxy<'static>>::new(&host)
            .destination(name.clone())
            .path(MENU_PATH)
            .interface("com.canonical.dbusmenu")
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .unwrap();
        assert_eq!(menu.get_property::<u32>("Version").await.unwrap(), 3);
        // What the GNOME extension and Plasma ask for first.
        let reply = menu.call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new())).await.unwrap();
        let (_rev, (root, _props, children)): (u32, (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>)) =
            reply.body().deserialize().unwrap();
        assert_eq!(root, 0);
        let mut labels = vec![];
        for child in &children {
            let (id, props, _): (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>) =
                child.try_clone().unwrap().try_into().expect("each child is (ia{sv}av)");
            if let Some(label) = props.get("label") {
                labels.push((id, String::try_from(label.try_clone().unwrap()).unwrap()));
            }
        }
        let names: Vec<&str> = labels.iter().map(|(_, l)| l.as_str()).collect();
        assert!(names.contains(&"Quit Nova") && names.contains(&"View Log") && names.contains(&"Pair Device…"), "{names:?}");

        // Clicking Quit reaches the host.
        let data = Variant::from(0i32);
        menu.call_method("Event", &(Entry::Quit as i32, "clicked", data, 0u32)).await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
        assert_eq!(got, Some(Request::Quit));

        // A group property read, as KDE does.
        let reply = menu.call_method("GetGroupProperties", &(vec![Entry::EndStream as i32], vec!["enabled".to_string()])).await.unwrap();
        let props: Vec<(i32, HashMap<String, OwnedVariant>)> = reply.body().deserialize().unwrap();
        assert_eq!(props.len(), 1);
        assert_eq!(bool::try_from(props[0].1["enabled"].try_clone().unwrap()).unwrap(), false, "nothing is streaming");
    }
}
