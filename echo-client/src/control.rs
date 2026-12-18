//! Client for Nova's Echo control channel.
//!
//! One newline-delimited JSON object per line over mutual TLS — the client half
//! of `nova-server/src/echo/rpc.rs`. Both ends share
//! [`nova_core::envelope`], so the framing is defined once rather than agreed
//! twice.
//!
//! ## Two transports, one protocol
//!
//! - [`ControlChannel::connect_wan`] runs over the **punched UDP path**: TLS on
//!   top of [`nova_core::rudp`]'s reliable byte stream, sharing the socket that
//!   carries media. This is the path that needs no port forwarding and no
//!   trusted relay, and it is the one a real session uses.
//! - [`ControlChannel::connect_lan`] is the original TCP connection to port
//!   48011, kept for local use and debugging. The host now refuses that port
//!   from non-private addresses, so it cannot be reached from the internet
//!   even by accident.
//!
//! Above the stream the two are identical, which is the point: the command
//! surface, the authentication, and the trust store do not change with the
//! route.
//!
//! ## Why the host is authenticated by pin rather than by name
//!
//! Nova's certificate is self-signed and its identity *is* its fingerprint —
//! the same value the relay directory is keyed on and the same one paired into
//! `nova_paired.json`. There is no CA to consult and no hostname worth
//! verifying (the address came from a hole punch, not from DNS). Pinning the
//! fingerprint the caller already had to know is therefore stronger than name
//! validation would be, not a weaker substitute for it.

use std::net::SocketAddr;
use std::sync::Arc;

use nova_core::envelope::{decode_line, encode_line, read_line_bounded, InboundResponse, OutboundRequest};
use nova_core::identity::Identity;
use nova_core::rudp::{drive, RudpStream};
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

// ── Pairing that no longer holds ────────────────────────────────────────────
//
// Two failures mean "the pairing this client stored is dead, pair again":
//
// - The host presented a certificate that is not the pinned one. Nova (or
//   Windows) was reinstalled and generated a new identity.
// - The host does not trust our certificate. It was unpaired from the tray, or
//   it is a fresh install that never saw us. The host answers the first request
//   with the RPC code `not_paired` (`nova-server` `rpc::refuse_unpaired`).
//
// Errors in this crate are Strings that callers wrap with context
// ("control tunnel: …", "stage 1: …"), so the code travels as a tag inside the
// text and [`pairing_error_code`] finds it wherever it ended up. Frontends turn
// it into a structured `code` on their error event. Only these two outcomes are
// tagged, because only an authenticated answer can prove them. A dropped
// connection or a relay that cannot find the host proves nothing, and
// un-pairing on it would turn every network fault into a forced re-pair.

/// The host's certificate is not the one stored at pairing.
pub const HOST_IDENTITY_CHANGED: &str = "host_identity_changed";
/// The host does not trust this client's certificate.
pub const NOT_PAIRED: &str = "not_paired";

fn tag(code: &str, message: impl std::fmt::Display) -> String {
    format!("[echo:{code}] {message}")
}

/// The pairing-failure code carried by `message`, if any.
pub fn pairing_error_code(message: &str) -> Option<&'static str> {
    [HOST_IDENTITY_CHANGED, NOT_PAIRED]
        .into_iter()
        .find(|code| message.contains(&format!("[echo:{code}]")))
}

/// `message` without its pairing tag, for showing to a person.
pub fn without_pairing_tag(message: &str) -> String {
    let mut out = message.to_string();
    for code in [HOST_IDENTITY_CHANGED, NOT_PAIRED] {
        out = out.replace(&format!("[echo:{code}] "), "");
    }
    out
}

/// The error event a frontend emits for `message`: always `type` and
/// `message`, plus `code` when the failure means the stored pairing is dead,
/// so the UI can mark the host unpaired without parsing English.
pub fn error_event(message: &str) -> Value {
    let mut event = serde_json::json!({
        "type": "error",
        "message": without_pairing_tag(message),
    });
    if let Some(code) = pairing_error_code(message) {
        event["code"] = Value::from(code);
    }
    event
}

/// Whether a TLS failure is the pinned verifier refusing the host's
/// certificate (`nova_core::identity::PinnedCert`), as opposed to a network
/// failure mid-handshake.
fn is_pin_mismatch(e: &std::io::Error) -> bool {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<tokio_rustls::rustls::Error>())
        .is_some_and(|re| matches!(re, tokio_rustls::rustls::Error::General(m) if m.contains("does not match the configured pin")))
}

/// Longest response line accepted — the same bound the host applies to
/// requests, for the same reason.
const MAX_LINE_BYTES: usize = 64 * 1024;

/// Erased so one channel type serves both transports; the protocol above the
/// stream does not care which is underneath.
type Stream = Box<dyn Duplex + Unpin + Send>;

/// Marker for "a stream we can run TLS-framed NDJSON over".
pub trait Duplex: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> Duplex for T {}

pub struct ControlChannel {
    write: tokio::io::WriteHalf<Stream>,
    read: BufReader<tokio::io::ReadHalf<Stream>>,
    next_id: u64,
    /// The local address this channel went out from — TCP only.
    ///
    /// Recorded because the LAN rendezvous has to offer the host a candidate on
    /// **the address the host will see this connection coming from**: the host
    /// refuses any candidate whose IP does not match the TCP source, and that
    /// check is what stops an authenticated client naming a third party. Asking
    /// the routing table separately (`stun::local_host_candidate`) answers a
    /// subtly different question, and on a phone holding Wi-Fi and a cellular
    /// interface at once it can answer it with the wrong interface.
    ///
    /// `None` over the WAN tunnel, where the concept does not apply — the
    /// stream there is RUDP over a punched socket, and the address that matters
    /// is the punched one.
    local: Option<SocketAddr>,
}

impl ControlChannel {
    /// Connect over the punched UDP path.
    ///
    /// `socket` must be the socket the hole punch opened — the NAT mapping
    /// belongs to it, and control has to leave from the same one or it needs a
    /// second mapping to punch and keep alive. `inbound` is fed by the caller's
    /// demultiplexer with the control datagrams it sees (see
    /// [`nova_core::demux`]); this module never reads the socket itself,
    /// because media is reading it too.
    pub async fn connect_wan(
        socket: Arc<tokio::net::UdpSocket>,
        peer: SocketAddr,
        inbound: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        identity: &Identity,
        host_pin: [u8; 32],
    ) -> Result<Self, String> {
        let (stream, plumbing) = RudpStream::new();

        // The driver moves bytes; it owns the reliability, not the socket.
        // `try_send_to` rather than an await: this closure is synchronous, and
        // a control datagram that hits a momentarily full send buffer is
        // exactly what retransmission is for.
        let sender = socket.clone();
        tokio::spawn(drive(
            nova_core::rudp::ControlChannel::new(),
            inbound,
            plumbing,
            move |d| {
                let _ = sender.try_send_to(d, peer);
            },
        ));

        Self::handshake(Box::new(stream), identity, host_pin, &format!("{peer} (WAN tunnel)"), None).await
    }

    /// Connect over TCP to the host's LAN control port.
    pub async fn connect_lan(
        addr: SocketAddr,
        identity: &Identity,
        host_pin: [u8; 32],
    ) -> Result<Self, String> {
        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect {addr}: {e}"))?;
        // Nagle would coalesce small commands on a channel whose whole point is
        // being responsive.
        let _ = tcp.set_nodelay(true);
        // Read BEFORE the stream is boxed for TLS: once it is erased behind
        // `Duplex` there is no way back to the TcpStream to ask.
        let local = tcp.local_addr().ok();
        Self::handshake(Box::new(tcp), identity, host_pin, &addr.to_string(), local).await
    }

    async fn handshake(
        transport: Stream,
        identity: &Identity,
        host_pin: [u8; 32],
        label: &str,
        local: Option<SocketAddr>,
    ) -> Result<Self, String> {
        let tls = nova_core::identity::client_config_pinned(identity, host_pin)?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));

        // A name is required by the TLS API but carries no authority here: the
        // pinned verifier decides, and it looks only at the certificate. Any
        // syntactically valid name works, so use one that reads honestly in a
        // packet capture.
        let name = rustls_pki_types::ServerName::try_from("nova.host")
            .map_err(|e| format!("server name: {e}"))?;
        let stream = connector
            .connect(name, transport)
            .await
            .map_err(|e| {
                if is_pin_mismatch(&e) {
                    tag(
                        HOST_IDENTITY_CHANGED,
                        format!(
                            "TLS handshake with {label}: {e}. This PC has a new identity \
                             (was Nova or Windows reinstalled?), so pair with it again"
                        ),
                    )
                } else {
                    format!("TLS handshake with {label}: {e} — is this fingerprint really this host?")
                }
            })?;

        let (read, write) = tokio::io::split(Box::new(stream) as Stream);
        Ok(Self { write, read: BufReader::new(read), next_id: 1, local })
    }

    /// The local address this channel went out from, when it went out over TCP.
    ///
    /// See the field: this is the address the host sees as the connection
    /// source, and therefore the only IP it will accept a LAN candidate on.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.local
    }

    /// Send a command and wait for its reply.
    ///
    /// Strictly sequential: one request in flight at a time, so responses need
    /// no correlation beyond the id check below. A control channel at human
    /// cadence has nothing to gain from pipelining, and plenty to lose in
    /// complexity.
    pub async fn call(&mut self, command: &str, params: Map<String, Value>) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;

        let line = encode_line(&OutboundRequest::call(id, command, params))?;
        self.write.write_all(&line).await.map_err(|e| format!("send {command}: {e}"))?;
        self.write.flush().await.map_err(|e| format!("flush {command}: {e}"))?;

        // Notifications are answered only when they FAIL, and such a response
        // carries no id. It can land here, between a numbered call and its
        // reply, so those lines are skipped rather than mistaken for desync —
        // treating one as a mismatch would tear down a healthy channel because
        // a mouse packet was rejected.
        let response = loop {
            let text = read_line_bounded(&mut self.read, MAX_LINE_BYTES)
                .await
                .map_err(|e| format!("read reply to {command}: {e}"))?
                .ok_or_else(|| format!("host closed the connection during {command}"))?;
            let response: InboundResponse = decode_line(text.as_bytes())?;
            if response.id.is_none() {
                if !response.ok {
                    // stderr rather than a logging crate: this is the only line
                    // in the crate that would need one, and the host logs the
                    // same rejection with more context than the client has.
                    let why = response
                        .error
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "unspecified".into());
                    eprintln!("⚠️  host rejected a notification: {why}");
                }
                continue;
            }
            break response;
        };

        // A mismatched id means the stream desynced, which is worse than any
        // single failed command — the next reply would be read as this one's.
        if response.id != Some(id) {
            return Err(format!(
                "reply id mismatch on {command} (expected {id}, got {:?}) — closing",
                response.id
            ));
        }
        if !response.ok {
            return Err(match response.error {
                Some(e) if e.code == NOT_PAIRED => tag(NOT_PAIRED, e),
                Some(e) => e.to_string(),
                None => "unspecified".into(),
            });
        }
        Ok(response.result.unwrap_or(Value::Null))
    }

    /// Build a channel over an arbitrary stream, for tests.
    #[cfg(test)]
    fn over(stream: Stream) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self { write, read: BufReader::new(read), next_id: 1, local: None }
    }

    /// Send a command without waiting for a reply.
    ///
    /// This is the input path's reason for existing. [`call`](Self::call) is
    /// strictly one-in-flight, so a command per pointer event serialises the
    /// whole input stream behind a network round trip each — which put the
    /// host's cursor seconds behind the user's hand, still coasting after they
    /// stopped moving (live 2026-08-15).
    ///
    /// Failures come back asynchronously as an id-less response, which
    /// [`call`](Self::call) logs and skips. That is the trade: immediate input,
    /// errors reported out of band rather than returned here.
    pub async fn notify(&mut self, command: &str, params: Map<String, Value>) -> Result<(), String> {
        let line = encode_line(&OutboundRequest::notification(command, params))?;
        self.write.write_all(&line).await.map_err(|e| format!("send {command}: {e}"))?;
        self.write.flush().await.map_err(|e| format!("flush {command}: {e}"))
    }
}

/// Extract a required string field from a result object.
pub fn field_str<'a>(result: &'a Value, key: &str) -> Result<&'a str, String> {
    result
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("host reply is missing \"{key}\""))
}

/// Extract a required integer field.
pub fn field_u64(result: &Value, key: &str) -> Result<u64, String> {
    result
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("host reply is missing \"{key}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notifications are answered only when they fail, and such a response
    /// carries no id. It can land between a numbered call and its reply.
    ///
    /// Before notifications existed, `call` treated ANY id it did not expect as
    /// a fatal desync — so a single rejected input packet would have torn down
    /// a perfectly healthy control channel mid-session. This is the regression
    /// that guards against reintroducing that.
    #[tokio::test]
    async fn a_rejected_notification_does_not_look_like_desync() {
        let (client, mut host) = tokio::io::duplex(4096);
        let mut ctl = ControlChannel::over(Box::new(client));

        tokio::spawn(async move {
            // Read the request so the client's write completes.
            let mut buf = [0u8; 512];
            let _ = tokio::io::AsyncReadExt::read(&mut host, &mut buf).await;

            // Two id-less rejections arrive first — input the host refused —
            // then the actual reply to the numbered call.
            host.write_all(
                b"{\"ok\":false,\"error\":{\"code\":\"not_the_owner\",\"message\":\"no\"}}\n\
                  {\"ok\":false,\"error\":{\"code\":\"bad_request\",\"message\":\"nope\"}}\n\
                  {\"id\":1,\"ok\":true,\"result\":{\"session_id\":42}}\n",
            )
            .await
            .unwrap();
            host.flush().await.unwrap();
        });

        let result = ctl
            .call("stop_session", Map::new())
            .await
            .expect("the call must survive rejections aimed at notifications");
        assert_eq!(result.get("session_id").and_then(Value::as_u64), Some(42));
    }

    /// A genuinely mismatched *numbered* reply is still fatal: the next reply
    /// would otherwise be read as this one's.
    #[tokio::test]
    async fn a_mismatched_numbered_reply_is_still_treated_as_desync() {
        let (client, mut host) = tokio::io::duplex(4096);
        let mut ctl = ControlChannel::over(Box::new(client));

        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let _ = tokio::io::AsyncReadExt::read(&mut host, &mut buf).await;
            host.write_all(b"{\"id\":99,\"ok\":true,\"result\":{}}\n").await.unwrap();
            host.flush().await.unwrap();
        });

        let err = ctl.call("stop_session", Map::new()).await.unwrap_err();
        assert!(err.contains("mismatch"), "expected a desync error, got: {err}");
    }
}

#[cfg(test)]
mod pairing_failure_tests {
    use super::*;

    fn identity(name: &str) -> Identity {
        let dir = std::env::temp_dir().join(format!(
            "echo-control-test-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Identity::load_or_create(&dir, name, name).unwrap()
    }

    #[test]
    fn codes_are_found_wherever_the_context_wrapped_them() {
        let msg = format!("control tunnel: {}", tag(NOT_PAIRED, "denied (not_paired)"));
        assert_eq!(pairing_error_code(&msg), Some(NOT_PAIRED));
        assert_eq!(pairing_error_code("host closed the connection during hello"), None);
        assert_eq!(without_pairing_tag(&msg), "control tunnel: denied (not_paired)");

        let event = error_event(&tag(HOST_IDENTITY_CHANGED, "new cert"));
        assert_eq!(event["type"], "error");
        assert_eq!(event["code"], HOST_IDENTITY_CHANGED);
        assert_eq!(event["message"], "new cert");
        assert!(error_event("timed out").get("code").is_none());
    }

    /// The host's answer to an untrusted certificate (`rpc::refuse_unpaired`)
    /// becomes a tagged error, so the frontend can mark the host unpaired.
    #[tokio::test]
    async fn a_not_paired_reply_is_tagged() {
        let (client, mut host) = tokio::io::duplex(4096);
        let mut ctl = ControlChannel::over(Box::new(client));
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let _ = tokio::io::AsyncReadExt::read(&mut host, &mut buf).await;
            host.write_all(
                b"{\"id\":1,\"ok\":false,\"error\":{\"code\":\"not_paired\",\"message\":\"client certificate ab\xe2\x80\xa6 is not paired with this host\"}}\n",
            )
            .await
            .unwrap();
            host.flush().await.unwrap();
        });
        let err = ctl.call("hello", Map::new()).await.unwrap_err();
        assert_eq!(pairing_error_code(&err), Some(NOT_PAIRED), "got: {err}");
    }

    /// Any other refusal is NOT a dead pairing.
    #[tokio::test]
    async fn other_errors_are_not_tagged() {
        let (client, mut host) = tokio::io::duplex(4096);
        let mut ctl = ControlChannel::over(Box::new(client));
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let _ = tokio::io::AsyncReadExt::read(&mut host, &mut buf).await;
            host.write_all(b"{\"id\":1,\"ok\":false,\"error\":{\"code\":\"session_locked\",\"message\":\"busy\"}}\n")
                .await
                .unwrap();
            host.flush().await.unwrap();
        });
        let err = ctl.call("start_session", Map::new()).await.unwrap_err();
        assert_eq!(pairing_error_code(&err), None);
    }

    /// A host that comes back with a different certificate than the pinned
    /// one (a reinstall) is reported as an identity change, through a real
    /// TLS handshake against the real pinned verifier.
    #[tokio::test]
    async fn a_changed_host_certificate_is_tagged() {
        let host_id = identity("host");
        let old_host = identity("oldhost");
        let client_id = identity("client");
        let server = nova_core::identity::server_config_require_client_cert(&host_id).unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));

        let (client, host) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = acceptor.accept(host).await;
        });
        let pin = nova_core::identity::parse_fingerprint(&old_host.fingerprint).unwrap();
        let err = match ControlChannel::handshake(Box::new(client), &client_id, pin, "test", None).await {
            Ok(_) => panic!("the handshake must fail against the wrong pin"),
            Err(e) => e,
        };
        assert_eq!(pairing_error_code(&err), Some(HOST_IDENTITY_CHANGED), "got: {err}");
    }
}
