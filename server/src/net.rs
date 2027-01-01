//! **Who is on the other end**: the address a connection came from, and the reverse proxies that may
//! speak for the browser behind them.
//!
//! A header is something anybody can send. `X-Forwarded-For`, `X-Forwarded-Proto` and
//! `X-Forwarded-Host` are believed only from an address in `EMUSERVER_TRUSTED_PROXIES`, and so are
//! the sign-in headers of a proxy that signs people in ([`crate::proxy_auth`]).
//!
//! The listeners know the peer's address. [`stamp_peer`] writes it into every request as
//! [`PEER_HEADER`], after taking away any header of that name that the client sent, so that the
//! rest of the server reads it from the headers it already has.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, header};

/// How long the address of a proxy's name is waited for.
const LOOK_UP: Duration = Duration::from_secs(2);

/// The header [`stamp_peer`] writes the peer's address into. What a client sends under this name is
/// thrown away first.
pub const PEER_HEADER: &str = "x-emuserver-peer";

/// A proxy's name, and the addresses that it has.
type Named = (String, Vec<IpAddr>);

/// The reverse proxies in front of this server, as addresses or networks (`10.0.0.5`,
/// `172.16.0.0/12`, `fd00::/8`), or by name: that of a container (`caddy`) is the simplest there, as
/// its address can be another one after a restart.
#[derive(Clone, Debug, Default)]
pub struct Proxies {
    nets: Vec<(IpAddr, u32)>,
    /// Each name with the addresses that it has now, which [`Proxies::follow`] keeps.
    names: Arc<RwLock<Vec<Named>>>,
    text: String,
}

impl Proxies {
    /// Reads a list separated by commas or spaces. What does not read as an address, a network or a
    /// name is left out, and said in `bad`.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut nets = Vec::new();
        let mut names = Vec::new();
        let mut bad = Vec::new();
        for entry in text
            .split([',', ' ', '\n', '\t'])
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            match network(entry) {
                Some(net) => nets.push(net),
                None if is_name(entry) => names.push((entry.to_owned(), Vec::new())),
                None => bad.push(entry.to_owned()),
            }
        }
        let text = nets
            .iter()
            .map(|(ip, bits)| format!("{ip}/{bits}"))
            .chain(names.iter().map(|(name, _)| name.clone()))
            .collect::<Vec<_>>()
            .join(",");
        let names = Arc::new(RwLock::new(names));
        (Self { nets, names, text }, bad)
    }

    /// `EMUSERVER_TRUSTED_PROXIES`.
    pub fn from_env() -> Self {
        let raw = std::env::var("EMUSERVER_TRUSTED_PROXIES").unwrap_or_default();
        let (proxies, bad) = Self::parse(&raw);
        for entry in bad {
            eprintln!(
                "EMUSERVER_TRUSTED_PROXIES: '{entry}' is not an address, a network or a name, and is left out"
            );
        }
        proxies
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Asks for the addresses of the names. A name that has none now is nobody's: its old address may
    /// be another container's by then. Whether each has one.
    pub async fn look_up(&self) -> bool {
        let names: Vec<String> = self.known().iter().map(|(name, _)| name.clone()).collect();
        let mut now = Vec::new();
        for name in names {
            let asked = tokio::net::lookup_host((name.as_str(), 0));
            let mut found: Vec<IpAddr> = match tokio::time::timeout(LOOK_UP, asked).await {
                Ok(Ok(all)) => all.map(|a| canonical(a.ip())).collect(),
                _ => Vec::new(),
            };
            found.sort();
            found.dedup();
            now.push((name, found));
        }
        let all = now.iter().all(|(_, found)| !found.is_empty());
        for (name, found) in now.iter().filter(|one| !self.known().contains(one)) {
            println!("[INFO emuserver::net] The trusted proxy '{name}' has the addresses {found:?}");
        }
        *self.names.write().unwrap_or_else(PoisonError::into_inner) = now;
        all
    }

    /// Keeps the names' addresses.
    pub async fn follow(self) {
        while !self.known().is_empty() {
            let all = self.look_up().await;
            tokio::time::sleep(Duration::from_secs(if all { 15 } else { 3 })).await;
        }
    }

    fn known(&self) -> std::sync::RwLockReadGuard<'_, Vec<Named>> {
        self.names.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The list as it is used, each entry as `address/prefix` or a name.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The proxies that are named by their one address or their name.
    pub fn single(&self) -> Vec<IpAddr> {
        self.nets
            .iter()
            .filter(|(ip, bits)| *bits == if ip.is_ipv4() { 32 } else { 128 })
            .map(|(ip, _)| *ip)
            .chain(self.known().iter().flat_map(|(_, found)| found.clone()))
            .collect()
    }

    /// Whether an address is one of the proxies.
    pub fn trusts(&self, address: IpAddr) -> bool {
        let address = canonical(address);
        self.nets
            .iter()
            .any(|&(net, bits)| contains(net, bits, address))
            || self.known().iter().any(|(_, found)| found.contains(&address))
    }

    /// Whether a request came straight from one of the proxies.
    pub fn trusts_peer(&self, headers: &HeaderMap) -> bool {
        peer(headers).is_some_and(|p| self.trusts(p))
    }
}

/// An IPv4 address that came as IPv6 (`::ffff:10.0.0.5`) is the IPv4 one.
fn canonical(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(address, IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// Whether an entry reads as the name of a host.
fn is_name(entry: &str) -> bool {
    entry.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        && entry.chars().any(|c| c.is_ascii_alphabetic())
}

/// `address` or `address/prefix`, host bits allowed.
fn network(entry: &str) -> Option<(IpAddr, u32)> {
    let (base, prefix) = entry.split_once('/').unwrap_or((entry, ""));
    let base = canonical(base.trim_matches(['[', ']']).parse::<IpAddr>().ok()?);
    let width = if base.is_ipv4() { 32 } else { 128 };
    let bits = if prefix.is_empty() {
        width
    } else {
        prefix.parse::<u32>().ok().filter(|b| *b <= width)?
    };
    Some((base, bits))
}

fn contains(net: IpAddr, bits: u32, address: IpAddr) -> bool {
    let wide = |ip: IpAddr| match ip {
        IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
        IpAddr::V6(v6) => (u128::from(v6), 128),
    };
    let ((n, nw), (a, aw)) = (wide(net), wide(address));
    if nw != aw {
        return false;
    }
    let shift = nw - bits;
    shift >= 128 || (n >> shift) == (a >> shift)
}

/// The address a connection came from, as the listeners give it to [`stamp_peer`].
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

/// What the HTTPS listener (`axum_server`) gives.
impl axum::extract::connect_info::Connected<SocketAddr> for Peer {
    fn connect_info(target: SocketAddr) -> Self {
        Self(target)
    }
}

/// The middleware that writes the peer's address into every request. It goes on the whole router,
/// under both listeners, which serve with `into_make_service_with_connect_info::<Peer>()`.
pub async fn stamp_peer(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<Peer>>()
        .map(|info| info.0.0.ip());
    let headers = request.headers_mut();
    headers.remove(PEER_HEADER);
    if let Some(peer) = peer
        && let Ok(value) = HeaderValue::from_str(&canonical(peer).to_string())
    {
        headers.insert(PEER_HEADER, value);
    }
    next.run(request).await
}

/// The address the connection came from, as [`stamp_peer`] wrote it.
pub fn peer(headers: &HeaderMap) -> Option<IpAddr> {
    headers
        .get(PEER_HEADER)?
        .to_str()
        .ok()?
        .parse()
        .ok()
        .map(canonical)
}

/// The middleware of the plain HTTP listener: what says that a request came over this server's own
/// HTTPS ([`HTTPS_HEADER`]) is taken away, as a client may have sent it.
pub async fn mark_plain(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    request.headers_mut().remove(HTTPS_HEADER);
    next.run(request).await
}

/// The browser's address: the peer's, or where the peer is a trusted proxy, the last address in
/// `X-Forwarded-For` that is not one of the proxies.
pub fn client_ip(proxies: &Proxies, headers: &HeaderMap) -> Option<IpAddr> {
    let peer = peer(headers)?;
    if !proxies.trusts(peer) {
        return Some(peer);
    }
    let all: Vec<_> = headers.get_all("x-forwarded-for").iter().collect();
    for value in all.into_iter().rev() {
        for raw in value.as_bytes().rsplit(|&b| b == b',') {
            let Ok(text) = std::str::from_utf8(raw) else {
                return Some(peer);
            };
            let one = text.trim();
            if one.is_empty() {
                continue;
            }
            match one.trim_matches(['[', ']']).parse::<IpAddr>() {
                Ok(ip) => {
                    let ip = canonical(ip);
                    if !proxies.trusts(ip) {
                        return Some(ip);
                    }
                }
                // One that is no address: nothing before it can be believed.
                Err(_) => return Some(peer),
            }
        }
    }
    if let Some(cf) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .map(canonical)
        && !proxies.trusts(cf)
    {
        return Some(cf);
    }
    Some(peer)
}

/// What the nearest proxy said in a forwarded header: the last of a list, as one that adds to the
/// header writes after what a visitor sent.
fn forwarded<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(name)
        .iter()
        .next_back()?
        .to_str()
        .ok()?
        .rsplit(',')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Whether the browser reached this server over HTTPS: the HTTPS listener says so for itself, and a
/// trusted proxy in `X-Forwarded-Proto`, which some write `wss` in for a WebSocket.
pub fn is_https(proxies: &Proxies, headers: &HeaderMap) -> bool {
    if headers.get(HTTPS_HEADER).is_some() {
        return true;
    }
    proxies.trusts_peer(headers)
        && matches!(forwarded(headers, "x-forwarded-proto"), Some("https" | "wss"))
}

/// The header the HTTPS listener stamps on what it serves, after taking away a client's.
pub const HTTPS_HEADER: &str = "x-emuserver-https";

/// `EMUSERVER_PUBLIC_URL`, where it is set.
pub fn set_public_url() -> Option<String> {
    let url = std::env::var("EMUSERVER_PUBLIC_URL").ok()?;
    let url = url.trim().trim_end_matches('/');
    (!url.is_empty()).then(|| url.to_owned())
}

/// The address the browser opened, `https://host[:port]`: `EMUSERVER_PUBLIC_URL` where it is set,
/// else what a trusted proxy forwards, else the request's own `Host`.
pub fn public_url(proxies: &Proxies, headers: &HeaderMap) -> String {
    set_public_url().unwrap_or_else(|| request_url(proxies, headers))
}

/// The host of an address, with its port where it names one, in lower case.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase()
}

/// Whether a page of another site made a request, for which the browser's cookies do not count. A
/// browser says it in `Sec-Fetch-Site`, and else in `Origin`, which has to name the address that it
/// asked. A cookie is sent by every page of the same machine or domain, whatever its port or name,
/// so those are other sites here. What is no browser sends neither.
pub fn of_another_site(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
    match text("sec-fetch-site") {
        Some("same-origin" | "none") => return false,
        Some(_) => return true,
        None => {}
    }
    let Some(origin) = headers.get(header::ORIGIN) else { return false };
    let origin = host_of(origin.to_str().unwrap_or(""));
    if origin.is_empty() {
        return true;
    }
    // A page cannot write these, so they are the address that the browser asked, or a proxy's.
    let mut own: Vec<String> = ["host", "x-forwarded-host"]
        .iter()
        .flat_map(|name| headers.get_all(*name))
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .collect();
    own.extend(set_public_url().as_deref().map(host_of));
    if own.contains(&origin) {
        return false;
    }
    // A proxy that is told to pass `$host` on leaves the port out, which a browser never does.
    let proxied = ["x-forwarded-for", "x-forwarded-proto"].iter().any(|name| headers.contains_key(*name));
    let bare = origin.rsplit_once(':').map_or(origin.as_str(), |(host, _)| host);
    !(proxied && own.iter().any(|host| host == bare))
}

/// Text from outside as the log takes it: on one line, and not without end.
pub fn printable(text: &str) -> String {
    text.chars().take(300).flat_map(|c| if c.is_control() { c.escape_default().collect() } else { vec![c] }).collect()
}

/// The address that wrong keys are counted for. Somebody with IPv6 has a whole /64 of addresses.
pub fn source(proxies: &Proxies, headers: &HeaderMap) -> String {
    match client_ip(proxies, headers) {
        Some(IpAddr::V6(v6)) => {
            let part = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", part[0], part[1], part[2], part[3])
        }
        Some(v4) => v4.to_string(),
        None => "unknown".into(),
    }
}

/// Whether an address is one of the internet's, and not of a home's or a container's network. In those
/// everybody may have one address: Docker's own proxy gives every visitor its gateway's.
pub fn on_the_internet(address: IpAddr) -> bool {
    match canonical(address) {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            let shared = a == 100 && (64..128).contains(&b);
            !(v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || shared)
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback() || v6.is_unspecified() || v6.is_unique_local() || v6.is_unicast_link_local())
        }
    }
}

/// The address that is banned for guessing keys: the browser's ([`source`]), where it is one of the
/// internet's and nobody else's.
pub fn bannable(proxies: &Proxies, headers: &HeaderMap) -> Option<String> {
    let client = client_ip(proxies, headers)?;
    (on_the_internet(client) && !proxies.trusts(client) && !behind_a_stranger(proxies, headers))
        .then(|| source(proxies, headers))
}

/// Whether a request came through a local/private proxy that is not in
/// `EMUSERVER_TRUSTED_PROXIES`: everybody behind it shares its address then.
/// Public internet peers are never treated as shared proxies so direct clients cannot
/// opt out of lockout or IP bans by adding a forged `X-Forwarded-For` header.
pub fn behind_a_stranger(proxies: &Proxies, headers: &HeaderMap) -> bool {
    headers.contains_key("x-forwarded-for")
        && peer(headers).is_some_and(|p| !proxies.trusts(p) && !on_the_internet(p))
}

/// Says once for each address in the log that a proxy there is not believed, which is the usual reason
/// that a setup behind one does not work.
pub fn tell_of_a_stranger(proxies: &Proxies, headers: &HeaderMap) {
    static TOLD: Mutex<Vec<IpAddr>> = Mutex::new(Vec::new());
    if !behind_a_stranger(proxies, headers) {
        return;
    }
    let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(peer) = peer(headers).filter(|p| told.len() < 8 && !told.contains(p)) {
        println!(
            "[WARN emuserver::net] {peer} passes on what others ask, and is not in EMUSERVER_TRUSTED_PROXIES: \
             what it says of them (their address, HTTPS, who they are) is not believed"
        );
        told.push(peer);
    }
}

/// The address of the request alone, `EMUSERVER_PUBLIC_URL` left aside.
pub fn request_url(proxies: &Proxies, headers: &HeaderMap) -> String {
    let trusted = proxies.trusts_peer(headers);
    let proto = if is_https(proxies, headers) {
        "https"
    } else {
        "http"
    };
    let fits = |s: &&str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_graphic() && c != '/' && c != '\\')
    };
    let host = trusted
        .then(|| forwarded(headers, "x-forwarded-host"))
        .flatten()
        .filter(fits)
        .or_else(|| {
            headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(fits)
        })
        .unwrap_or("127.0.0.1:8000");
    let prefix = trusted
        .then(|| forwarded(headers, "x-forwarded-prefix"))
        .flatten()
        .map(|p| p.trim_end_matches('/'))
        .filter(|p| {
            p.starts_with('/') && !p.contains("//") && p.chars().all(|c| c.is_ascii_graphic())
        })
        .unwrap_or("");
    format!("{proto}://{host}{prefix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(peer: &str, more: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(PEER_HEADER, peer.parse().unwrap());
        for (name, value) in more {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        headers
    }

    #[tokio::test]
    async fn a_name_is_the_addresses_it_has_now() {
        let (proxies, bad) = Proxies::parse("localhost, 10.0.0.5");
        assert!(bad.is_empty());
        let here = "127.0.0.1".parse().unwrap();
        assert!(!proxies.trusts(here), "nobody before it was looked up");
        assert!(proxies.look_up().await);
        assert!(proxies.trusts(here) && proxies.single().contains(&here));
        assert_eq!(proxies.text(), "10.0.0.5/32,localhost");
        let (gone, _) = Proxies::parse("no-such-proxy.invalid");
        assert!(!gone.look_up().await && !gone.is_empty() && gone.single().is_empty());
    }

    #[test]
    fn a_network_holds_the_addresses_its_prefix_names() {
        let (proxies, bad) =
            Proxies::parse("10.0.0.5, 172.16.0.0/12 fd00::/8, http://caddy, 1.2.3.4/33");
        assert_eq!(bad, ["http://caddy", "1.2.3.4/33"]);
        assert!(proxies.trusts("10.0.0.5".parse().unwrap()));
        assert!(!proxies.trusts("10.0.0.6".parse().unwrap()));
        assert!(proxies.trusts("172.31.255.1".parse().unwrap()));
        assert!(!proxies.trusts("172.32.0.1".parse().unwrap()));
        assert!(proxies.trusts("fd12::1".parse().unwrap()));
        assert!(
            proxies.trusts("::ffff:10.0.0.5".parse().unwrap()),
            "an IPv4 address as IPv6"
        );
        assert_eq!(proxies.text(), "10.0.0.5/32,172.16.0.0/12,fd00::/8");
        let (all, _) = Proxies::parse("0.0.0.0/0");
        assert!(all.trusts("8.8.8.8".parse().unwrap()));
        assert!(Proxies::parse("").0.is_empty());
    }

    #[test]
    fn a_forwarded_address_counts_only_from_a_trusted_proxy() {
        let (proxies, _) = Proxies::parse("10.0.0.5");
        let stranger = from("203.0.113.9", &[("x-forwarded-for", "1.1.1.1")]);
        assert_eq!(
            client_ip(&proxies, &stranger),
            Some("203.0.113.9".parse().unwrap())
        );
        let proxied = from("10.0.0.5", &[("x-forwarded-for", "1.1.1.1, 198.51.100.7")]);
        assert_eq!(
            client_ip(&proxies, &proxied),
            Some("198.51.100.7".parse().unwrap()),
            "the last one the proxy added"
        );
        let chained = from("10.0.0.5", &[("x-forwarded-for", "198.51.100.7, 10.0.0.5")]);
        assert_eq!(
            client_ip(&proxies, &chained),
            Some("198.51.100.7".parse().unwrap())
        );
        let garbage = from("10.0.0.5", &[("x-forwarded-for", "1.1.1.1, nonsense")]);
        assert_eq!(
            client_ip(&proxies, &garbage),
            Some("10.0.0.5".parse().unwrap())
        );
        let spoofed_left = from("10.0.0.5", &[("x-forwarded-for", "nonsense, 198.51.100.7")]);
        assert_eq!(
            client_ip(&proxies, &spoofed_left),
            Some("198.51.100.7".parse().unwrap()),
            "client garbage on the left does not poison the proxy's appended address"
        );
        let spoofed_chained = from(
            "10.0.0.5",
            &[("x-forwarded-for", "nonsense, 198.51.100.7, 10.0.0.5")],
        );
        assert_eq!(
            client_ip(&proxies, &spoofed_chained),
            Some("198.51.100.7".parse().unwrap())
        );
        assert_eq!(
            bannable(&proxies, &spoofed_left),
            Some("198.51.100.7".to_owned()),
            "client garbage on the left cannot evade IP bans"
        );
        let mut obs_text = from("10.0.0.5", &[]);
        obs_text.insert(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"\x80, 198.51.100.7").unwrap(),
        );
        assert_eq!(
            client_ip(&proxies, &obs_text),
            Some("198.51.100.7".parse().unwrap()),
            "non-ASCII bytes on the left do not poison the proxy's appended address"
        );
        assert_eq!(
            bannable(&proxies, &obs_text),
            Some("198.51.100.7".to_owned())
        );
        let direct_spoof = from("203.0.113.9", &[("x-forwarded-for", "1.1.1.1")]);
        assert!(
            !behind_a_stranger(&proxies, &direct_spoof),
            "a public internet client cannot spoof X-Forwarded-For to bypass lockout or bans"
        );
        assert_eq!(
            bannable(&proxies, &direct_spoof),
            Some("203.0.113.9".to_owned())
        );
        let local_untrusted = from("172.17.0.2", &[("x-forwarded-for", "203.0.113.9")]);
        assert!(
            behind_a_stranger(&proxies, &local_untrusted),
            "an untrusted Docker/LAN proxy is still recognized"
        );
        assert_eq!(bannable(&proxies, &local_untrusted), None);
        assert_eq!(
            client_ip(&proxies, &HeaderMap::new()),
            None,
            "no peer stamped"
        );
    }

    #[test]
    fn the_address_of_a_request_takes_forwarded_headers_only_from_a_trusted_proxy() {
        let (proxies, _) = Proxies::parse("10.0.0.5");
        let forwarded = [
            ("host", "emuserver:8000"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "games.example.com"),
            ("x-forwarded-prefix", "/play/"),
        ];
        assert_eq!(
            request_url(&proxies, &from("10.0.0.5", &forwarded)),
            "https://games.example.com/play"
        );
        assert_eq!(
            request_url(&proxies, &from("203.0.113.9", &forwarded)),
            "http://emuserver:8000"
        );
        let mut secure = from("203.0.113.9", &[("host", "box:8443")]);
        secure.insert(HTTPS_HEADER, HeaderValue::from_static("1"));
        assert_eq!(request_url(&proxies, &secure), "https://box:8443");
        let written = [("host", "box"), ("x-forwarded-proto", "https, http"), ("x-forwarded-host", "evil.example, games.example.com")];
        assert_eq!(
            request_url(&proxies, &from("10.0.0.5", &written)),
            "http://games.example.com",
            "what the proxy added, and not what the visitor sent before it"
        );
        assert!(is_https(&proxies, &from("10.0.0.5", &[("x-forwarded-proto", "wss")])));
        let evil = from("10.0.0.5", &[("x-forwarded-host", "a/b"), ("host", "box")]);
        assert_eq!(request_url(&proxies, &evil), "http://box");
    }

    #[test]
    fn a_page_of_another_site_port_or_name_is_told_from_the_servers_own() {
        let foreign = |more: &[(&str, &str)]| of_another_site(&from("10.0.0.5", more));
        assert!(!foreign(&[("host", "box:8000")]), "no browser");
        assert!(!foreign(&[("host", "box:8000"), ("origin", "http://box:8000")]));
        assert!(foreign(&[("host", "box:8000"), ("origin", "http://box:9000")]));
        assert!(foreign(&[("host", "games.example.com"), ("origin", "https://other.example.com")]));
        assert!(foreign(&[("host", "games.example.com"), ("origin", "null")]));
        assert!(foreign(&[("host", "a.example"), ("origin", "https://a.example"), ("sec-fetch-site", "same-site")]));
        assert!(!foreign(&[("host", "inner:8000"), ("origin", "https://a.example"), ("sec-fetch-site", "same-origin")]));
        assert!(!foreign(&[("host", "inner:8000"), ("x-forwarded-host", "a.example"), ("origin", "https://a.example")]));
        let ported = [("host", "a.example"), ("origin", "https://a.example:4443")];
        assert!(foreign(&ported), "another port of the machine");
        let proxied = [ported[0], ported[1], ("x-forwarded-proto", "https")];
        assert!(!foreign(&proxied), "a proxy left the port out");
    }

    #[test]
    fn only_an_address_of_the_internet_is_banned() {
        for home in ["192.168.1.9", "10.0.0.1", "172.17.0.1", "127.0.0.1", "169.254.0.3", "100.100.1.1", "::1",
            "fd00::1", "fe80::1", "::ffff:172.17.0.1"]
        {
            assert!(!on_the_internet(home.parse().unwrap()), "{home}");
        }
        for outside in ["203.0.113.5", "8.8.8.8", "172.32.0.1", "100.128.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(on_the_internet(outside.parse().unwrap()), "{outside}");
        }
    }

    #[test]
    fn wrong_keys_count_for_a_whole_network_of_ipv6_and_the_log_keeps_to_its_lines() {
        let (none, _) = Proxies::parse("");
        let at = |ip: &str| source(&none, &from(ip, &[]));
        assert_eq!(at("2001:db8:1:2::5"), at("2001:db8:1:2:ffff::9"));
        assert_ne!(at("2001:db8:1:2::5"), at("2001:db8:1:3::5"));
        assert_eq!(at("::ffff:10.0.0.7"), "10.0.0.7");
        assert_eq!(printable("a\nb"), "a\\nb");
    }
}
