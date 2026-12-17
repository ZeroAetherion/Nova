//! Screen capture permission through xdg-desktop-portal's ScreenCast
//! interface (`org.freedesktop.portal.ScreenCast`), over D-Bus with zbus.
//!
//! The flow is the portal's: `CreateSession` → `SelectSources` → `Start` →
//! `OpenPipeWireRemote`, each request answered by a `Response` signal on a
//! Request object. The result is a PipeWire node id and a PipeWire socket fd
//! restricted to that node, which `capture.rs` streams from.
//!
//! **Restore tokens.** The first `Start` shows the desktop's "share your
//! screen" dialog. Nova asks for `persist_mode = 2` (until revoked) and saves
//! the `restore_token` it gets back in `data_dir()`, so every later session
//! starts without a dialog — which matters, because a remote user cannot
//! answer one. A token is single-use: every `Start` returns a fresh one, and
//! it is saved again. Portal versions before 4 have no persistence; there the
//! dialog appears every time.
//!
//! The session lives as long as [`ScreenCast`] (the portal closes it when the
//! D-Bus connection that made it goes away), so dropping it ends the capture
//! permission and the desktop's "screen is being shared" indicator.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use zbus::proxy::{Builder, CacheProperties};
use zbus::{Connection, ObjectPath, OwnedVariant, Proxy, Variant};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.ScreenCast";

/// Source type: a monitor.
const SOURCE_MONITOR: u32 = 1;
/// Cursor modes (bitmask in `AvailableCursorModes`).
const CURSOR_HIDDEN: u32 = 1;
const CURSOR_EMBEDDED: u32 = 2;

/// How long to wait for the user to answer the share dialog.
const DIALOG_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a request may take when no dialog is expected.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

fn token_file() -> PathBuf {
    crate::config::data_dir().join("screencast_restore_token")
}

fn load_token() -> Option<String> {
    let t = std::fs::read_to_string(token_file()).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn save_token(token: &str) {
    if let Err(e) = std::fs::write(token_file(), token) {
        println!("⚠️  Portal: could not save the screen-share restore token: {e}");
    }
}

pub fn has_saved_token() -> bool {
    load_token().is_some()
}

/// What the portal offers, read without starting anything.
#[derive(Debug, Clone, Copy)]
pub struct Availability {
    pub version: u32,
}

/// Is a ScreenCast portal on the session bus? Never shows a dialog.
pub async fn probe() -> Result<Availability, String> {
    let conn = Connection::session().await.map_err(|e| format!("no D-Bus session bus: {e}"))?;
    let proxy = screencast_proxy(&conn).await?;
    let types: u32 = proxy
        .get_property("AvailableSourceTypes")
        .await
        .map_err(|e| format!("no ScreenCast portal ({e}); install xdg-desktop-portal and your desktop's backend"))?;
    if types & SOURCE_MONITOR == 0 {
        return Err("the ScreenCast portal cannot share a monitor".into());
    }
    let version = proxy.get_property("version").await.unwrap_or(1);
    Ok(Availability { version })
}

async fn screencast_proxy(conn: &Connection) -> Result<Proxy<'static>, String> {
    Builder::<Proxy<'static>>::new(conn)
        .destination(DEST)
        .path(PATH)
        .interface(IFACE)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())
}

/// One granted screen-cast session.
pub struct ScreenCast {
    conn: Connection,
    session: String,
    pub node_id: u32,
    /// The stream's size as the portal reports it (the monitor's logical size;
    /// the negotiated PipeWire format is authoritative).
    pub size: Option<(i32, i32)>,
}

impl ScreenCast {
    /// Run the portal flow. `interactive`: the user may be shown the share
    /// dialog (allowed a long time to answer); otherwise only a saved token is
    /// tried and the call fails fast if the portal would need to ask.
    pub async fn start(interactive: bool) -> Result<Self, String> {
        let conn = Connection::session().await.map_err(|e| format!("no D-Bus session bus: {e}"))?;
        let proxy = screencast_proxy(&conn).await?;
        let version: u32 = proxy.get_property("version").await.unwrap_or(1);
        let cursor_modes: u32 = proxy.get_property("AvailableCursorModes").await.unwrap_or(0);

        // CreateSession
        let session_token = new_token();
        let mut opts: HashMap<&str, Variant<'_>> = HashMap::new();
        opts.insert("session_handle_token", Variant::from(session_token.as_str()));
        let results = request(&conn, &proxy, "CreateSession", REQUEST_TIMEOUT, opts, |o| (o,)).await?;
        let session = results
            .get("session_handle")
            .and_then(|v| <&str>::try_from(v).ok().map(str::to_string).or_else(|| path_of(v)))
            .ok_or("the portal returned no session handle")?;
        let session_path = ObjectPath::try_from(session.clone()).map_err(|e| e.to_string())?;

        // SelectSources
        let token = if version >= 4 { load_token() } else { None };
        let restoring = token.is_some();
        let mut opts: HashMap<&str, Variant<'_>> = HashMap::new();
        opts.insert("types", Variant::from(SOURCE_MONITOR));
        opts.insert("multiple", Variant::from(false));
        if cursor_modes & CURSOR_EMBEDDED != 0 {
            opts.insert("cursor_mode", Variant::from(CURSOR_EMBEDDED));
        } else if cursor_modes & CURSOR_HIDDEN != 0 {
            println!("⚠️  Portal: this desktop cannot draw the cursor into the stream; it will be invisible");
        }
        if version >= 4 {
            opts.insert("persist_mode", Variant::from(2u32));
            if let Some(t) = token.as_deref() {
                opts.insert("restore_token", Variant::from(t));
            }
        }
        let sp = session_path.clone();
        request(&conn, &proxy, "SelectSources", REQUEST_TIMEOUT, opts, move |o| (sp, o)).await?;

        // Start — the dialog, unless the token restores the grant.
        if !restoring {
            if !interactive {
                return Err("no saved screen-share permission (it is granted on the host's screen when Nova starts)".into());
            }
            println!("🖥️  Portal: asking for permission to share the screen — answer the dialog on this computer");
        }
        let sp = session_path.clone();
        let wait = if interactive { DIALOG_TIMEOUT } else { REQUEST_TIMEOUT };
        let results =
            request(&conn, &proxy, "Start", wait, HashMap::new(), move |o| (sp, "", o)).await?;
        if let Some(t) = results.get("restore_token").and_then(|v| <&str>::try_from(v).ok()) {
            save_token(t);
        } else if version >= 4 {
            println!("⚠️  Portal: no restore token was returned — the share dialog will be shown again next time");
        }
        let (node_id, size) = first_stream(&results).ok_or("the portal returned no stream")?;
        Ok(ScreenCast { conn, session, node_id, size })
    }

    /// A PipeWire socket that can see only this session's stream. May be
    /// called once per capture start; each call returns a fresh socket.
    pub async fn open_pipewire_remote(&self) -> Result<OwnedFd, String> {
        let proxy = screencast_proxy(&self.conn).await?;
        let path = ObjectPath::try_from(self.session.as_str()).map_err(|e| e.to_string())?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let reply = proxy
            .call_method("OpenPipeWireRemote", &(path, opts))
            .await
            .map_err(|e| format!("OpenPipeWireRemote: {e}"))?;
        let fd: zbus::OwnedFd = reply.body().deserialize().map_err(|e| format!("OpenPipeWireRemote reply: {e}"))?;
        Ok(fd.into())
    }

    /// End the session now (it also ends when this is dropped, with the
    /// D-Bus connection).
    pub async fn close(self) {
        if let Ok(p) = Builder::<Proxy<'static>>::new(&self.conn)
            .destination(DEST)
            .path(self.session.clone())
            .interface("org.freedesktop.portal.Session")
            .cache_properties(CacheProperties::No)
            .build()
            .await
        {
            let _ = p.call_method("Close", &()).await;
        }
    }
}

fn path_of(v: &OwnedVariant) -> Option<String> {
    <&ObjectPath<'_>>::try_from(v).ok().map(|p| p.as_str().to_string())
}

/// The first stream of a `Start` response: `streams` is `a(ua{sv})`.
fn first_stream(results: &HashMap<String, OwnedVariant>) -> Option<(u32, Option<(i32, i32)>)> {
    let streams = <&zbus::Array<'_>>::try_from(results.get("streams")?).ok()?;
    for s in streams.inner() {
        let Variant::Structure(s) = s else { continue };
        let [Variant::U32(node), props, ..] = s.fields() else { continue };
        let size = match props {
            Variant::Dict(d) => d.iter().find_map(|(k, v)| {
                let Variant::Str(k) = k else { return None };
                if &**k != "size" {
                    return None;
                }
                let v = match v {
                    Variant::Variant(inner) => inner.as_ref(),
                    other => other,
                };
                match v {
                    Variant::Structure(wh) => match wh.fields() {
                        [Variant::I32(w), Variant::I32(h)] => Some((*w, *h)),
                        _ => None,
                    },
                    _ => None,
                }
            }),
            _ => None,
        };
        return Some((*node, size));
    }
    None
}

fn new_token() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("nova{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Call a portal method that answers through a Request object: subscribe to
/// the predicted Request path's `Response` FIRST (the portal may answer
/// before the call returns), then call, then wait.
async fn request<'o, B, F>(
    conn: &Connection,
    proxy: &Proxy<'_>,
    method: &str,
    wait: Duration,
    mut options: HashMap<&'o str, Variant<'o>>,
    body: F,
) -> Result<HashMap<String, OwnedVariant>, String>
where
    F: FnOnce(HashMap<&'o str, Variant<'o>>) -> B,
    B: serde::Serialize + zbus::wire::DynamicType,
{
    let token = new_token();
    let sender = conn
        .unique_name()
        .ok_or("the D-Bus connection has no unique name")?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("{PATH}/request/{sender}/{token}");
    let req = Builder::<Proxy<'static>>::new(conn)
        .destination(DEST)
        .path(path.clone())
        .interface("org.freedesktop.portal.Request")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let mut responses = req.receive_signal("Response").await.map_err(|e| format!("{method}: {e}"))?;

    options.insert("handle_token", Variant::from(token.as_str().to_owned()));
    let reply = proxy.call_method(method, &body(options)).await.map_err(|e| format!("{method}: {e}"))?;
    let reply_body = reply.body();
    let handle: ObjectPath<'_> = reply_body.deserialize().map_err(|e| format!("{method} reply: {e}"))?;
    if handle.as_str() != path {
        // A portal older than the predictable-path rule: listen where it says.
        let req = Builder::<Proxy<'static>>::new(conn)
            .destination(DEST)
            .path(handle.to_owned())
            .interface("org.freedesktop.portal.Request")
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(|e| e.to_string())?;
        responses = req.receive_signal("Response").await.map_err(|e| format!("{method}: {e}"))?;
    }

    let next = std::future::poll_fn(|cx| {
        zbus::export::futures_core::Stream::poll_next(std::pin::Pin::new(&mut responses), cx)
    });
    let msg = tokio::time::timeout(wait, next)
        .await
        .map_err(|_| format!("{method}: no answer within {} s", wait.as_secs()))?
        .ok_or_else(|| format!("{method}: the portal went away"))?;
    let (code, results): (u32, HashMap<String, OwnedVariant>) =
        msg.body().deserialize().map_err(|e| format!("{method} response: {e}"))?;
    match code {
        0 => Ok(results),
        1 => Err(format!("{method}: the screen share was declined")),
        _ => Err(format!("{method}: the portal refused (response {code})")),
    }
}
