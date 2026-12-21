//! Signing in from elsewhere, against the real program: a reverse proxy that signs people in, and an
//! OpenID Connect provider, each a made-up one on loopback.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};

struct Server {
    _home: tempfile::TempDir,
    child: Child,
    url: String,
    root: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a port")
        .port()
}

/// An answer: its status, its headers (names in lower case), and its body.
struct Answer {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// The value of a cookie that the answer sets.
    fn cookie(&self, name: &str) -> Option<String> {
        let all = self.headers.get("set-cookie")?;
        all.split('\n').find_map(|c| {
            c.strip_prefix(&format!("{name}="))
                .map(|v| v.split(';').next().unwrap_or("").to_owned())
        })
    }
}

fn send(method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Answer {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if !body.is_empty() {
        request = request.header("content-type", "application/json");
    }
    let mut answer = agent
        .run(request.body(body.as_bytes().to_vec()).expect("a request"))
        .expect("an answer");
    let mut kept: HashMap<String, String> = HashMap::new();
    for (name, value) in answer.headers() {
        let entry = kept.entry(name.as_str().to_owned()).or_default();
        if !entry.is_empty() {
            entry.push('\n');
        }
        entry.push_str(value.to_str().unwrap_or(""));
    }
    let status = answer.status().as_u16();
    let body = answer.body_mut().read_to_string().unwrap_or_default();
    Answer {
        status,
        headers: kept,
        body,
    }
}

fn get(url: &str, headers: &[(&str, &str)]) -> Answer {
    send("GET", url, headers, "")
}

impl Server {
    fn start(env: &[(&str, String)]) -> Self {
        Self::start_on(free_port(), env)
    }

    fn start_on(port: u16, env: &[(&str, String)]) -> Self {
        let home = tempfile::tempdir().expect("a folder");
        for folder in ["library", "web", "cores", "data"] {
            std::fs::create_dir_all(home.path().join(folder)).expect("a folder");
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_emuserver"));
        command
            .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
            .env("EMUSERVER_CORE_DOWNLOADS", "off")
            .env("EMUSERVER_DATA_DIR", home.path().join("data"))
            .env("EMUSERVER_ROMS_DIR", home.path().join("library"))
            .env("EMUSERVER_CORES_DIR", home.path().join("cores"))
            .env("EMUSERVER_WEB_DIR", home.path().join("web"))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (name, value) in env {
            command.env(name, value);
        }
        let child = command.spawn().expect("the server");
        let url = format!("http://127.0.0.1:{port}");
        let end = Instant::now() + Duration::from_secs(15);
        while ureq::get(format!("{url}/api/auth/config")).call().is_err() {
            assert!(Instant::now() < end, "the server did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let root = std::fs::read_to_string(home.path().join("data/root_key"))
            .expect("the root key")
            .trim()
            .to_owned();
        Self {
            _home: home,
            child,
            url,
            root,
        }
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.root)
    }
}

/// A request as the made-up servers read it: its method, path, headers and body.
type Request = (String, String, Vec<(String, String)>, Vec<u8>);

/// Reads an HTTP request: its method, path, headers (in lower case) and body.
fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            l.split_once(':')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some((method, path, headers, body))
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(String, String)], body: &str) {
    let mut head = format!(
        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    let _ = stream.write_all(format!("{head}\r\n{body}").as_bytes());
}

/// A reverse proxy in forward-auth mode in front of `backend`: a browser with the cookie
/// `sso=<name>` is signed in as that person, whose groups it names (`admins` for alice), and the
/// sign-in headers a visitor sends are always replaced. Any other browser is sent to its sign-in
/// page.
fn forward_auth_proxy(listener: TcpListener, backend: String) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let backend = backend.clone();
            std::thread::spawn(move || {
                let Some((method, path, headers, body)) = read_request(&mut stream) else {
                    return;
                };
                let cookie = headers
                    .iter()
                    .find(|(k, _)| k == "cookie")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let Some(name) = cookie
                    .split(';')
                    .find_map(|c| c.trim().strip_prefix("sso=").map(str::to_owned))
                else {
                    respond(
                        &mut stream,
                        302,
                        &[("location".into(), "https://auth.example/".into())],
                        "",
                    );
                    return;
                };
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .http_status_as_error(false)
                    .max_redirects(0)
                    .build()
                    .into();
                let mut request = ureq::http::Request::builder()
                    .method(method.as_str())
                    .uri(format!("{backend}{path}"));
                for (k, v) in &headers {
                    if !matches!(
                        k.as_str(),
                        "remote-user" | "remote-groups" | "host" | "content-length" | "connection"
                    ) {
                        request = request.header(k.as_str(), v.as_str());
                    }
                }
                let groups = if name == "alice" {
                    "admins,players"
                } else {
                    "players"
                };
                request = request
                    .header("Remote-User", name.as_str())
                    .header("Remote-Groups", groups);
                let Ok(mut answer) = agent.run(request.body(body).expect("a request")) else {
                    respond(&mut stream, 502, &[], "");
                    return;
                };
                let status = answer.status().as_u16();
                let kept: Vec<(String, String)> = answer
                    .headers()
                    .iter()
                    .filter(|(k, _)| matches!(k.as_str(), "content-type" | "set-cookie"))
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
                    .collect();
                let text = answer.body_mut().read_to_string().unwrap_or_default();
                respond(&mut stream, status, &kept, &text);
            });
        }
    });
}

fn proxy_env(public: &str) -> Vec<(&'static str, String)> {
    vec![
        ("EMUSERVER_TRUSTED_PROXIES", "127.0.0.1".into()),
        ("EMUSERVER_PROXY_AUTH_USER_HEADER", "Remote-User".into()),
        ("EMUSERVER_PROXY_AUTH_GROUPS_HEADER", "Remote-Groups".into()),
        ("EMUSERVER_ADMIN_GROUP", "admins".into()),
        ("EMUSERVER_HOLD_NEW_USERS", "false".into()),
        ("EMUSERVER_PUBLIC_URL", public.into()),
    ]
}

#[test]
fn a_proxy_that_signs_people_in_is_believed_once_the_check_finds_it_sets_the_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let proxy = format!("http://{}", listener.local_addr().expect("an address"));
    let port = free_port();
    let server = Server::start_on(port, &proxy_env(&proxy));
    forward_auth_proxy(listener, server.url.clone());

    let alice = get(
        &format!("{proxy}/api/me"),
        &[("cookie", "sso=alice"), ("Remote-User", "mallory")],
    );
    let me = alice.json();
    assert_eq!(me["authenticated"], true, "{me}");
    assert_eq!(me["user"], "alice");
    assert_eq!(me["via"], "proxy");
    assert_eq!(me["is_admin"], true, "alice is in the admins' group");
    let bob = get(
        &format!("{proxy}/api/me"),
        &[("cookie", "sso=bob"), ("Remote-Groups", "admins")],
    );
    assert_eq!(bob.json()["user"], "bob");
    assert_eq!(
        bob.json()["is_admin"],
        false,
        "a visitor's own groups header is replaced"
    );
    assert_eq!(
        get(&format!("{proxy}/api/me"), &[]).status,
        302,
        "the proxy's sign-in page"
    );

    // An admin of the proxy sees the settings, and the check's result.
    let view = get(
        &format!("{proxy}/api/server/signin"),
        &[("cookie", "sso=alice")],
    )
    .json();
    assert_eq!(view["proxy"]["result"]["state"], "guarded", "{view}");
    assert_eq!(view["arrival"]["trusted"], true);
    assert!(
        view["logins"]
            .as_array()
            .expect("logins")
            .iter()
            .any(|l| l["login"] == "bob")
    );
    assert_eq!(
        get(
            &format!("{proxy}/api/server/signin"),
            &[("cookie", "sso=bob")]
        )
        .status,
        403
    );

    // Straight to the server, which is not the proxy's address but the same one here: the headers
    // are trusted by address, so only the check keeps them out. A page of another site is refused.
    let cross = get(
        &format!("{proxy}/api/games"),
        &[("cookie", "sso=bob"), ("origin", "https://evil.example")],
    );
    assert_eq!(cross.status, 401, "a request of another site");
    // The root key still signs in, and wins over the proxy's person.
    let root = get(
        &format!("{proxy}/api/me"),
        &[("cookie", "sso=bob"), ("authorization", &server.bearer())],
    )
    .json();
    assert_eq!(root["profile_id"], "admin");
    // Signing out of a proxy's sign-in is the proxy's.
    let out = send(
        "POST",
        &format!("{proxy}/api/auth/logout"),
        &[("cookie", "sso=bob")],
        "",
    );
    assert_eq!(out.json()["logout_url"], Value::Null);
}

#[test]
fn a_proxy_that_passes_a_visitors_headers_on_signs_nobody_in() {
    // No proxy at all: the server's own address passes the made-up headers on, as a proxy that
    // does not set them would.
    let port = free_port();
    let me = format!("http://127.0.0.1:{port}");
    let server = Server::start_on(port, &proxy_env(&me));
    let forged = get(
        &format!("{me}/api/me"),
        &[("Remote-User", "alice"), ("Remote-Groups", "admins")],
    )
    .json();
    assert_eq!(forged["authenticated"], false, "{forged}");
    let view = get(
        &format!("{me}/api/server/signin"),
        &[("authorization", &server.bearer())],
    )
    .json();
    assert_eq!(view["proxy"]["result"]["state"], "open", "{view}");
    assert!(
        view["proxy"]["result"]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("Remote-User")
    );
    assert_eq!(
        get(&format!("{me}/api/games"), &[("Remote-User", "alice")]).status,
        401
    );
    // An address that is not trusted is not even asked about.
    let other = Server::start(&[("EMUSERVER_PROXY_AUTH_USER_HEADER", "Remote-User".into())]);
    assert_eq!(
        get(
            &format!("{}/api/me", other.url),
            &[("Remote-User", "alice")]
        )
        .json()["authenticated"],
        false
    );
    let config = get(&format!("{}/api/auth/config", other.url), &[]).json();
    assert!(
        config["proxy"].is_null() && config["oidc"].is_null() && config["root"] == true,
        "{config}"
    );
}

/// A made-up OpenID Connect provider. The next ID token says what `claims` holds, with the nonce
/// of the last authorize request.
struct Provider {
    issuer: String,
    claims: Arc<Mutex<Value>>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Provider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let issuer = format!("http://{}", listener.local_addr().expect("an address"));
        let rng = SystemRandom::new();
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).expect("a key");
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .expect("a key");
        let point = key.public_key().as_ref().to_vec();
        let jwk = json!({ "kty": "EC", "crv": "P-256", "kid": "k1", "alg": "ES256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) });
        let claims = Arc::new(Mutex::new(json!({})));
        let (kept, iss) = (claims.clone(), issuer.clone());
        let nonce = Arc::new(Mutex::new(String::new()));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let Some((_, path, _, _)) = read_request(&mut stream) else {
                    continue;
                };
                let body = if path.starts_with("/.well-known/openid-configuration") {
                    json!({ "issuer": iss, "authorization_endpoint": format!("{iss}/authorize"),
                        "token_endpoint": format!("{iss}/token"), "jwks_uri": format!("{iss}/jwks"),
                        "end_session_endpoint": format!("{iss}/logout") })
                } else if path == "/jwks" {
                    json!({ "keys": [jwk] })
                } else if let Some(query) = path.strip_prefix("/authorize?") {
                    let found = query
                        .split('&')
                        .find_map(|p| p.strip_prefix("nonce="))
                        .unwrap_or("");
                    *nonce.lock().expect("nonce") = found.to_owned();
                    json!({})
                } else if path == "/token" {
                    let mut claims = kept.lock().expect("claims").clone();
                    claims["iss"] = json!(iss);
                    claims["aud"] = json!("emuserver");
                    claims["exp"] = json!(now() + 300);
                    claims["nonce"] = json!(nonce.lock().expect("nonce").clone());
                    let head =
                        URL_SAFE_NO_PAD.encode(json!({ "alg": "ES256", "kid": "k1" }).to_string());
                    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
                    let signed = format!("{head}.{payload}");
                    let sig = key
                        .sign(&SystemRandom::new(), signed.as_bytes())
                        .expect("a signature");
                    json!({ "access_token": "at", "token_type": "Bearer",
                        "id_token": format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())) })
                } else {
                    json!({})
                };
                respond(
                    &mut stream,
                    200,
                    &[("content-type".into(), "application/json".into())],
                    &body.to_string(),
                );
            }
        });
        Self { issuer, claims }
    }

    /// The browser's whole way through the provider, as `who`: the session cookie it ends with,
    /// or where the page was sent with the reason.
    fn sign_in(&self, server: &Server, who: Value) -> Result<String, String> {
        *self.claims.lock().expect("claims") = who;
        let login = get(&format!("{}/api/auth/oidc/login", server.url), &[]);
        assert_eq!(login.status, 302, "{}", login.body);
        let to = login
            .headers
            .get("location")
            .expect("the provider's address")
            .clone();
        assert!(
            to.starts_with(&format!("{}/authorize?", self.issuer)),
            "{to}"
        );
        let flow = login.cookie("ef_oidc").expect("the flow's cookie");
        let state = to
            .split('&')
            .find_map(|p| p.strip_prefix("state="))
            .expect("a state")
            .to_owned();
        get(&to, &[]);
        let back = get(
            &format!(
                "{}/api/auth/oidc/callback?state={state}&code=abc",
                server.url
            ),
            &[("cookie", &format!("ef_oidc={flow}"))],
        );
        assert_eq!(back.status, 200);
        match back.cookie("ef_session").filter(|c| !c.is_empty()) {
            Some(session) => Ok(format!("ef_session={session}")),
            None => Err(back
                .body
                .split("url=")
                .nth(1)
                .unwrap_or("")
                .split('"')
                .next()
                .unwrap_or("")
                .to_owned()),
        }
    }
}

#[test]
fn an_openid_connect_sign_in_makes_a_login_that_an_admin_lets_in() {
    let provider = Provider::start();
    let server = Server::start(&[
        ("EMUSERVER_OIDC_ISSUER", provider.issuer.clone()),
        ("EMUSERVER_OIDC_CLIENT_ID", "emuserver".into()),
        ("EMUSERVER_OIDC_CLIENT_SECRET", "s3cret".into()),
        ("EMUSERVER_OIDC_LABEL", "Authelia".into()),
        ("EMUSERVER_ADMIN_GROUP", "admins".into()),
    ]);
    let config = get(&format!("{}/api/auth/config", server.url), &[]).json();
    assert_eq!(config["oidc"]["label"], "Authelia");
    assert!(!config.to_string().contains("s3cret"));

    let bob = provider
        .sign_in(
            &server,
            json!({ "sub": "b-1", "preferred_username": "bob", "groups": ["players"] }),
        )
        .unwrap();
    let me = get(&format!("{}/api/me", server.url), &[("cookie", &bob)]).json();
    assert_eq!(
        (me["authenticated"].clone(), me["shut_out"].clone()),
        (json!(false), json!("held")),
        "{me}"
    );
    let held = get(&format!("{}/api/games", server.url), &[("cookie", &bob)]);
    assert_eq!(
        (held.status, held.json()["error"].clone()),
        (403, json!("held"))
    );

    // The root lets bob in.
    let view = get(
        &format!("{}/api/server/signin", server.url),
        &[("authorization", &server.bearer())],
    )
    .json();
    let login = view["logins"]
        .as_array()
        .expect("logins")
        .iter()
        .find(|l| l["login"] == "bob")
        .expect("bob")
        .clone();
    assert_eq!(
        (
            login["held"].clone(),
            login["bound"].clone(),
            login["via"].clone()
        ),
        (json!(true), json!(true), json!("oidc"))
    );
    assert_eq!(
        view["settings"]["oidc_client_secret"]["value"], true,
        "a secret says only that it is set"
    );
    let id = login["profile_id"].as_str().expect("an id").to_owned();
    let patched = send(
        "PATCH",
        &format!("{}/api/server/profiles/{id}", server.url),
        &[("authorization", &server.bearer())],
        &json!({ "approve": true }).to_string(),
    );
    assert_eq!(patched.status, 200, "{}", patched.body);
    let me = get(&format!("{}/api/me", server.url), &[("cookie", &bob)]).json();
    assert_eq!(
        (
            me["authenticated"].clone(),
            me["via"].clone(),
            me["is_admin"].clone()
        ),
        (json!(true), json!("oidc"), json!(false))
    );
    assert_eq!(
        get(
            &format!("{}/api/server/signin", server.url),
            &[("cookie", &bob)]
        )
        .status,
        403
    );

    // Another account of the provider with bob's name is refused; alice of the admins' group is in.
    let other = provider.sign_in(
        &server,
        json!({ "sub": "b-2", "preferred_username": "bob" }),
    );
    assert_eq!(other.unwrap_err(), "../../../#signin-error=bound");
    let alice = provider
        .sign_in(
            &server,
            json!({ "sub": "a-1", "preferred_username": "alice", "groups": ["admins"] }),
        )
        .unwrap();
    let me = get(&format!("{}/api/me", server.url), &[("cookie", &alice)]).json();
    assert_eq!(
        (me["authenticated"].clone(), me["is_admin"].clone()),
        (json!(true), json!(true)),
        "{me}"
    );
    assert_eq!(
        get(
            &format!("{}/api/server/signin", server.url),
            &[("cookie", &alice)]
        )
        .status,
        200
    );

    // A flow that this browser did not start is refused.
    let login = get(&format!("{}/api/auth/oidc/login", server.url), &[]);
    let to = login.headers.get("location").expect("an address").clone();
    let state = to
        .split('&')
        .find_map(|p| p.strip_prefix("state="))
        .expect("a state")
        .to_owned();
    let stolen = get(
        &format!(
            "{}/api/auth/oidc/callback?state={state}&code=abc",
            server.url
        ),
        &[("cookie", "ef_oidc=mine")],
    );
    assert!(
        stolen.body.contains("#signin-error=flow"),
        "{}",
        stolen.body
    );

    // Signing out ends the sign-in.
    let out = send(
        "POST",
        &format!("{}/api/auth/logout", server.url),
        &[("cookie", &bob)],
        "",
    );
    assert_eq!(out.status, 200);
    assert_eq!(
        get(&format!("{}/api/me", server.url), &[("cookie", &bob)]).json()["authenticated"],
        false
    );
}

#[test]
fn an_admin_writes_the_sign_in_settings_and_the_root_key_can_be_switched_off() {
    let server = Server::start(&[]);
    let put = |body: Value| {
        send(
            "PUT",
            &format!("{}/api/server/signin", server.url),
            &[("authorization", &server.bearer())],
            &body.to_string(),
        )
    };
    let wrong = put(json!({ "root_sign_in": false }));
    assert_eq!(wrong.status, 400, "the environment's alone");
    let set = put(
        json!({ "oidc_issuer": "https://auth.example.com", "oidc_client_id": "emuserver",
        "oidc_client_secret": "hush", "oidc_label": "Pocket ID", "auto_sign_in": "oidc" }),
    );
    assert_eq!(set.status, 200, "{}", set.body);
    assert!(!set.body.contains("hush"), "a secret is never shown back");
    assert_eq!(set.json()["settings"]["oidc_issuer"]["from"], "page");
    let config = get(&format!("{}/api/auth/config", server.url), &[]).json();
    assert_eq!(
        (config["oidc"]["label"].clone(), config["auto"].clone()),
        (json!("Pocket ID"), json!("oidc"))
    );
    put(json!({ "oidc_issuer": "" }));
    assert!(
        get(&format!("{}/api/auth/config", server.url), &[]).json()["oidc"].is_null(),
        "empty hands it back"
    );

    let off = Server::start(&[("EMUSERVER_ROOT_SIGN_IN", "false".into())]);
    assert_eq!(
        get(
            &format!("{}/api/games", off.url),
            &[("authorization", &off.bearer())]
        )
        .status,
        401
    );
    let login = send(
        "POST",
        &format!("{}/api/auth/login", off.url),
        &[],
        &json!({ "key": off.root }).to_string(),
    );
    assert_eq!(login.status, 403);
    assert_eq!(
        get(&format!("{}/api/auth/config", off.url), &[]).json()["root"],
        false
    );
}
