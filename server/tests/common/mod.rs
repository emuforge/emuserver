//! What the tests of signing in share: the real server with a made-up library, a reverse proxy that
//! signs people in, an OpenID Connect provider and a WebSocket, all on loopback.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{self, Message, WebSocket, client::IntoClientRequest as _};

pub struct Server {
    pub home: tempfile::TempDir,
    child: Child,
    pub url: String,
    pub root: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A port for a server of a test. It is not one that a connection takes for its own end, which are
/// from 32768 up on Linux, nor one that this program gave before: two servers on one port are one
/// that stops, and a test that talks to the other's.
pub fn free_port() -> u16 {
    static GIVEN: AtomicU32 = AtomicU32::new(0);
    loop {
        let next = std::process::id().wrapping_mul(97).wrapping_add(GIVEN.fetch_add(1, Ordering::Relaxed));
        let port = 11_000 + (next % 20_000) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// Ends this program when the one that started it is gone, also one that was killed: a stand-in for
/// `emuserver-session` ends with its server, as that does.
pub fn end_with_parent() {
    let parent = std::os::unix::process::parent_id();
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == parent {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::process::exit(0);
    });
}

/// An answer: its status, its headers (names in lower case), and its body.
pub struct Answer {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// The value of a cookie that the answer sets.
    pub fn cookie(&self, name: &str) -> Option<String> {
        let all = self.headers.get("set-cookie")?;
        all.split('\n').find_map(|c| {
            c.strip_prefix(&format!("{name}="))
                .map(|v| v.split(';').next().unwrap_or("").to_owned())
        })
    }
}

pub fn send(method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Answer {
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

pub fn get(url: &str, headers: &[(&str, &str)]) -> Answer {
    send("GET", url, headers, "")
}

impl Server {
    pub fn start(env: &[(&str, String)]) -> Self {
        Self::start_on(free_port(), env)
    }

    pub fn start_on(port: u16, env: &[(&str, String)]) -> Self {
        Self::start_in(tempfile::tempdir().expect("a folder"), port, env)
    }

    pub fn start_in_dir(home: tempfile::TempDir, env: &[(&str, String)]) -> Self {
        Self::start_in(home, free_port(), env)
    }

    /// A server that streams a made-up game, `Game`, with [`fake_session`].
    pub fn start_streaming(env: &[(&'static str, String)]) -> Self {
        let home = tempfile::tempdir().expect("a folder");
        std::fs::create_dir_all(home.path().join("library/nes")).expect("a folder");
        let game: Vec<u8> = b"NES\x1a".iter().copied().chain((0..4096u32).map(|n| (n * 7) as u8)).collect();
        std::fs::write(home.path().join("library/nes/Game.nes"), game).expect("a game");
        let mut all = fake_session(home.path());
        all.extend_from_slice(env);
        let server = Self::start_in(home, free_port(), &all);
        let end = Instant::now() + Duration::from_secs(60);
        while server.game().is_none() {
            assert!(Instant::now() < end, "the library did not get there");
            std::thread::sleep(Duration::from_millis(20));
        }
        server
    }

    /// The id of its game, once the server knows what it is.
    pub fn game(&self) -> Option<String> {
        let games = self.get(&self.root, "/api/games").json();
        let game = games.as_array()?.first()?;
        (!game["game"].is_null()).then(|| game["id"].as_str().map(str::to_owned))?
    }

    /// Opens a room around its game, and gives its id and the tokens of its links (play, watch).
    pub fn room(&self, who: &str) -> (String, String, String) {
        let game = self.game().expect("a game");
        let made = self.ask(who, "POST", "/api/rooms", &json!({ "game_id": game }));
        assert_eq!(made.status, 201, "{}", made.body);
        let made = made.json();
        let text = |v: &Value| v.as_str().expect("text").to_owned();
        (text(&made["room"]), text(&made["links"]["play"]), text(&made["links"]["watch"]))
    }

    fn start_in(home: tempfile::TempDir, port: u16, env: &[(&str, String)]) -> Self {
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
            .stderr(std::fs::File::create(home.path().join("log")).expect("a log"));
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command.spawn().expect("the server");
        let url = format!("http://127.0.0.1:{port}");
        let end = Instant::now() + Duration::from_secs(60);
        while ureq::get(format!("{url}/api/auth/config")).call().is_err() {
            if let Some(status) = child.try_wait().expect("its state") {
                panic!("the server stopped ({status}): {}", std::fs::read_to_string(home.path().join("log")).unwrap_or_default());
            }
            assert!(Instant::now() < end, "the server did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let root = std::fs::read_to_string(home.path().join("data/root_key"))
            .expect("the root key")
            .trim()
            .to_owned();
        Self {
            home,
            child,
            url,
            root,
        }
    }

    /// The same server, stopped and started again.
    pub fn again(mut self, port: u16, env: &[(&str, String)]) -> Self {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let home = std::mem::replace(&mut self.home, tempfile::tempdir().expect("a folder"));
        Self::start_in(home, port, env)
    }

    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.root)
    }

    /// What the server wrote to its log.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.home.path().join("log")).unwrap_or_default()
    }

    /// A request with a key, or with a cookie (`name=value`).
    pub fn ask(&self, who: &str, method: &str, path: &str, body: &Value) -> Answer {
        let bearer = format!("Bearer {who}");
        let way = match who {
            "" => None,
            cookie if cookie.contains('=') => Some(("cookie", cookie)),
            _ => Some(("authorization", bearer.as_str())),
        };
        let body = if body.is_null() { String::new() } else { body.to_string() };
        send(method, &format!("{}{path}", self.url), way.as_slice(), &body)
    }

    pub fn get(&self, who: &str, path: &str) -> Answer {
        self.ask(who, "GET", path, &Value::Null)
    }

    /// A new profile, and a device key of it: the profile's id, the key and the key's id.
    pub fn person(&self, name: &str) -> (String, String, String) {
        let made = self.ask(&self.root, "POST", "/api/server/profiles", &json!({ "name": name })).json();
        let profile = made["id"].as_str().expect("a profile").to_owned();
        let body = json!({ "name": "phone", "profile_id": profile });
        let made = self.ask(&self.root, "POST", "/api/server/keys", &body).json();
        let text = |v: &Value| v.as_str().expect("text").to_owned();
        (profile, text(&made["key"]), text(&made["info"]["id"]))
    }

    /// Signs a browser in with a key, and gives its cookie.
    pub fn sign_in(&self, key: &str) -> String {
        let answer = self.ask("", "POST", "/api/auth/login", &json!({ "key": key }));
        format!("ef_session={}", answer.cookie("ef_session").expect("a session"))
    }

    /// Opens a WebSocket, with a key, a cookie or nothing: or the status that it is refused with.
    pub fn socket(&self, who: &str, path: &str) -> Result<Socket, u16> {
        self.socket_with(who, path, &[])
    }

    pub fn socket_with(&self, who: &str, path: &str, more: &[(&'static str, &str)]) -> Result<Socket, u16> {
        let mut request =
            format!("{}{path}", self.url.replacen("http", "ws", 1)).into_client_request().expect("a request");
        let headers = request.headers_mut();
        if who.contains('=') {
            headers.insert("cookie", who.parse().expect("a cookie"));
        } else if !who.is_empty() {
            headers.insert("authorization", format!("Bearer {who}").parse().expect("a key"));
        }
        for (name, value) in more {
            headers.insert(*name, value.parse().expect("a header"));
        }
        let stream = TcpStream::connect(self.url.trim_start_matches("http://")).expect("the server");
        stream.set_read_timeout(Some(Duration::from_secs(60))).expect("a timeout");
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => Ok(Socket(socket)),
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(answer))) => {
                Err(answer.status().as_u16())
            }
            Err(e) => panic!("{path}: {e}"),
        }
    }
}

/// An open WebSocket.
pub struct Socket(WebSocket<TcpStream>);

impl Socket {
    pub fn say(&mut self, text: &str) {
        self.0.send(Message::text(text)).expect("a message goes out");
    }

    /// The next message of a type, or nothing where the socket closes first.
    pub fn hear(&mut self, kind: &str) -> Option<Value> {
        self.next(|text| {
            let value: Value = serde_json::from_str(text).ok()?;
            (value["type"] == kind).then_some(value)
        })
    }

    /// The next text that `want` takes something from.
    pub fn next<T>(&mut self, want: impl Fn(&str) -> Option<T>) -> Option<T> {
        loop {
            match self.0.read() {
                Ok(Message::Text(text)) => {
                    if let Some(found) = want(&text) {
                        return Some(found);
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    panic!("nothing came for a minute");
                }
                Err(_) => return None,
            }
        }
    }

    /// Whether the server closes it, within a minute.
    pub fn closes(&mut self) -> bool {
        self.next(|_| None::<()>).is_none()
    }

    /// Whether it is open now: what is asked on it is answered.
    pub fn answers(&mut self) -> bool {
        self.0.send(Message::Ping("x".into())).is_ok()
            && loop {
                match self.0.read() {
                    Ok(Message::Pong(_)) => break true,
                    Ok(_) => {}
                    Err(_) => break false,
                }
            }
    }
}

/// A request as the made-up servers read it: its method, path, headers and body.
pub type Request = (String, String, Vec<(String, String)>, Vec<u8>);

/// Reads an HTTP request: its method, path, headers (in lower case) and body.
pub fn read_request(stream: &mut TcpStream) -> Option<Request> {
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

pub fn respond(stream: &mut TcpStream, status: u16, headers: &[(String, String)], body: &str) {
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
pub fn forward_auth_proxy(listener: TcpListener, backend: String) {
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

pub fn proxy_env(public: &str) -> Vec<(&'static str, String)> {
    vec![
        ("EMUSERVER_TRUSTED_PROXIES", "127.0.0.1".into()),
        ("EMUSERVER_PROXY_AUTH_USER_HEADER", "Remote-User".into()),
        ("EMUSERVER_PROXY_AUTH_GROUPS_HEADER", "Remote-Groups".into()),
        ("EMUSERVER_ADMIN_GROUP", "admins".into()),
        ("EMUSERVER_HOLD_NEW_USERS", "false".into()),
        ("EMUSERVER_PUBLIC_URL", public.into()),
    ]
}

/// A made-up OpenID Connect provider. The next ID token says what `claims` holds, with the nonce
/// of the last authorize request.
pub struct Provider {
    pub issuer: String,
    /// What the next ID token says. Its issuer, audience, times and nonce are right where this
    /// leaves them out. `alg` and `kid` go into its header, and `forged` breaks its signature.
    claims: Arc<Mutex<Value>>,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Provider {
    pub fn start() -> Self {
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
                    let right = json!({ "iss": iss, "aud": "emuserver", "exp": now() + 300, "iat": now(),
                        "nonce": nonce.lock().expect("nonce").clone() });
                    for (name, value) in right.as_object().expect("claims") {
                        if claims.get(name).is_none() {
                            claims[name] = value.clone();
                        }
                    }
                    let mut take = |name: &str| claims.as_object_mut().and_then(|c| c.remove(name));
                    let alg = take("alg").unwrap_or(json!("ES256"));
                    let kid = take("kid").unwrap_or(json!("k1"));
                    let forged = take("forged").is_some();
                    let head = URL_SAFE_NO_PAD.encode(json!({ "alg": alg, "kid": kid }).to_string());
                    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
                    let signed = format!("{head}.{payload}");
                    let what = if forged { "another text" } else { signed.as_str() };
                    let sig = key.sign(&SystemRandom::new(), what.as_bytes()).expect("a signature");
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
    pub fn sign_in(&self, server: &Server, who: Value) -> Result<String, String> {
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


/// A made-up `emuserver-session`, so that a game can be streamed with no core and no encoder: it says
/// back whatever it hears on its sockets, as `heard <text>`, and keeps a save when it is asked to.
/// The server starts it as a script, which runs `emuserver_session` of the test's own program.
pub fn fake_session(server_home: &std::path::Path) -> Vec<(&'static str, String)> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = server_home.join("emuserver-session");
    let me = std::env::current_exe().expect("this program");
    let text = format!("#!/bin/sh\nFAKE_SESSION=\"$*\" exec '{}' --exact emuserver_session --ignored\n", me.display());
    std::fs::write(&script, text).expect("a script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("a program");
    let cores = server_home.join("native");
    std::fs::create_dir_all(&cores).expect("a folder");
    std::fs::write(cores.join(format!("libnesemu_core.{}", std::env::consts::DLL_EXTENSION)), "none").expect("a core");
    vec![
        ("EMUSERVER_SESSION_BIN", script.display().to_string()),
        ("EMUSERVER_NATIVE_CORES_DIR", cores.display().to_string()),
    ]
}

/// What the script of [`fake_session`] runs.
pub fn serve_session() {
    let Ok(args) = std::env::var("FAKE_SESSION") else { return };
    let after = |name: &str| {
        let mut words = args.split(' ').skip_while(|w| *w != name);
        words.nth(1).unwrap_or_default().to_owned()
    };
    let saves = after("--save-out");
    end_with_parent();
    let listener = std::os::unix::net::UnixListener::bind(after("--unix")).expect("the socket");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let saves = saves.clone();
        std::thread::spawn(move || {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    return;
                }
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).to_string();
            let key = head.lines().find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.eq_ignore_ascii_case("sec-websocket-key").then(|| value.trim().to_owned())
            });
            let Some(key) = key else {
                if head.starts_with("POST /internal/save") {
                    let _ = std::fs::write(&saves, "a battery save");
                }
                let body = json!({ "ok": true, "info": {}, "width": 256, "height": 240 }).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                return;
            };
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            let _ = write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n"
            );
            let mut socket = WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Server, None);
            while let Ok(message) = socket.read() {
                if let Message::Text(text) = message
                    && socket.send(Message::text(format!("heard {text}"))).is_err()
                {
                    break;
                }
            }
        });
    }
}
