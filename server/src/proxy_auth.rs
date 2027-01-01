//! **A reverse proxy that signs people in** (Authelia, Authentik, Tinyauth, oauth2-proxy and others
//! in forward-auth mode): the proxy asks its provider about each request, and names the person in a
//! header (`Remote-User`), and maybe their groups in another (`Remote-Groups`).
//!
//! A header is something anybody can send, so the proxy is not taken on trust. Its headers count
//! only when ([`Check::believed`]):
//!
//! - the connection comes from an address in `EMUSERVER_TRUSTED_PROXIES`, and
//! - **the check passes**: the server asks for [`CHECK_PATHS`] at its public address
//!   (`EMUSERVER_PUBLIC_URL`), and at each trusted proxy's own address under the public name, with
//!   each of the sign-in headers set to [`FORGED`], once with no cookies and once with the cookies
//!   of a request it is about to believe, which carry the proxy's own sign-in. A proxy that sets the
//!   headers answers with its sign-in page or a refusal, or passes the request on with its own
//!   values in place of the made-up ones (`guarded`). A made-up value that arrives means the proxy
//!   leaves that header to the visitor (`open`), and then no header signs anybody in. A server that
//!   reaches its proxy at none of these finds `unreachable`, which signs nobody in either, unless
//!   `EMUSERVER_PROXY_AUTH_UNCHECKED=true`.
//!
//! The public address is the setting's alone: a request says any `Host`, and one that names a
//! server of the visitor's would have the check, and the cookies with it, go there. The proxy's own
//! address is asked for a server that cannot reach its public one from inside (a router without
//! loopback, a name that only the outside knows, a certificate of its own); its certificate is not
//! checked, as the admin named the address.
//!
//! The page sends the same made-up headers from the browser of everybody the proxy signs in, and a
//! made-up value that arrives that way holds the headers off for [`FORGED_HOLD`]. A `guarded` result
//! is kept for [`GUARDED`] and renewed in the background while it is used; any other is tried again
//! after [`RETRY`], so a proxy that was put right is believed soon.
//!
//! This follows SealSkin's `proxy_auth` (MPL-2.0, the Selkies project), which works the same way.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::{Value, json};
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::net::{self, Proxies};
use crate::signin::Settings;

/// What the page asks for the check.
pub const CHECK_PATH: &str = "/api/auth/proxy";
/// What the check asks for, which [`answer`] answers: the second is among the rooms' addresses,
/// which a proxy may let past its sign-in for guests.
pub const CHECK_PATHS: [&str; 2] = [CHECK_PATH, "/api/rooms/proxy-check"];
/// What says that an answer is this server's.
pub const MARK: &str = "emuserver-proxy-check";
/// The made-up value of the sign-in headers. No person or group has this name.
pub const FORGED: &str = "emuserver forged";
/// How long a `guarded` result holds before it is renewed.
pub const GUARDED: Duration = Duration::from_secs(60);
/// How soon a result that is not `guarded` is tried again.
pub const RETRY: Duration = Duration::from_secs(15);
/// How long a made-up value that came from a browser holds the headers off.
pub const FORGED_HOLD: Duration = Duration::from_secs(300);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// `guarded`, `open` or `unreachable`.
    pub state: &'static str,
    pub detail: String,
    /// When, in seconds since 1970.
    pub at: i64,
}

#[derive(Default)]
struct Kept {
    /// What it was found for: the headers and the address that was asked.
    key: Vec<String>,
    result: Option<Outcome>,
    checked: Option<Instant>,
    cookies_checked: Option<Instant>,
    running: bool,
    /// Made-up values that arrived from a browser, by header.
    forged: HashMap<String, Instant>,
}

/// The check and what it found last.
#[derive(Default)]
pub struct Check {
    /// `EMUSERVER_PUBLIC_URL`, or nothing.
    public: String,
    kept: Mutex<Kept>,
}

/// Somewhere to ask: the public address, or that name at an address of a proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    url: String,
    at: Option<SocketAddr>,
}

/// Where to ask for a public address: there, and at each trusted proxy that is named by its one
/// address, and at the one that sent the request, on the public port and on the usual one.
fn targets(public: &str, proxies: &Proxies, headers: &HeaderMap) -> Vec<Target> {
    let public = public.trim_end_matches('/');
    let mut all = vec![Target { url: public.to_owned(), at: None }];
    let Ok(uri) = public.parse::<axum::http::Uri>() else { return all };
    let usual = if uri.scheme_str() == Some("https") { 443 } else { 80 };
    let ports = [uri.port_u16().unwrap_or(usual), usual];
    for address in proxies.single().into_iter().chain(net::peer(headers).filter(|p| proxies.trusts(*p))) {
        for port in ports {
            let one = Target { url: public.to_owned(), at: Some(SocketAddr::new(address, port)) };
            if !all.contains(&one) {
                all.push(one);
            }
        }
    }
    all
}

/// A name that is looked up nowhere: the address is known.
#[derive(Debug)]
struct At(SocketAddr);

impl Resolver for At {
    fn resolve(
        &self,
        _: &axum::http::Uri,
        _: &ureq::config::Config,
        _: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut all = self.empty();
        all.push(self.0);
        Ok(all)
    }
}

/// The names of the headers that sign people in.
fn names(settings: &Settings) -> Vec<String> {
    [
        &settings.proxy_auth_user_header,
        &settings.proxy_auth_groups_header,
    ]
    .into_iter()
    .filter(|n| !n.is_empty())
    .cloned()
    .collect()
}

fn key_of(settings: &Settings, url: &str) -> Vec<String> {
    let mut key = names(settings);
    key.push(url.to_owned());
    key
}

/// What a request carried when it arrived, for the check and for the page: those of the sign-in
/// headers that carried the made-up value, whether it came from a trusted proxy, and (for callers
/// that are already signed in) the names of the sign-in headers.
/// A made-up value that arrived through a trusted proxy is kept: the proxy left it to the visitor.
pub fn answer(
    check: &Check,
    settings: &Settings,
    proxies: &Proxies,
    headers: &HeaderMap,
    expose_headers: bool,
) -> Value {
    let wanted = names(settings);
    let trusted = proxies.trusts_peer(headers);
    let forged: Vec<String> = if trusted {
        wanted
            .iter()
            .filter(|name| {
                headers
                    .get(name.as_str())
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains(FORGED))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    if trusted && !forged.is_empty() {
        let mut kept = check.lock();
        for name in &forged {
            kept.forged.insert(name.clone(), Instant::now());
        }
        log::warn!(
            "A made-up value of {} came through the proxy: its sign-ins are not taken",
            forged.join(", ")
        );
    }
    if expose_headers {
        json!({ "emuserver": MARK, "headers": wanted, "forged": forged, "trusted": trusted })
    } else {
        json!({ "emuserver": MARK, "forged": forged, "trusted": trusted })
    }
}

/// What an answer to the check says.
#[derive(Debug, PartialEq, Eq)]
enum Said {
    /// The proxy signed the request in or refused it, or passed it on without the made-up values.
    Guarded,
    /// These headers arrived made up.
    Open(Vec<String>),
    /// It arrived, but not from a trusted proxy.
    Around,
    /// The address answered with a status that is neither emuserver nor a forward-auth challenge
    /// (for example 301/308 redirect, 404 wrong host/path, or 5xx upstream error).
    BadStatus(u16),
}

fn read(status: u16, body: &str) -> Said {
    if status == 200 {
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        if value.get("emuserver").and_then(Value::as_str) != Some(MARK) {
            // Another page, such as the provider's sign-in page served as 200.
            return Said::Guarded;
        }
        if value.get("trusted").and_then(Value::as_bool) != Some(true) {
            return Said::Around;
        }
        let forged: Vec<String> = value
            .get("forged")
            .and_then(Value::as_array)
            .map(|all| all.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        return if forged.is_empty() { Said::Guarded } else { Said::Open(forged) };
    }
    // Standard forward-auth challenges: temporary redirects to a login page and 401/403 refusals.
    if matches!(status, 302 | 303 | 307 | 401 | 403) {
        Said::Guarded
    } else {
        Said::BadStatus(status)
    }
}

/// Asks somewhere with made-up sign-in headers, and the cookies given.
fn probe(target: &Target, path: &str, names: &[String], cookies: &str) -> Result<Said, String> {
    let limit = Duration::from_secs(if target.at.is_some() { 3 } else { 8 });
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .max_redirects(0)
        .http_status_as_error(false)
        .tls_config(ureq::tls::TlsConfig::builder().disable_verification(target.at.is_some()).build())
        .proxy(None)
        .build();
    let agent = match target.at {
        Some(at) => ureq::Agent::with_parts(config, DefaultConnector::default(), At(at)),
        None => config.into(),
    };
    let mut request = agent.get(format!("{}{path}", target.url)).header("cache-control", "no-store");
    for name in names {
        request = request.header(name.as_str(), FORGED);
    }
    if !cookies.is_empty() {
        request = request.header("cookie", cookies);
    }
    let mut answer = request.call().map_err(|e| e.to_string())?;
    let status = answer.status().as_u16();
    let body = answer
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default();
    Ok(read(status, &body))
}

/// The whole check: everywhere it can be asked, without cookies and then with those given. One
/// answer that a made-up value came through is enough for `open`, and `guarded` needs one that it
/// did not.
fn run(targets: &[Target], names: &[String], cookies: &str) -> Outcome {
    let outcome = |state, detail: String| Outcome { state, detail, at: now_secs() };
    let mut why = String::new();
    let mut guarded = false;
    'asked: for target in targets {
        for cookies in [Some(""), Some(cookies).filter(|c| !c.is_empty())].into_iter().flatten() {
            for path in CHECK_PATHS {
                match probe(target, path, names, cookies) {
                    Err(e) => {
                        if why.is_empty() {
                            why = format!("{} could not be reached from the server: {e}", target.url);
                        }
                        continue 'asked;
                    }
                    Ok(Said::Around) => {
                        why = format!(
                            "{} does not lead through a proxy in EMUSERVER_TRUSTED_PROXIES",
                            target.url
                        );
                        continue 'asked;
                    }
                    Ok(Said::BadStatus(status)) => {
                        why = format!(
                            "{} answered HTTP {status} (check EMUSERVER_PUBLIC_URL and proxy routing)",
                            target.url
                        );
                        continue 'asked;
                    }
                    Ok(Said::Open(forged)) => {
                        let with = if cookies.is_empty() { "with no sign-in" } else { "for a signed-in browser" };
                        return outcome(
                            "open",
                            format!(
                                "The proxy passes {} on as a visitor sent it ({with}, at {path}): it does not set it there",
                                forged.join(", ")
                            ),
                        );
                    }
                    Ok(Said::Guarded) => {}
                }
            }
        }
        guarded = true;
    }
    if guarded {
        outcome("guarded", "The proxy sets the sign-in headers itself".into())
    } else {
        outcome("unreachable", why)
    }
}

fn unset() -> Outcome {
    Outcome {
        state: "unreachable",
        detail: "Set EMUSERVER_PUBLIC_URL to the address that browsers open".into(),
        at: now_secs(),
    }
}

impl Check {
    /// A check of the proxy in front of `public`, the server's public address.
    pub fn new(public: Option<String>) -> Self {
        Self { public: public.unwrap_or_default(), ..Self::default() }
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the check found last, for the admin, and whether the headers are believed now.
    pub fn view(&self, settings: &Settings, proxies: &Proxies) -> Value {
        let kept = self.lock();
        let forged: Vec<&String> = kept
            .forged
            .iter()
            .filter(|(_, at)| at.elapsed() < FORGED_HOLD)
            .map(|(name, _)| name)
            .collect();
        json!({
            "enabled": settings.proxy_enabled(),
            "trusted_proxies": proxies.text(),
            "unchecked": settings.proxy_auth_unchecked,
            "result": if self.public.is_empty() { Some(unset()) } else { kept.result.clone() },
            "forged_from_browser": forged,
        })
    }

    /// Whether the sign-in headers of this request count. It never waits: where the check is due it
    /// starts one in the background, and a request before the first result is not believed.
    pub fn believed(
        self: &Arc<Self>,
        settings: &Settings,
        proxies: &Proxies,
        headers: &HeaderMap,
    ) -> bool {
        if !settings.proxy_enabled() || !proxies.trusts_peer(headers) {
            return false;
        }
        if settings.proxy_auth_unchecked {
            return true;
        }
        if self.public.is_empty() {
            return false;
        }
        let key = key_of(settings, &self.public);
        let cookies = headers
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut kept = self.lock();
        if kept.key != key {
            *kept = Kept {
                forged: std::mem::take(&mut kept.forged),
                ..Kept::default()
            };
            kept.key = key;
        }
        if kept.forged.values().any(|at| at.elapsed() < FORGED_HOLD) {
            return false;
        }
        let guarded = kept.result.as_ref().is_some_and(|r| r.state == "guarded");
        let due = kept
            .checked
            .is_none_or(|at| at.elapsed() >= if guarded { GUARDED } else { RETRY });
        let cookies_due = !cookies.is_empty()
            && kept
                .cookies_checked
                .is_none_or(|at| at.elapsed() >= GUARDED);
        if (due || cookies_due) && !kept.running {
            kept.running = true;
            drop(kept);
            self.start(
                settings,
                targets(&self.public, proxies, headers),
                if cookies_due { cookies } else { String::new() },
            );
            return guarded;
        }
        guarded
    }

    fn start(self: &Arc<Self>, settings: &Settings, targets: Vec<Target>, cookies: String) {
        let check = Arc::clone(self);
        let names = names(settings);
        let key = key_of(settings, &self.public);
        let work = move || {
            let outcome = run(&targets, &names, &cookies);
            check.keep(&key, outcome, !cookies.is_empty());
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(work);
            }
            Err(_) => work(),
        }
    }

    fn keep(&self, key: &[String], outcome: Outcome, with_cookies: bool) {
        let mut kept = self.lock();
        kept.running = false;
        if kept.key != key {
            return;
        }
        let was = kept.result.as_ref().map(|r| r.state);
        if was != Some(outcome.state) {
            log::warn!(
                "The proxy's sign-in headers ({}): {}, {}",
                key[..key.len() - 1].join(", "),
                outcome.state,
                outcome.detail
            );
        }
        // A pass with no cookies does not clear what was found for a signed-in browser.
        let keep_open = !with_cookies
            && was == Some("open")
            && outcome.state == "guarded"
            && kept
                .cookies_checked
                .is_some_and(|at| at.elapsed() < GUARDED);
        if !keep_open {
            kept.result = Some(outcome);
        }
        kept.checked = Some(Instant::now());
        if with_cookies {
            kept.cookies_checked = Some(Instant::now());
        }
    }

    /// Runs the check now and waits for it, as **Test** does, and as the page's first question
    /// does where there is no result yet. A made-up value that came from a browser is forgotten
    /// once the check finds the headers guarded.
    pub async fn settle(
        self: &Arc<Self>,
        settings: &Settings,
        proxies: &Proxies,
        headers: &HeaderMap,
        fresh: bool,
    ) -> Value {
        if !settings.proxy_enabled() {
            return json!({ "state": "off", "detail": "No header signs people in" });
        }
        if self.public.is_empty() {
            return json!(unset());
        }
        let key = key_of(settings, &self.public);
        {
            let kept = self.lock();
            if !fresh
                && kept.key == key
                && let Some(result) = &kept.result
                && kept.checked.is_some_and(|at| {
                    at.elapsed()
                        < if result.state == "guarded" {
                            GUARDED
                        } else {
                            RETRY
                        }
                })
            {
                return json!(result);
            }
        }
        let cookies = headers
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let names = names(settings);
        let targets = targets(&self.public, proxies, headers);
        let outcome = tokio::task::spawn_blocking(move || run(&targets, &names, &cookies))
            .await
            .unwrap_or_else(|e| Outcome {
                state: "unreachable",
                detail: e.to_string(),
                at: now_secs(),
            });
        let mut kept = self.lock();
        if kept.key != key {
            *kept = Kept {
                forged: std::mem::take(&mut kept.forged),
                ..Kept::default()
            };
            kept.key = key;
        }
        if fresh && outcome.state == "guarded" {
            kept.forged.clear();
        }
        kept.result = Some(outcome.clone());
        kept.checked = Some(Instant::now());
        kept.cookies_checked = Some(Instant::now());
        json!(outcome)
    }
}

/// The person a believed proxy names, and their groups (commas or bars between them, as Authelia
/// and Authentik write them).
pub fn named(settings: &Settings, headers: &HeaderMap) -> Option<(String, Vec<String>)> {
    let name = headers
        .get(settings.proxy_auth_user_header.as_str())?
        .to_str()
        .ok()?
        .trim();
    if name.is_empty() || name.contains(FORGED) {
        return None;
    }
    let groups = if settings.proxy_auth_groups_header.is_empty() {
        Vec::new()
    } else {
        headers
            .get(settings.proxy_auth_groups_header.as_str())
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split([',', '|'])
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_owned)
            .collect()
    };
    Some((name.to_owned(), groups))
}

#[cfg(test)]
mod tests {
    //! Against a made-up entrance on loopback as the public address, in each of the ways a proxy
    //! can be set up.

    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use axum::http::HeaderValue;

    use super::*;

    /// `signs_in` sends a visitor to its page, `passes_on` lets both headers through as they came,
    /// `drops` lets the request through without them, `cookie` lets the groups header through for a
    /// signed-in visitor alone.
    fn entrance(mode: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let forged = |names: &[&str]| {
                    json!({ "emuserver": MARK, "forged": names, "trusted": true }).to_string()
                };
                let (status, body) = match mode {
                    "around" => (
                        "200 OK",
                        json!({ "emuserver": MARK, "forged": ["Remote-User"], "trusted": false }).to_string(),
                    ),
                    "rooms_pass" if text.starts_with("get /api/rooms/") => ("200 OK", forged(&["Remote-User"])),
                    "passes_on" => ("200 OK", forged(&["Remote-User", "Remote-Groups"])),
                    "drops" => ("200 OK", forged(&[])),
                    "cookie" if text.contains("\r\ncookie: authelia_session=valid") => {
                        ("200 OK", forged(&["Remote-Groups"]))
                    }
                    "cookie" => ("401 Unauthorized", String::new()),
                    "redirect_301" => ("301 Moved Permanently", String::new()),
                    "not_found" => ("404 Not Found", String::new()),
                    "bad_gateway" => ("502 Bad Gateway", String::new()),
                    _ => ("302 Found", String::new()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    fn settings() -> Settings {
        Settings::from_lookup(|name| match name {
            "EMUSERVER_PROXY_AUTH_USER_HEADER" => Some("Remote-User".into()),
            "EMUSERVER_PROXY_AUTH_GROUPS_HEADER" => Some("Remote-Groups".into()),
            _ => None,
        })
    }

    fn names() -> Vec<String> {
        vec!["Remote-User".into(), "Remote-Groups".into()]
    }

    /// The check at one public address, with no proxy known by its own.
    fn check_at(url: &str, cookies: &str) -> Outcome {
        run(&[Target { url: url.into(), at: None }], &names(), cookies)
    }

    #[test]
    fn the_check_finds_how_the_proxy_is_set_up() {
        assert_eq!(check_at(&entrance("signs_in"), "").state, "guarded");
        assert_eq!(check_at(&entrance("drops"), "").state, "guarded");
        let open = check_at(&entrance("passes_on"), "");
        assert_eq!(open.state, "open");
        assert!(open.detail.contains("Remote-User, Remote-Groups"));
        let rooms = check_at(&entrance("rooms_pass"), "");
        assert_eq!(rooms.state, "open", "a path that is let past the sign-in with the headers on it");
        assert!(rooms.detail.contains("/api/rooms/"), "{}", rooms.detail);
        let cookie = entrance("cookie");
        assert_eq!(check_at(&cookie, "").state, "guarded");
        assert_eq!(
            check_at(&cookie, "authelia_session=valid").state,
            "open",
            "the groups header of a signed-in visitor"
        );
        assert_eq!(check_at("http://127.0.0.1:1", "").state, "unreachable");
        for bad_mode in ["redirect_301", "not_found", "bad_gateway"] {
            let bad = check_at(&entrance(bad_mode), "");
            assert_eq!(bad.state, "unreachable", "{bad_mode}: {}", bad.detail);
        }
        let around = check_at(&entrance("around"), "");
        assert_eq!(around.state, "unreachable");
        assert!(around.detail.contains("EMUSERVER_TRUSTED_PROXIES"), "{}", around.detail);
    }

    #[test]
    fn a_proxy_is_asked_at_its_own_address_where_the_public_one_does_not_lead_to_it() {
        let ask = |mode| {
            let port = entrance(mode).rsplit(':').next().unwrap().parse::<u16>().unwrap();
            // A name that nothing looks up.
            let public = format!("http://games.invalid:{port}");
            let (proxies, _) = Proxies::parse("127.0.0.1");
            run(&targets(&public, &proxies, &HeaderMap::new()), &names(), "")
        };
        assert_eq!(ask("signs_in").state, "guarded");
        assert_eq!(ask("passes_on").state, "open");
        let (proxies, _) = Proxies::parse("10.0.0.5, 172.16.0.0/12");
        let mut headers = HeaderMap::new();
        headers.insert(net::PEER_HEADER, HeaderValue::from_static("172.17.0.4"));
        let at = |text: &str| Some(text.parse().unwrap());
        assert_eq!(
            targets("https://g.example:4443/", &proxies, &headers).iter().map(|t| t.at).collect::<Vec<_>>(),
            [None, at("10.0.0.5:4443"), at("10.0.0.5:443"), at("172.17.0.4:4443"), at("172.17.0.4:443")]
        );
    }

    fn from(peer: &str, more: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(net::PEER_HEADER, HeaderValue::from_str(peer).unwrap());
        headers.insert("host", HeaderValue::from_static("evil.example"));
        for (name, value) in more {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[tokio::test]
    async fn the_headers_count_only_from_a_trusted_proxy_that_the_check_found_guarded() {
        let (proxies, _) = Proxies::parse("127.0.0.1");
        let settings = settings();
        let check = Arc::new(Check::new(Some(entrance("signs_in"))));
        let request = from(
            "127.0.0.1",
            &[
                ("remote-user", "alice"),
                ("remote-groups", "admins|players"),
            ],
        );
        assert!(
            !check.believed(&settings, &proxies, &request),
            "not before the first result"
        );
        assert_eq!(
            check.settle(&settings, &proxies, &request, false).await["state"],
            "guarded"
        );
        assert!(check.believed(&settings, &proxies, &request));
        assert_eq!(
            named(&settings, &request),
            Some(("alice".into(), vec!["admins".into(), "players".into()]))
        );
        let stranger = from("203.0.113.9", &[("remote-user", "alice")]);
        assert!(
            !check.believed(&settings, &proxies, &stranger),
            "an address that is no proxy"
        );
        // A browser's made-up value comes through: the headers are held off.
        answer(
            &check,
            &settings,
            &proxies,
            &from("127.0.0.1", &[("remote-groups", FORGED)]),
            true,
        );
        assert!(!check.believed(&settings, &proxies, &request));
        assert_eq!(
            check.settle(&settings, &proxies, &request, true).await["state"],
            "guarded"
        );
        assert!(
            check.believed(&settings, &proxies, &request),
            "Test finds it guarded again"
        );

        let check = Arc::new(Check::new(Some(entrance("passes_on"))));
        let through_open = from("127.0.0.1", &[("remote-user", "alice")]);
        assert_eq!(
            check
                .settle(&settings, &proxies, &through_open, false)
                .await["state"],
            "open"
        );
        assert!(!check.believed(&settings, &proxies, &through_open));
        let unchecked = Settings {
            proxy_auth_unchecked: true,
            ..settings.clone()
        };
        assert!(
            check.believed(&unchecked, &proxies, &through_open),
            "unchecked takes the proxy's word"
        );

        // Without the setting, the address that a request names is not asked.
        let unset = Arc::new(Check::new(None));
        assert_eq!(unset.settle(&settings, &proxies, &request, true).await["state"], "unreachable");
        assert!(!unset.believed(&settings, &proxies, &request));
    }

    #[test]
    fn what_arrived_is_said_and_a_made_up_name_signs_nobody_in() {
        let (proxies, _) = Proxies::parse("10.0.0.5");
        let check = Check::default();
        let mut headers = HeaderMap::new();
        headers.insert(net::PEER_HEADER, HeaderValue::from_static("10.0.0.5"));
        headers.insert("remote-user", HeaderValue::from_static(FORGED));
        let said = answer(&check, &settings(), &proxies, &headers, false);
        assert_eq!(said["forged"], json!(["Remote-User"]));
        assert_eq!(said["trusted"], true);
        assert!(said.get("headers").is_none(), "unauthenticated callers do not see configured header names");
        let untrusted = from("203.0.113.9", &[("remote-user", FORGED)]);
        let untrusted_said = answer(&check, &settings(), &proxies, &untrusted, false);
        assert_eq!(untrusted_said["trusted"], false);
        assert_eq!(untrusted_said["forged"], json!([]), "untrusted callers cannot probe configured header names");
        let exposed = answer(&check, &settings(), &proxies, &headers, true);
        assert_eq!(exposed["headers"], json!(["Remote-User", "Remote-Groups"]));
        assert_eq!(named(&settings(), &headers), None);
        for ok in [302, 303, 307, 401, 403] {
            assert_eq!(read(ok, ""), Said::Guarded, "status {ok}");
        }
        for bad in [204, 205, 301, 308, 400, 404, 405, 500, 502, 503] {
            assert_eq!(read(bad, ""), Said::BadStatus(bad), "status {bad}");
        }
        assert_eq!(read(200, "<html>sign in</html>"), Said::Guarded);
        assert_eq!(
            read(
                200,
                &json!({ "emuserver": MARK, "forged": ["X"], "trusted": true }).to_string()
            ),
            Said::Open(vec!["X".into()])
        );
    }
}
