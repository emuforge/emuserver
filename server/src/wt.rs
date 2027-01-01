//! **Shared WebTransport (QUIC / HTTP/3) server and session bridge.**
//!
//! Opt-in via `EMUSERVER_WEBTRANSPORT=true` (or `EMUSERVER_WEBTRANSPORT_PORT=<port>`).
//!
//! One shared `quinn` UDP listener serves every active `emuserver-session` and UDP smoke-test
//! probe on a single UDP port (by default the HTTPS listener's port, e.g. `8443/udp`):
//! - Generates an in-memory ECDSA P-256 certificate valid for 13 days (under the browser 14-day
//!   `serverCertificateHashes` limit) and rotates it every 24 hours with overlap hashes.
//! - Issues short-lived one-time tickets over authenticated HTTPS endpoints:
//!   - `POST /api/webtransport/probe`: UDP datagram echo probe (`0x0B` pings) for the client smoke
//!     test.
//!   - `POST /api/rooms/{id}/webtransport` and `POST /api/streams/{id}/webtransport`: live game
//!     media sessions bridged to `emuserver-session`'s private Unix domain socket
//!     (`/api/websockets`) using the Selkies WebTransport wire protocol (`selkies-wt` Reed-Solomon
//!     FEC video datagrams, unreliable Opus audio datagrams, reliable control stream, and `WT_AGAIN`
//!     shard recovery).
//! - Companion WebSocket `/line` routes immediately terminate a QUIC session when a tab or app
//!   exits abruptly.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::ws::WebSocket;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::PrivateKeyDer;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use selkies_wt::frame::{
    self, Framed, Kind, LANE_BULK, LANE_LOOSE, Reader as FrameReader, header, lane_header,
};
use selkies_wt::repair::{Head, PLACE_AT, SHARD_HEADER, Spare, shards};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::sync::{Notify, watch};
use tokio_tungstenite::tungstenite::Message as TungMsg;
use web_transport_proto::{
    ConnectRequest, ConnectResponse, Frame, Http3CapsuleReader, Settings, StreamUni, VarInt, http,
};

use crate::auth::constant_time_eq;
use crate::streams::of_a_player;

/// HTTP/3 ALPN.
const ALPN: &[u8] = b"h3";
/// HTTP/3 `H3_NO_ERROR`.
const NO_ERROR: quinn::VarInt = quinn::VarInt::from_u32(0x100);
/// Datagram ping/pong opcode used by the UDP smoke test and keepalive.
pub const OPCODE_HERE: u8 = 0x0B;
/// Selkies WebSocket binary opcodes.
const OPCODE_VIDEO: u8 = 0x00;
const OPCODE_AUDIO: u8 = 0x01;
const OPCODE_JPEG: u8 = 0x02;
const OPCODE_PADDING: u8 = 0x03;

/// Certificate validity window (13 days total, strictly under the 14-day browser cap).
const CERT_BACKDATE: Duration = Duration::from_secs(24 * 3600);
const CERT_FORWARD: Duration = Duration::from_secs(12 * 24 * 3600);
const CERT_RENEW_EVERY: Duration = Duration::from_secs(24 * 3600);
const CERT_OVERLAP: Duration = Duration::from_secs(60);

/// Ticket lifetime and capacity.
const TICKET_LIFE: Duration = Duration::from_secs(30);
const TICKETS_MAX: usize = 256;
/// Maximum handshake duration before a connection becomes a session.
const HANDSHAKE_TIME: Duration = Duration::from_secs(5);
/// Maximum duration of a UDP smoke-test probe session.
const PROBE_MAX_LIFE: Duration = Duration::from_secs(5);
/// Idle timeout and keepalive for live sessions.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_ALIVE: Duration = Duration::from_secs(2);
/// Maximum control message length accepted from clients.
const CONTROL_MAX: usize = 256 * 1024;
/// Maximum number of recent bulk frames kept for `WT_AGAIN` shard resends.
const KEPT_FRAMES: usize = 48;
/// Delay before sending `Kind::Quiet` once no new bulk frame arrives.
const QUIET_IDLE: Duration = Duration::from_millis(30);

/// JSON offer returned by `POST /api/.../webtransport` and `POST /api/webtransport/probe`.
#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    /// Explicit UDP port if configured separately from the HTTPS/HTTP port; `None` means use the
    /// page's own port.
    pub port: Option<u16>,
    /// Lowercase hex SHA-256 hashes of certificates the server may present.
    pub hashes: Vec<String>,
    /// One-time base64url ticket for the WebTransport CONNECT path.
    pub ticket: String,
}

/// What a one-time ticket authorizes when presented on the QUIC listener.
pub enum TicketKind {
    /// Lightweight UDP datagram echo probe (`0x0B` pings).
    Probe,
    /// Live media stream bridged to an `emuserver-session` Unix socket (`/api/websockets`).
    Session {
        /// Path to the session's private Unix domain socket.
        socket: PathBuf,
        /// Optional room membership liveness watch (closes session when sender drops).
        here: Option<watch::Receiver<()>>,
    },
}

/// Companion liveness handle held by a session and optionally watched via `/line` WebSocket.
#[derive(Default)]
pub struct Line {
    cut: Notify,
    ended: std::sync::atomic::AtomicBool,
}

impl Line {
    fn kill(&self) {
        self.ended.store(true, std::sync::atomic::Ordering::Release);
        self.cut.notify_waiters();
    }

    async fn killed(&self) {
        if self.ended.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        self.cut.notified().await;
    }
}

struct SwappableCert {
    current: RwLock<Arc<CertifiedKey>>,
}

impl SwappableCert {
    fn new(key: CertifiedKey) -> Self {
        Self {
            current: RwLock::new(Arc::new(key)),
        }
    }

    fn swap(&self, key: CertifiedKey) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(key);
    }
}

impl std::fmt::Debug for SwappableCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwappableCert").finish()
    }
}

impl ResolvesServerCert for SwappableCert {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(
            &self.current.read().unwrap_or_else(PoisonError::into_inner),
        ))
    }
}

#[derive(Clone, Copy)]
struct Pinned {
    hash: [u8; 32],
    from: SystemTime,
    until: SystemTime,
}

struct CertKnown {
    served: Pinned,
    next: Option<(CertifiedKey, Pinned)>,
    before: Option<(Pinned, SystemTime)>,
}

struct Certificates {
    resolver: Arc<SwappableCert>,
    known: Mutex<CertKnown>,
}

impl Certificates {
    fn new() -> Result<Self, String> {
        let (key, served) = issue_cert(SystemTime::now())?;
        Ok(Self {
            resolver: Arc::new(SwappableCert::new(key)),
            known: Mutex::new(CertKnown {
                served,
                next: None,
                before: None,
            }),
        })
    }

    fn hashes(&self) -> Result<Vec<String>, String> {
        let now = SystemTime::now();
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = known.served.until <= now;
        let ready = |(_, p): &(CertifiedKey, Pinned)| {
            now >= p.from.checked_add(CERT_OVERLAP).unwrap_or(now)
        };
        if let Some((key, next)) = known.next.take_if(|n| expired || ready(n)) {
            self.resolver.swap(key);
            known.before = Some((known.served, now + CERT_OVERLAP));
            known.served = next;
        }
        if known.served.until <= now {
            let (key, fresh) = issue_cert(now)?;
            self.resolver.swap(key);
            known.served = fresh;
        } else if known.next.is_none()
            && now
                >= known
                    .served
                    .from
                    .checked_add(CERT_RENEW_EVERY)
                    .unwrap_or(now)
        {
            known.next = Some(issue_cert(now)?);
        }
        known.before = known
            .before
            .filter(|(p, told)| p.until > now && *told > now);
        let hex = |p: Pinned| {
            p.hash
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let all = [
            known.before.map(|(p, _)| p),
            Some(known.served),
            known.next.as_ref().map(|(_, p)| *p),
        ];
        Ok(all.into_iter().flatten().map(hex).collect())
    }
}

fn issue_cert(now: SystemTime) -> Result<(CertifiedKey, Pinned), String> {
    let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("ECDSA keygen failed: {e}"))?;
    let mut params = CertificateParams::new(vec!["localhost".into()])
        .map_err(|e| format!("cert params failed: {e}"))?;
    params.not_before = (now - CERT_BACKDATE).into();
    params.not_after = (now + CERT_FORWARD).into();
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    let mut serial = [0u8; 16];
    let _ = getrandom::fill(&mut serial);
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign failed: {e}"))?;
    let der = cert.der().clone();
    let hash: [u8; 32] = Sha256::digest(der.as_ref()).into();

    #[expect(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let key_der = PrivateKeyDer::try_from(key_pair.serialize_der())
        .map_err(|e| format!("key der failed: {e}"))?;
    let signing_key = provider
        .key_provider
        .load_private_key(key_der)
        .map_err(|e| format!("load private key failed: {e}"))?;
    let certified = CertifiedKey::new(vec![der], signing_key);
    let pinned = Pinned {
        hash,
        from: now,
        until: now + CERT_FORWARD,
    };
    Ok((certified, pinned))
}

struct Ticket {
    secret: [u8; 32],
    issued: Instant,
    kind: TicketKind,
    line: Arc<Line>,
}

#[derive(Default)]
struct Tickets {
    waiting: Mutex<VecDeque<Ticket>>,
    lines: Mutex<Vec<([u8; 32], Weak<Line>)>>,
}

impl Tickets {
    fn issue(&self, kind: TicketKind) -> Result<String, String> {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|e| format!("random ticket failed: {e}"))?;
        let now = Instant::now();
        let line = Arc::new(Line::default());
        let register_line = matches!(kind, TicketKind::Session { .. });
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.retain(|t| now.saturating_duration_since(t.issued) < TICKET_LIFE);
            if waiting.len() >= TICKETS_MAX {
                waiting.pop_front();
            }
            waiting.push_back(Ticket {
                secret,
                issued: now,
                kind,
                line: Arc::clone(&line),
            });
        }
        if register_line {
            let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
            lines.retain(|(_, w)| w.strong_count() > 0);
            lines.push((secret, Arc::downgrade(&line)));
        }
        Ok(URL_SAFE_NO_PAD.encode(secret))
    }

    fn take(&self, text: &str) -> Option<(TicketKind, Arc<Line>)> {
        let secret = URL_SAFE_NO_PAD.decode(text).ok()?;
        let now = Instant::now();
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let idx = waiting
            .iter()
            .position(|t| constant_time_eq(&t.secret, &secret))?;
        let ticket = waiting.remove(idx)?;
        (now.saturating_duration_since(ticket.issued) < TICKET_LIFE)
            .then_some((ticket.kind, ticket.line))
    }

    fn line(&self, text: &str) -> Option<Arc<Line>> {
        let secret = URL_SAFE_NO_PAD.decode(text).ok()?;
        let now = Instant::now();
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.retain(|t| now.saturating_duration_since(t.issued) < TICKET_LIFE);
        }
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, weak) = lines.iter().find(|(s, _)| constant_time_eq(s, &secret))?;
        weak.upgrade()
    }
}

/// Shared WebTransport UDP server attached to `AppState`.
pub struct WebTransport {
    certs: Arc<Certificates>,
    tickets: Arc<Tickets>,
    /// Explicitly advertised UDP port (`None` means same port as HTTPS/HTTP).
    advertised_port: Option<u16>,
    /// Bound local UDP port (useful for tests and logging).
    #[cfg(test)]
    bound_port: u16,
    _endpoints: Vec<Endpoint>,
}

impl WebTransport {
    /// Binds the QUIC/HTTP/3 WebTransport listener on `bind_addr`.
    ///
    /// When `explicit_port` is `Some(p)`, offers advertise `port: Some(p)`; otherwise offers
    /// advertise `port: None` so clients reuse the HTTPS/HTTP port they loaded the page from.
    pub fn bind(bind_addr: SocketAddr, explicit_port: Option<u16>) -> Result<Arc<Self>, String> {
        let certs = Arc::new(Certificates::new()?);
        let tickets = Arc::new(Tickets::default());
        let server_cfg = server_config(&certs)?;

        let mut addrs = vec![bind_addr];
        if matches!(
            bind_addr.ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST | Ipv4Addr::UNSPECIFIED)
        ) && bind_addr.port() != 0
        {
            addrs.push(SocketAddr::new(
                IpAddr::V6(Ipv6Addr::LOCALHOST),
                bind_addr.port(),
            ));
        }

        let mut endpoints = Vec::new();
        #[cfg(test)]
        let mut bound_port = bind_addr.port();
        for (idx, addr) in addrs.into_iter().enumerate() {
            match UdpSocket::bind(addr) {
                Ok(sock) => {
                    #[cfg(test)]
                    {
                        let local = sock.local_addr().map_err(|e| format!("local_addr: {e}"))?;
                        if idx == 0 {
                            bound_port = local.port();
                        }
                    }
                    let endpoint = Endpoint::new(
                        quinn::EndpointConfig::default(),
                        Some(server_cfg.clone()),
                        sock,
                        Arc::new(quinn::TokioRuntime),
                    )
                    .map_err(|e| format!("quinn endpoint on {addr}: {e}"))?;
                    endpoints.push(endpoint);
                }
                Err(e) if idx > 0 => {
                    log::debug!("optional IPv6 WebTransport bind on {addr} skipped: {e}");
                }
                Err(e) => return Err(format!("bind UDP {addr}: {e}")),
            }
        }

        let wt = Arc::new(Self {
            certs,
            tickets,
            advertised_port: explicit_port,
            #[cfg(test)]
            bound_port,
            _endpoints: endpoints.clone(),
        });

        for endpoint in endpoints {
            let wt_ref = Arc::clone(&wt);
            tokio::spawn(async move {
                while let Some(incoming) = endpoint.accept().await {
                    let wt_conn = Arc::clone(&wt_ref);
                    tokio::spawn(async move {
                        wt_conn.handle_incoming(incoming).await;
                    });
                }
            });
        }

        Ok(wt)
    }

    /// Actual local UDP port the listener bound to.
    #[cfg(test)]
    #[must_use]
    pub fn bound_port(&self) -> u16 {
        self.bound_port
    }

    /// Issues a one-time WebTransport offer for a probe or a live stream session.
    pub fn offer(&self, kind: TicketKind) -> Result<Offer, String> {
        let hashes = self.certs.hashes()?;
        let ticket = self.tickets.issue(kind)?;
        Ok(Offer {
            port: self.advertised_port,
            hashes,
            ticket,
        })
    }

    /// Returns `true` if `ticket` matches a live WebTransport session or pending offer.
    #[must_use]
    pub fn has_line(&self, ticket: &str) -> bool {
        self.tickets.line(ticket).is_some()
    }

    /// Attaches a companion `/line` WebSocket to a ticket's session so closing the socket ends the
    /// QUIC session promptly.
    pub async fn watch_line(&self, ticket: &str, mut ws: WebSocket) {
        let Some(line) = self.tickets.line(ticket) else {
            return;
        };
        tokio::select! {
            _ = async {
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(msg, axum::extract::ws::Message::Close(_)) {
                        break;
                    }
                }
            } => {
                line.kill();
            }
            () = line.killed() => {
                let _ = ws.close().await;
            }
        }
    }

    async fn handle_incoming(&self, incoming: quinn::Incoming) {
        let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIME, incoming).await else {
            return;
        };
        let Ok(Ok(req)) = tokio::time::timeout(HANDSHAKE_TIME, read_connect(conn.clone())).await
        else {
            conn.close(NO_ERROR, b"");
            return;
        };
        let ticket_str = req.path.trim_start_matches('/');
        let Some((kind, line)) = self.tickets.take(ticket_str) else {
            refuse_connect(req, http::StatusCode::FORBIDDEN).await;
            return;
        };
        let Ok(session) = accept_connect(req).await else {
            return;
        };
        match kind {
            TicketKind::Probe => run_probe(session).await,
            TicketKind::Session { socket, here } => {
                run_session_bridge(session, socket, here, line).await;
            }
        }
    }
}

fn server_config(certs: &Arc<Certificates>) -> Result<quinn::ServerConfig, String> {
    #[expect(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS 1.3 server config failed: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::clone(&certs.resolver) as Arc<dyn ResolvesServerCert>);
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let quic_tls = QuicServerConfig::try_from(tls)
        .map_err(|e| format!("QUIC server TLS config failed: {e}"))?;
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_uni_streams(8u32.into())
        .max_concurrent_bidi_streams(2u32.into())
        .stream_receive_window((4u32 * 1024 * 1024).into())
        .datagram_receive_buffer_size(Some(64 * 1024))
        .datagram_send_buffer_size(256 * 1024)
        .send_fairness(false)
        .mtu_discovery_config(None)
        .initial_rtt(Duration::from_millis(100))
        .keep_alive_interval(Some(KEEP_ALIVE))
        .max_idle_timeout(quinn::IdleTimeout::try_from(IDLE_TIMEOUT).ok());
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_tls));
    cfg.transport_config(Arc::new(transport));
    Ok(cfg)
}

struct PendingRequest {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    control: (SendStream, RecvStream),
    path: String,
}

struct OpenSession {
    conn: Connection,
    id: VarInt,
    connect: (SendStream, Http3CapsuleReader<RecvStream>),
    _control: (SendStream, RecvStream),
    dgram_prefix: Bytes,
    uni_prefix: Bytes,
}

async fn read_connect(conn: Connection) -> Result<PendingRequest, String> {
    let ours = async {
        let mut settings = Settings::default();
        settings.enable_webtransport(1);
        let mut send = conn.open_uni().await.map_err(|e| e.to_string())?;
        settings.write(&mut send).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(send)
    };
    let theirs = async {
        let mut recv = conn.accept_uni().await.map_err(|e| e.to_string())?;
        let settings = Settings::read(&mut recv).await.map_err(|e| e.to_string())?;
        if settings.supports_webtransport() == 0 {
            return Err("peer does not support WebTransport".into());
        }
        Ok::<_, String>(recv)
    };
    let control = tokio::try_join!(ours, theirs)?;
    let (send, mut recv) = conn.accept_bi().await.map_err(|e| e.to_string())?;
    let req = ConnectRequest::read(&mut recv)
        .await
        .map_err(|e| e.to_string())?;
    Ok(PendingRequest {
        path: req.url.path().to_owned(),
        conn,
        send,
        recv,
        control,
    })
}

async fn refuse_connect(mut req: PendingRequest, status: http::StatusCode) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        if ConnectResponse::new(status)
            .write(&mut req.send)
            .await
            .is_ok()
        {
            let _ = req.send.finish();
            let _ = req.send.stopped().await;
        }
    })
    .await;
    req.conn.close(NO_ERROR, b"");
}

async fn accept_connect(mut req: PendingRequest) -> Result<OpenSession, String> {
    ConnectResponse::new(http::StatusCode::OK)
        .write(&mut req.send)
        .await
        .map_err(|e| e.to_string())?;
    let id = VarInt::try_from(quinn::VarInt::from(req.send.id()).into_inner())
        .map_err(|e| e.to_string())?;
    let mut uni_prefix = BytesMut::new();
    StreamUni::WEBTRANSPORT.encode(&mut uni_prefix);
    id.encode(&mut uni_prefix);
    let mut dgram_prefix = BytesMut::new();
    VarInt::try_from(id.into_inner() / 4)
        .map_err(|e| e.to_string())?
        .encode(&mut dgram_prefix);
    Ok(OpenSession {
        conn: req.conn,
        id,
        connect: (req.send, Http3CapsuleReader::new(req.recv)),
        _control: req.control,
        dgram_prefix: dgram_prefix.freeze(),
        uni_prefix: uni_prefix.freeze(),
    })
}

async fn session_ended(connect: &mut Http3CapsuleReader<RecvStream>) {
    while let Ok(Some(capsule)) = connect.read().await {
        if matches!(
            capsule,
            web_transport_proto::Capsule::CloseWebTransportSession { .. }
        ) {
            break;
        }
    }
}

/// Echoes `0x0B` datagrams back for the UDP smoke test.
async fn run_probe(mut session: OpenSession) {
    let mut pong = BytesMut::with_capacity(session.dgram_prefix.len() + 1);
    pong.put_slice(&session.dgram_prefix);
    pong.put_u8(OPCODE_HERE);
    let pong = pong.freeze();
    let ended = session_ended(&mut session.connect.1);
    tokio::pin!(ended);

    let _ = tokio::time::timeout(PROBE_MAX_LIFE, async {
        loop {
            tokio::select! {
                dgram = session.conn.read_datagram() => {
                    match dgram {
                        Ok(bytes) => {
                            if bytes.starts_with(&session.dgram_prefix)
                                && bytes.get(session.dgram_prefix.len()) == Some(&OPCODE_HERE)
                            {
                                let _ = session.conn.send_datagram(pong.clone());
                            }
                        }
                        Err(_) => break,
                    }
                }
                () = &mut ended => break,
            }
        }
    })
    .await;
    session.conn.close(NO_ERROR, b"");
}

struct KeptFrame {
    number: u32,
    shards: Vec<Bytes>,
}

async fn write_framed(
    send: &mut SendStream,
    kind: Kind,
    mark: u32,
    payload: &[u8],
) -> Result<(), String> {
    let head = header(kind, payload.len() as u32, mark);
    send.write_all(&head).await.map_err(|e| e.to_string())?;
    if !payload.is_empty() {
        send.write_all(payload).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn send_uni_bulk(
    conn: &Connection,
    uni_prefix: &[u8],
    lane: u8,
    number: u32,
    controls: u32,
    data: &[u8],
) -> Result<(), String> {
    let mut stream = conn.open_uni().await.map_err(|e| e.to_string())?;
    let head = lane_header(lane, number, controls);
    stream
        .write_all(uni_prefix)
        .await
        .map_err(|e| e.to_string())?;
    stream.write_all(&head).await.map_err(|e| e.to_string())?;
    stream.write_all(data).await.map_err(|e| e.to_string())?;
    stream.finish().map_err(|e| e.to_string())?;
    Ok(())
}

/// Bridges one authenticated WebTransport session to an `emuserver-session` Unix socket
/// (`/api/websockets`) using Selkies' WebTransport wire protocol.
async fn run_session_bridge(
    mut session: OpenSession,
    sock_path: PathBuf,
    mut here: Option<watch::Receiver<()>>,
    line: Arc<Line>,
) {
    // Wait for the client's bidirectional control stream (and answer datagram trial pings while
    // waiting, since clients run their 8-ping UDP trial before opening the control stream).
    let mut pong = BytesMut::with_capacity(session.dgram_prefix.len() + 1);
    pong.put_slice(&session.dgram_prefix);
    pong.put_u8(OPCODE_HERE);
    let pong = pong.freeze();

    let ctrl = tokio::time::timeout(HANDSHAKE_TIME, async {
        loop {
            tokio::select! {
                bi = session.conn.accept_bi() => {
                    let (send, mut recv) = bi.map_err(|e| e.to_string())?;
                    let frame = VarInt::read(&mut recv).await.map_err(|e| e.to_string())?;
                    if Frame(frame) != Frame::WEBTRANSPORT {
                        continue;
                    }
                    let sid = VarInt::read(&mut recv).await.map_err(|e| e.to_string())?;
                    if sid != session.id {
                        continue;
                    }
                    return Ok::<_, String>((send, recv));
                }
                dgram = session.conn.read_datagram() => {
                    match dgram {
                        Ok(bytes) => {
                            if bytes.starts_with(&session.dgram_prefix)
                                && bytes.get(session.dgram_prefix.len()) == Some(&OPCODE_HERE)
                            {
                                let _ = session.conn.send_datagram(pong.clone());
                            }
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                }
                () = line.killed() => return Err("line closed".into()),
            }
        }
    })
    .await;

    let Ok(Ok((mut ctrl_send, mut ctrl_recv))) = ctrl else {
        line.kill();
        session.conn.close(NO_ERROR, b"");
        return;
    };

    // Connect upstream to `emuserver-session`'s `/api/websockets` over its private Unix socket.
    let Ok(unix) = UnixStream::connect(&sock_path).await else {
        line.kill();
        session.conn.close(NO_ERROR, b"");
        return;
    };
    let Ok(req) = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        "ws://localhost/api/websockets",
    ) else {
        line.kill();
        session.conn.close(NO_ERROR, b"");
        return;
    };
    let Ok((upstream_ws, _)) = tokio_tungstenite::client_async(req, unix).await else {
        line.kill();
        session.conn.close(NO_ERROR, b"");
        return;
    };
    let (mut u_sink, mut u_stream) = upstream_ws.split();

    let mut ctrl_reader = FrameReader::new(CONTROL_MAX);
    let mut ctrl_buf = vec![0u8; 8192];
    let mut bulks: u32 = 0;
    let mut controls: u32 = 0;
    let mut quiet_sent: u32 = 0;
    let mut last_bulk_at = Instant::now();
    let mut kept: VecDeque<KeptFrame> = VecDeque::with_capacity(KEPT_FRAMES);
    let mut spare = Spare::new(Instant::now());
    let mut sent_shards: u64 = 0;
    let mut resent_shards: u64 = 0;
    let mut quiet_tick = tokio::time::interval(QUIET_IDLE);

    let room_gone = async {
        match &mut here {
            Some(rx) => while rx.changed().await.is_ok() {},
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(room_gone);
    let ended = session_ended(&mut session.connect.1);
    tokio::pin!(ended);

    'bridge: loop {
        tokio::select! {
            () = &mut room_gone => break 'bridge,
            () = line.killed() => break 'bridge,
            () = &mut ended => break 'bridge,
            dgram = session.conn.read_datagram() => {
                match dgram {
                    Ok(bytes) => {
                        if bytes.starts_with(&session.dgram_prefix)
                            && bytes.get(session.dgram_prefix.len()) == Some(&OPCODE_HERE)
                        {
                            let _ = session.conn.send_datagram(pong.clone());
                        }
                    }
                    Err(_) => break 'bridge,
                }
            }
            read = ctrl_recv.read(&mut ctrl_buf) => {
                match read {
                    Ok(Some(n)) => {
                        ctrl_reader.push(&ctrl_buf[..n]);
                        loop {
                            match ctrl_reader.message() {
                                Ok(Some(Framed { kind, mark, data })) => {
                                    // Client reports how many bulk frames it already delivered.
                                    kept.retain(|f| (f.number.wrapping_sub(mark) as i32) >= 0);

                                    match kind {
                                        Kind::Text => {
                                            if let Ok(text) = std::str::from_utf8(&data)
                                                && of_a_player(text)
                                                && u_sink.send(TungMsg::Text(text.to_owned().into())).await.is_err()
                                            {
                                                break 'bridge;
                                            }
                                        }
                                        Kind::Ping => {
                                            if write_framed(&mut ctrl_send, Kind::Pong, 0, &data).await.is_err() {
                                                break 'bridge;
                                            }
                                        }
                                        Kind::Pong => {}
                                        Kind::Again => {
                                            if let Some((num, places)) = frame::again(&data)
                                                && let Some(entry) = kept.iter().find(|f| f.number == num)
                                            {
                                                let now = Instant::now();
                                                let mut count = 0usize;
                                                if places.is_empty() {
                                                    for shard in &entry.shards {
                                                        let _ = session.conn.send_datagram(shard.clone());
                                                        count += 1;
                                                    }
                                                } else {
                                                    for &[blk, pos] in places {
                                                        if let Some(shard) = entry.shards.iter().find(|s| {
                                                            let off = session.dgram_prefix.len() + PLACE_AT;
                                                            s.get(off..off + 2) == Some(&[blk, pos])
                                                        }) {
                                                            let _ = session.conn.send_datagram(shard.clone());
                                                            count += 1;
                                                        }
                                                    }
                                                }
                                                if count > 0 {
                                                    resent_shards += count as u64;
                                                    spare.asked(count, now);
                                                }
                                            }
                                        }
                                        Kind::Close => {
                                            let _ = u_sink.send(TungMsg::Close(None)).await;
                                            break 'bridge;
                                        }
                                        Kind::Binary | Kind::Quiet => {}
                                    }
                                }
                                Ok(None) => break,
                                Err(_) => break 'bridge,
                            }
                        }
                    }
                    Ok(None) | Err(_) => break 'bridge,
                }
            }
            upstream = u_stream.next() => {
                match upstream {
                    Some(Ok(TungMsg::Text(text))) => {
                        let s = text.as_str();
                        let mark = if s.starts_with("_ping,") || s.starts_with("_pong,") {
                            0
                        } else {
                            bulks
                        };
                        controls = controls.wrapping_add(1);
                        if write_framed(&mut ctrl_send, Kind::Text, mark, s.as_bytes()).await.is_err() {
                            break 'bridge;
                        }
                    }
                    Some(Ok(TungMsg::Binary(data))) => {
                        let Some(&opcode) = data.first() else { continue };
                        if opcode == OPCODE_AUDIO {
                            let mut dgram = BytesMut::with_capacity(session.dgram_prefix.len() + data.len());
                            dgram.put_slice(&session.dgram_prefix);
                            dgram.put_slice(&data);
                            let dgram = dgram.freeze();
                            let max_dgram = session.conn.max_datagram_size().unwrap_or(0);
                            if dgram.len() <= max_dgram {
                                let _ = session.conn.send_datagram(dgram);
                            } else {
                                let _ = send_uni_bulk(
                                    &session.conn,
                                    &session.uni_prefix,
                                    LANE_LOOSE,
                                    0,
                                    0,
                                    &data,
                                )
                                .await;
                            }
                        } else if matches!(opcode, OPCODE_VIDEO | OPCODE_JPEG | OPCODE_PADDING) {
                            let num = bulks;
                            bulks = bulks.wrapping_add(1);
                            last_bulk_at = Instant::now();
                            let max_dgram = session.conn.max_datagram_size().unwrap_or(0);
                            let payload_room = max_dgram.saturating_sub(session.dgram_prefix.len() + SHARD_HEADER);
                            if payload_room >= 256 {
                                let loss = if sent_shards > 50 {
                                    (resent_shards as f64 / sent_shards as f64).min(0.25)
                                } else {
                                    0.0
                                };
                                let extra = spare.shards(last_bulk_at);
                                let head = Head {
                                    number: num,
                                    controls,
                                    round_trip: session.conn.rtt(),
                                };
                                let payload = Bytes::copy_from_slice(&data);
                                let built = shards(
                                    &session.dgram_prefix,
                                    head,
                                    &payload,
                                    payload_room,
                                    loss,
                                    extra,
                                );
                                for shard in &built {
                                    let _ = session.conn.send_datagram(shard.clone());
                                }
                                sent_shards += built.len() as u64;
                                if kept.len() >= KEPT_FRAMES {
                                    kept.pop_front();
                                }
                                kept.push_back(KeptFrame { number: num, shards: built });
                            } else if send_uni_bulk(
                                &session.conn,
                                &session.uni_prefix,
                                LANE_BULK,
                                num,
                                controls,
                                &data,
                            )
                            .await
                            .is_err()
                            {
                                break 'bridge;
                            }
                        } else {
                            controls = controls.wrapping_add(1);
                            if write_framed(&mut ctrl_send, Kind::Binary, bulks, &data).await.is_err() {
                                break 'bridge;
                            }
                        }
                    }
                    Some(Ok(TungMsg::Ping(p))) => {
                        let _ = u_sink.send(TungMsg::Pong(p)).await;
                    }
                    Some(Ok(TungMsg::Pong(_) | TungMsg::Frame(_))) => {}
                    Some(Ok(TungMsg::Close(_))) | Some(Err(_)) | None => {
                        let _ = write_framed(&mut ctrl_send, Kind::Close, bulks, &1000u16.to_be_bytes()).await;
                        break 'bridge;
                    }
                }
            }
            _ = quiet_tick.tick() => {
                if quiet_sent != bulks && last_bulk_at.elapsed() >= QUIET_IDLE {
                    quiet_sent = bulks;
                    if write_framed(&mut ctrl_send, Kind::Quiet, bulks, &[]).await.is_err() {
                        break 'bridge;
                    }
                }
            }
        }
    }

    line.kill();
    let _ = ctrl_send.finish();
    session.conn.close(NO_ERROR, b"");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn certificate_hashes_are_valid_sha256_hex() {
        let certs = Certificates::new().expect("cert generation");
        let hashes = certs.hashes().expect("hashes");
        assert_eq!(hashes.len(), 1);
        assert_eq!(hashes[0].len(), 64);
        assert!(hashes[0].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[tokio::test]
    async fn tickets_are_single_use() {
        let tickets = Tickets::default();
        let t = tickets.issue(TicketKind::Probe).expect("ticket");
        assert!(tickets.take(&t).is_some());
        assert!(tickets.take(&t).is_none());
    }

    #[tokio::test]
    async fn loopback_probe_echoes_datagrams_end_to_end() {
        let wt =
            WebTransport::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None).expect("bind wt");
        let port = wt.bound_port();
        let offer = wt.offer(TicketKind::Probe).expect("offer");

        // Build a matching client offer and exercise QUIC + HTTP/3 CONNECT + 0x0B datagrams.
        let client_cfg = {
            #[expect(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            #[derive(Debug)]
            struct Pin([u8; 32], Arc<rustls::crypto::CryptoProvider>);
            impl rustls::client::danger::ServerCertVerifier for Pin {
                fn verify_server_cert(
                    &self,
                    end: &rustls::pki_types::CertificateDer<'_>,
                    _: &[rustls::pki_types::CertificateDer<'_>],
                    _: &rustls::pki_types::ServerName<'_>,
                    _: &[u8],
                    _: rustls::pki_types::UnixTime,
                ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error>
                {
                    let h: [u8; 32] = Sha256::digest(end.as_ref()).into();
                    if h == self.0 {
                        Ok(rustls::client::danger::ServerCertVerified::assertion())
                    } else {
                        Err(rustls::Error::General("mismatch".into()))
                    }
                }
                fn verify_tls12_signature(
                    &self,
                    _: &[u8],
                    _: &rustls::pki_types::CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    Err(rustls::Error::General("tls13".into()))
                }
                fn verify_tls13_signature(
                    &self,
                    msg: &[u8],
                    cert: &rustls::pki_types::CertificateDer<'_>,
                    dss: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    rustls::crypto::verify_tls13_signature(
                        msg,
                        cert,
                        dss,
                        &self.1.signature_verification_algorithms,
                    )
                }
                fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                    self.1.signature_verification_algorithms.supported_schemes()
                }
            }
            let mut pin = [0u8; 32];
            for (i, b) in pin.iter_mut().enumerate() {
                *b = u8::from_str_radix(&offer.hashes[0][i * 2..i * 2 + 2], 16).unwrap();
            }
            let mut tls = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pin(pin, provider)))
                .with_no_client_auth();
            tls.alpn_protocols = vec![ALPN.to_vec()];
            let qt = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
            let mut c = quinn::ClientConfig::new(Arc::new(qt));
            let mut tc = quinn::TransportConfig::default();
            tc.datagram_receive_buffer_size(Some(65536));
            c.transport_config(Arc::new(tc));
            c
        };

        let ep = Endpoint::client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let conn = ep
            .connect_with(
                client_cfg,
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                "localhost",
            )
            .unwrap()
            .await
            .expect("quic connect");
        let mut settings = Settings::default();
        settings.enable_webtransport(1);
        let mut s_out = conn.open_uni().await.unwrap();
        settings.write(&mut s_out).await.unwrap();
        let mut s_in = conn.accept_uni().await.unwrap();
        let peer = Settings::read(&mut s_in).await.unwrap();
        assert!(peer.supports_webtransport() > 0);

        let (mut c_send, mut c_recv) = conn.open_bi().await.unwrap();
        let url: url::Url = format!("https://localhost:{port}/{}", offer.ticket)
            .parse()
            .unwrap();
        ConnectRequest::new(url).write(&mut c_send).await.unwrap();
        let resp = ConnectResponse::read(&mut c_recv).await.unwrap();
        assert_eq!(resp.status, http::StatusCode::OK);

        let sid = VarInt::try_from(quinn::VarInt::from(c_send.id()).into_inner()).unwrap();
        let mut ping = BytesMut::new();
        VarInt::try_from(sid.into_inner() / 4)
            .unwrap()
            .encode(&mut ping);
        let prefix_len = ping.len();
        ping.put_u8(OPCODE_HERE);
        let ping = ping.freeze();

        for _ in 0..8 {
            conn.send_datagram(ping.clone()).unwrap();
        }
        let mut got = 0;
        for _ in 0..5 {
            let reply = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram())
                .await
                .expect("echo timeout")
                .expect("echo dgram");
            assert_eq!(reply.get(prefix_len), Some(&OPCODE_HERE));
            got += 1;
        }
        assert_eq!(got, 5);
        conn.close(NO_ERROR, b"");
    }

    #[tokio::test]
    async fn session_bridge_carries_text_audio_and_sharded_video_end_to_end() {
        use axum::Router;
        use axum::extract::ws::Message as AxumWsMsg;
        use axum::routing::get;

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("mock-session.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("unix bind");

        let video_payload: Vec<u8> = {
            let mut v = vec![OPCODE_VIDEO; 12_000];
            for (i, b) in v.iter_mut().enumerate().skip(1) {
                *b = (i.wrapping_mul(37) & 0xff) as u8;
            }
            v
        };
        let audio_payload: Vec<u8> = vec![OPCODE_AUDIO, 0x00, 0xaa, 0xbb, 0xcc, 0xdd];
        let vid_clone = video_payload.clone();
        let aud_clone = audio_payload.clone();

        let mock_app = Router::new().route(
            "/api/websockets",
            get(move |ws: axum::extract::ws::WebSocketUpgrade| {
                let vid = vid_clone.clone();
                let aud = aud_clone.clone();
                async move {
                    ws.on_upgrade(move |mut sock| async move {
                        let mut saw_start = false;
                        while let Some(Ok(msg)) = sock.next().await {
                            if let AxumWsMsg::Text(t) = msg
                                && t.as_str() == "START_VIDEO"
                            {
                                saw_start = true;
                                break;
                            }
                        }
                        assert!(saw_start);
                        let _ = sock.send(AxumWsMsg::Text("_ping,42".into())).await;
                        let _ = sock.send(AxumWsMsg::Binary(aud.into())).await;
                        let _ = sock.send(AxumWsMsg::Binary(vid.into())).await;
                        let _ = sock.send(AxumWsMsg::Text("VIDEO_READY".into())).await;
                        // Keep socket open briefly while client reads.
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    })
                }
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let wt =
            WebTransport::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None).expect("bind wt");
        let port = wt.bound_port();
        let offer = wt
            .offer(TicketKind::Session {
                socket: sock_path.clone(),
                here: None,
            })
            .expect("offer");

        // Connect using the exact wire protocol of the native/web client.
        let client_cfg = {
            #[expect(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            #[derive(Debug)]
            struct Pin([u8; 32], Arc<rustls::crypto::CryptoProvider>);
            impl rustls::client::danger::ServerCertVerifier for Pin {
                fn verify_server_cert(
                    &self,
                    end: &rustls::pki_types::CertificateDer<'_>,
                    _: &[rustls::pki_types::CertificateDer<'_>],
                    _: &rustls::pki_types::ServerName<'_>,
                    _: &[u8],
                    _: rustls::pki_types::UnixTime,
                ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error>
                {
                    let h: [u8; 32] = Sha256::digest(end.as_ref()).into();
                    if h == self.0 {
                        Ok(rustls::client::danger::ServerCertVerified::assertion())
                    } else {
                        Err(rustls::Error::General("mismatch".into()))
                    }
                }
                fn verify_tls12_signature(
                    &self,
                    _: &[u8],
                    _: &rustls::pki_types::CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    Err(rustls::Error::General("tls13".into()))
                }
                fn verify_tls13_signature(
                    &self,
                    msg: &[u8],
                    cert: &rustls::pki_types::CertificateDer<'_>,
                    dss: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    rustls::crypto::verify_tls13_signature(
                        msg,
                        cert,
                        dss,
                        &self.1.signature_verification_algorithms,
                    )
                }
                fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                    self.1.signature_verification_algorithms.supported_schemes()
                }
            }
            let mut pin = [0u8; 32];
            for (i, b) in pin.iter_mut().enumerate() {
                *b = u8::from_str_radix(&offer.hashes[0][i * 2..i * 2 + 2], 16).unwrap();
            }
            let mut tls = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pin(pin, provider)))
                .with_no_client_auth();
            tls.alpn_protocols = vec![ALPN.to_vec()];
            let qt = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
            let mut c = quinn::ClientConfig::new(Arc::new(qt));
            let mut tc = quinn::TransportConfig::default();
            tc.datagram_receive_buffer_size(Some(2 * 1024 * 1024));
            c.transport_config(Arc::new(tc));
            c
        };

        let ep = Endpoint::client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let conn = ep
            .connect_with(
                client_cfg,
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                "localhost",
            )
            .unwrap()
            .await
            .expect("quic connect");
        let mut settings = Settings::default();
        settings.enable_webtransport(1);
        let mut s_out = conn.open_uni().await.unwrap();
        settings.write(&mut s_out).await.unwrap();
        let mut s_in = conn.accept_uni().await.unwrap();
        let _ = Settings::read(&mut s_in).await.unwrap();

        let (mut c_send, mut c_recv) = conn.open_bi().await.unwrap();
        let url: url::Url = format!("https://localhost:{port}/{}", offer.ticket)
            .parse()
            .unwrap();
        ConnectRequest::new(url).write(&mut c_send).await.unwrap();
        let resp = ConnectResponse::read(&mut c_recv).await.unwrap();
        assert_eq!(resp.status, http::StatusCode::OK);
        let sid = VarInt::try_from(quinn::VarInt::from(c_send.id()).into_inner()).unwrap();

        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await.unwrap();
        let mut bi_head = BytesMut::new();
        Frame::WEBTRANSPORT.encode(&mut bi_head);
        sid.encode(&mut bi_head);
        ctrl_send.write_all(&bi_head).await.unwrap();
        write_framed(&mut ctrl_send, Kind::Text, 0, b"START_VIDEO")
            .await
            .unwrap();

        let mut dgram_prefix = BytesMut::new();
        VarInt::try_from(sid.into_inner() / 4)
            .unwrap()
            .encode(&mut dgram_prefix);
        let dgram_prefix = dgram_prefix.freeze();

        let mut reader = FrameReader::new(1024 * 1024);
        let mut joiner = selkies_wt::join::Joiner::default();
        let mut order = selkies_wt::order::Order::default();
        let mut got_ping = false;
        let mut got_ready = false;
        let mut got_audio = false;
        let mut got_video = false;
        let mut buf = vec![0u8; 4096];

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !(got_ping && got_ready && got_audio && got_video) {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !rem.is_zero(),
                "timed out waiting for WT frames: ping={got_ping} audio={got_audio} video={got_video} ready={got_ready}"
            );
            tokio::select! {
                r = ctrl_recv.read(&mut buf) => {
                    if let Ok(Some(n)) = r {
                        reader.push(&buf[..n]);
                        while let Ok(Some(f)) = reader.message() {
                            if f.kind == Kind::Quiet {
                                let _ = joiner.sent(f.mark, Instant::now());
                            } else {
                                order.control(f.kind, f.mark, f.data).unwrap();
                            }
                        }
                    }
                }
                d = conn.read_datagram() => {
                    if let Ok(bytes) = d && bytes.starts_with(&dgram_prefix) {
                        let body = bytes.slice(dgram_prefix.len()..);
                        if body.first() == Some(&selkies_wt::repair::OPCODE_SHARD) {
                            if let Ok(Some(whole)) = joiner.push(&body, Instant::now()) {
                                order.bulk(whole.number, whole.controls, whole.data).unwrap();
                            }
                        } else if body.as_ref() == audio_payload.as_slice() {
                            got_audio = true;
                        }
                    }
                }
                () = tokio::time::sleep(rem) => {}
            }
            while let Some(turn) = order.turn() {
                match turn {
                    selkies_wt::order::Turn::Bulk(b) => {
                        assert_eq!(b.as_ref(), video_payload.as_slice());
                        got_video = true;
                    }
                    selkies_wt::order::Turn::Control(Kind::Text, t) => {
                        if t.as_ref() == b"_ping,42" {
                            got_ping = true;
                        } else if t.as_ref() == b"VIDEO_READY" {
                            got_ready = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        conn.close(NO_ERROR, b"");
        server_task.abort();
    }
}
