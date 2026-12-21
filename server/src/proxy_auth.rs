//! **A reverse proxy that signs people in** (Authelia, Authentik, Tinyauth, oauth2-proxy and others
//! in forward-auth mode): the proxy asks its provider about each request, and names the person in a
//! header (`Remote-User`), and maybe their groups in another (`Remote-Groups`).
//!
//! A header is something anybody can send, so the proxy is not taken on trust. Its headers count
//! only when ([`Check::believed`]):
//!
//! - the connection comes from an address in `EMUSERVER_TRUSTED_PROXIES`, and
//! - **the check passes**: the server asks its own public address for [`CHECK_PATH`] with each of
//!   the sign-in headers set to [`FORGED`], once with no cookies and once with the cookies of a
//!   request it is about to believe, which carry the proxy's own sign-in. A proxy that sets the
//!   headers answers with its sign-in page or a refusal, or passes the request on with its own
//!   values in place of the made-up ones (`guarded`). A made-up value that arrives means the proxy
//!   leaves that header to the visitor (`open`), and then no header signs anybody in. A server that
//!   cannot reach its own address finds `unreachable`, which signs nobody in either, unless
//!   `EMUSERVER_PROXY_AUTH_UNCHECKED=true`.
//!
//! The page sends the same made-up headers from the browser of everybody the proxy signs in, and a
//! made-up value that arrives that way holds the headers off for [`FORGED_HOLD`]. A `guarded` result
//! is kept for [`GUARDED`] and renewed in the background while it is used; any other is tried again
//! after [`RETRY`], so a proxy that was put right is believed soon.
//!
//! This follows SealSkin's `proxy_auth` (MPL-2.0, the Selkies project), which works the same way.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::{Value, json};

use crate::net::{self, Proxies};
use crate::signin::Settings;

/// What the check asks for, which [`answer`] answers.
pub const CHECK_PATH: &str = "/api/auth/proxy";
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
    kept: Mutex<Kept>,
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

/// What a request carried when it arrived, for the check and for the page: the names of the
/// sign-in headers, those that carried the made-up value, and whether it came from a trusted proxy.
/// A made-up value that arrived through a trusted proxy is kept: the proxy left it to the visitor.
pub fn answer(check: &Check, settings: &Settings, proxies: &Proxies, headers: &HeaderMap) -> Value {
    let wanted = names(settings);
    let forged: Vec<String> = wanted
        .iter()
        .filter(|name| {
            headers
                .get(name.as_str())
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains(FORGED))
        })
        .cloned()
        .collect();
    let trusted = proxies.trusts_peer(headers);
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
    json!({ "emuserver": MARK, "headers": wanted, "forged": forged, "trusted": trusted })
}

/// What an answer to the check says: the proxy signed the request in or refused it (`None`), or the
/// request came through with the headers that arrived made up.
fn read(status: u16, body: &str) -> Option<Vec<String>> {
    if !(200..300).contains(&status) {
        return None;
    }
    let value: Value = serde_json::from_str(body).ok()?;
    if value.get("emuserver").and_then(Value::as_str) != Some(MARK) {
        // Another page, such as the provider's sign-in page served as 200.
        return None;
    }
    Some(
        value
            .get("forged")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Asks the server's own public address with made-up sign-in headers, and the cookies given.
fn probe(url: &str, names: &[String], cookies: &str) -> Result<Option<Vec<String>>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent
        .get(format!("{}{CHECK_PATH}", url.trim_end_matches('/')))
        .header("cache-control", "no-store");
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

/// The whole check: without cookies, then with those given.
pub fn run(url: &str, names: &[String], cookies: &str) -> Outcome {
    let outcome = |state, detail: String| Outcome {
        state,
        detail,
        at: now_secs(),
    };
    if url.is_empty() {
        return outcome(
            "unreachable",
            "The server does not know its public address: set EMUSERVER_PUBLIC_URL".into(),
        );
    }
    let mut asked = vec![""];
    if !cookies.is_empty() {
        asked.push(cookies);
    }
    for cookies in asked {
        match probe(url, names, cookies) {
            Err(e) => {
                return outcome(
                    "unreachable",
                    format!("{url}{CHECK_PATH} could not be reached from the server: {e}"),
                );
            }
            Ok(Some(forged)) if !forged.is_empty() => {
                let with = if cookies.is_empty() {
                    "with no sign-in"
                } else {
                    "for a signed-in browser"
                };
                return outcome(
                    "open",
                    format!(
                        "The proxy passes {} on as a visitor sent it ({with}): it does not set it for this site",
                        forged.join(", ")
                    ),
                );
            }
            Ok(_) => {}
        }
    }
    outcome(
        "guarded",
        "The proxy sets the sign-in headers itself".into(),
    )
}

impl Check {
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
            "result": kept.result,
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
        let url = net::public_url(proxies, headers);
        let key = key_of(settings, &url);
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
                url,
                if cookies_due { cookies } else { String::new() },
            );
            return guarded;
        }
        guarded
    }

    fn start(self: &Arc<Self>, settings: &Settings, url: String, cookies: String) {
        let check = Arc::clone(self);
        let names = names(settings);
        let key = key_of(settings, &url);
        let work = move || {
            let outcome = run(&url, &names, &cookies);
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
        let url = net::public_url(proxies, headers);
        let key = key_of(settings, &url);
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
        let asked = url.clone();
        let outcome = tokio::task::spawn_blocking(move || run(&asked, &names, &cookies))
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
                    "passes_on" => ("200 OK", forged(&["Remote-User", "Remote-Groups"])),
                    "drops" => ("200 OK", forged(&[])),
                    "cookie" if text.contains("\r\ncookie: authelia_session=valid") => {
                        ("200 OK", forged(&["Remote-Groups"]))
                    }
                    "cookie" => ("401 Unauthorized", String::new()),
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

    #[test]
    fn the_check_finds_how_the_proxy_is_set_up() {
        assert_eq!(run(&entrance("signs_in"), &names(), "").state, "guarded");
        assert_eq!(run(&entrance("drops"), &names(), "").state, "guarded");
        let open = run(&entrance("passes_on"), &names(), "");
        assert_eq!(open.state, "open");
        assert!(open.detail.contains("Remote-User, Remote-Groups"));
        let cookie = entrance("cookie");
        assert_eq!(run(&cookie, &names(), "").state, "guarded");
        assert_eq!(
            run(&cookie, &names(), "authelia_session=valid").state,
            "open",
            "the groups header of a signed-in visitor"
        );
        assert_eq!(run("http://127.0.0.1:1", &names(), "").state, "unreachable");
        assert_eq!(run("", &names(), "").state, "unreachable");
    }

    fn from(peer: &str, url: &str, more: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(net::PEER_HEADER, HeaderValue::from_str(peer).unwrap());
        let host = url.trim_start_matches("http://");
        headers.insert("x-forwarded-host", HeaderValue::from_str(host).unwrap());
        for (name, value) in more {
            headers.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[tokio::test]
    async fn the_headers_count_only_from_a_trusted_proxy_that_the_check_found_guarded() {
        let (proxies, _) = Proxies::parse("127.0.0.1");
        let settings = settings();
        let check = Arc::new(Check::default());
        let guarded = entrance("signs_in");
        let request = from(
            "127.0.0.1",
            &guarded,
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
        let stranger = from("203.0.113.9", &guarded, &[("remote-user", "alice")]);
        assert!(
            !check.believed(&settings, &proxies, &stranger),
            "an address that is no proxy"
        );
        // A browser's made-up value comes through: the headers are held off.
        answer(
            &check,
            &settings,
            &proxies,
            &from("127.0.0.1", &guarded, &[("remote-groups", FORGED)]),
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

        let open = entrance("passes_on");
        let through_open = from("127.0.0.1", &open, &[("remote-user", "alice")]);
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
    }

    #[test]
    fn what_arrived_is_said_and_a_made_up_name_signs_nobody_in() {
        let (proxies, _) = Proxies::parse("10.0.0.5");
        let check = Check::default();
        let mut headers = HeaderMap::new();
        headers.insert(net::PEER_HEADER, HeaderValue::from_static("10.0.0.5"));
        headers.insert("remote-user", HeaderValue::from_static(FORGED));
        let said = answer(&check, &settings(), &proxies, &headers);
        assert_eq!(said["forged"], json!(["Remote-User"]));
        assert_eq!(said["trusted"], true);
        assert_eq!(named(&settings(), &headers), None);
        assert_eq!(read(302, ""), None);
        assert_eq!(read(200, "<html>sign in</html>"), None);
        assert_eq!(
            read(
                200,
                &json!({ "emuserver": MARK, "forged": ["X"] }).to_string()
            ),
            Some(vec!["X".into()])
        );
    }
}
