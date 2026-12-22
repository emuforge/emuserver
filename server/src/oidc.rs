//! **Signing in with an OpenID Connect provider** (Authelia, Authentik, Keycloak, Pocket ID, Dex,
//! Google and others): the authorization code flow, with PKCE, a state and a nonce.
//!
//! [`Oidc::begin`] reads what the provider publishes (`/.well-known/openid-configuration`, kept an
//! hour), keeps a flow under a random state, and gives the address to send the browser to. The
//! state is also put into a cookie, so that the flow ends only in the browser that started it.
//! [`Oidc::finish`] takes the provider's code back, trades it at the token endpoint for an ID
//! token, and checks that token: its signature with the provider's published keys (RSA, RSA-PSS,
//! ECDSA P-256 and P-384, Ed25519, by `ring`), its issuer, its audience, its time and the flow's
//! nonce. A name or groups that the ID token leaves out are read from UserInfo.
//!
//! What it does with the person is [`crate::signin::ensure_login`]'s. Everything here blocks on
//! the network, so the server calls it from `spawn_blocking`.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::signin::Settings;

/// The cookie that binds a flow to the browser that started it.
pub const FLOW_COOKIE: &str = "ef_oidc";
/// Seconds a flow may take.
pub const FLOW_SECONDS: u64 = 600;
/// What the provider publishes is kept this long.
const CACHE: Duration = Duration::from_secs(3600);
/// Keys are fetched again for an unknown key at most this often.
const KEYS_AGAIN: Duration = Duration::from_secs(60);
/// Flows kept at most.
const MAX_FLOWS: usize = 1000;
/// Seconds the provider's clock may be off this one.
const SKEW: i64 = 120;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What a provider publishes of itself.
#[derive(Clone, Debug)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub userinfo_endpoint: String,
    pub end_session_endpoint: String,
    pub scopes_supported: Vec<String>,
    /// The client's secret goes into the form of the token request, for a provider that says it
    /// takes it there and not in a header.
    pub secret_in_form: bool,
}

struct Cached {
    /// The issuer that was asked, as the settings name it.
    asked: String,
    discovery: Discovery,
    fetched: Instant,
    keys: Vec<Value>,
    keys_fetched: Instant,
}

struct Flow {
    verifier: String,
    nonce: String,
    redirect_uri: String,
    started: Instant,
}

/// The person a provider signed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// The provider's name for them, from the setting's claim.
    pub name: String,
    /// The provider's account, the same whatever its name ([`crate::signin::account()`]).
    pub account: String,
    pub groups: Vec<String>,
}

/// The flows in progress and what the provider published.
#[derive(Default)]
pub struct Oidc {
    cached: Mutex<Option<Cached>>,
    flows: Mutex<HashMap<String, Flow>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a provider is asked with. Its certificate is checked against the roots that browsers trust,
/// or against `ca`, a file of certificates (PEM) of a provider with one of its own.
fn agent(ca: &str) -> Result<ureq::Agent, String> {
    use ureq::tls::{PemItem, RootCerts, TlsConfig, parse_pem};
    let mut tls = TlsConfig::builder();
    if !ca.is_empty() {
        let failed = |e: String| format!("EMUSERVER_OIDC_CA_FILE, {ca}: {e}");
        let text = std::fs::read(ca).map_err(|e| failed(e.to_string()))?;
        let certificates: Vec<_> = parse_pem(&text)
            .filter_map(|item| match item {
                Ok(PemItem::Certificate(certificate)) => Some(certificate),
                _ => None,
            })
            .collect();
        if certificates.is_empty() {
            return Err(failed("there is no certificate in it".into()));
        }
        tls = tls.root_certs(RootCerts::new_with_certs(&certificates));
    }
    Ok(ureq::Agent::config_builder()
        .tls_config(tls.build())
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(concat!("emuserver/", env!("CARGO_PKG_VERSION")))
        .build()
        .into())
}

/// Reads a JSON answer of at most a megabyte.
fn read_json(mut answer: ureq::http::Response<ureq::Body>, what: &str) -> Result<Value, String> {
    let status = answer.status().as_u16();
    let text = answer
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_string()
        .map_err(|e| format!("{what}: {e}"))?;
    if !(200..300).contains(&status) {
        let shown: String = text.chars().take(300).collect();
        return Err(format!("{what} answered {status}: {shown}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("{what} is not JSON: {e}"))
}

fn get_json(ca: &str, url: &str, bearer: Option<&str>, what: &str) -> Result<Value, String> {
    let mut request = agent(ca)?.get(url).header("accept", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", &format!("Bearer {token}"));
    }
    let answer = request
        .call()
        .map_err(|e| format!("{what} could not be reached: {e}"))?;
    read_json(answer, what)
}

/// Text as a URL's query or a form has it.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn with_query(base: &str, pairs: &[(&str, &str)]) -> String {
    let query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect();
    let joiner = if base.contains('?') { '&' } else { '?' };
    format!("{base}{joiner}{}", query.join("&"))
}

fn random_url_text(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("random generation failed: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// The address the provider sends the browser back to.
pub fn redirect_uri(public_url: &str) -> String {
    format!(
        "{}/api/auth/oidc/callback",
        public_url.trim_end_matches('/')
    )
}

fn text_of(doc: &Map<String, Value>, name: &str) -> String {
    doc.get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn discover(issuer: &str, ca: &str) -> Result<Discovery, String> {
    if !crate::signin::allowed_url(issuer) {
        return Err(format!(
            "The issuer '{issuer}' is not an https:// address (http:// only on this machine)"
        ));
    }
    let url = format!("{issuer}/.well-known/openid-configuration");
    let doc = get_json(ca, &url, None, "The provider's configuration")?;
    let doc = doc
        .as_object()
        .ok_or("The provider's configuration is no object")?;
    let ways = doc.get("token_endpoint_auth_methods_supported").and_then(Value::as_array);
    let takes = |way: &str| ways.is_some_and(|all| all.iter().any(|w| w.as_str() == Some(way)));
    let discovery = Discovery {
        secret_in_form: takes("client_secret_post") && !takes("client_secret_basic"),
        issuer: text_of(doc, "issuer"),
        authorization_endpoint: text_of(doc, "authorization_endpoint"),
        token_endpoint: text_of(doc, "token_endpoint"),
        jwks_uri: text_of(doc, "jwks_uri"),
        userinfo_endpoint: text_of(doc, "userinfo_endpoint"),
        end_session_endpoint: text_of(doc, "end_session_endpoint"),
        scopes_supported: doc
            .get("scopes_supported")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    };
    if discovery.issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return Err(format!(
            "The provider says its issuer is '{}', not '{issuer}' as set here",
            discovery.issuer
        ));
    }
    for (name, value) in [
        ("authorization_endpoint", &discovery.authorization_endpoint),
        ("token_endpoint", &discovery.token_endpoint),
        ("jwks_uri", &discovery.jwks_uri),
    ] {
        if value.is_empty() {
            return Err(format!("The provider's configuration has no {name}"));
        }
    }
    // The keys and the person come from these: read in the clear, anybody on the way writes them.
    for (name, value) in [
        ("authorization_endpoint", &discovery.authorization_endpoint),
        ("token_endpoint", &discovery.token_endpoint),
        ("jwks_uri", &discovery.jwks_uri),
        ("userinfo_endpoint", &discovery.userinfo_endpoint),
        ("end_session_endpoint", &discovery.end_session_endpoint),
    ] {
        if !value.is_empty() && !crate::signin::allowed_url(value) {
            return Err(format!("The provider's {name} is not an https:// address: '{value}'"));
        }
    }
    Ok(discovery)
}

fn fetch_keys(jwks_uri: &str, ca: &str) -> Result<Vec<Value>, String> {
    let set = get_json(ca, jwks_uri, None, "The provider's keys")?;
    Ok(set
        .get("keys")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Why a flow did not end in a sign-in. `code` is what the sign-in page is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub detail: String,
}

impl Failure {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl Oidc {
    /// What the provider published, from the cache while it is fresh and the issuer is the same.
    fn discovery(&self, settings: &Settings, fresh: bool) -> Result<Discovery, String> {
        if !settings.oidc_enabled() {
            return Err("No OpenID Connect provider is set up".into());
        }
        {
            let cached = lock(&self.cached);
            if let Some(c) = cached.as_ref()
                && !fresh
                && c.asked == settings.oidc_issuer
                && c.fetched.elapsed() < CACHE
            {
                return Ok(c.discovery.clone());
            }
        }
        let discovery = discover(&settings.oidc_issuer, &settings.oidc_ca_file)?;
        let keys = fetch_keys(&discovery.jwks_uri, &settings.oidc_ca_file)?;
        *lock(&self.cached) = Some(Cached {
            asked: settings.oidc_issuer.clone(),
            discovery: discovery.clone(),
            fetched: Instant::now(),
            keys,
            keys_fetched: Instant::now(),
        });
        Ok(discovery)
    }

    /// The published key with this id, fetched again once where it is not known.
    fn key(&self, kid: &str, kty: &str, ca: &str) -> Result<Value, String> {
        let pick = |keys: &[Value]| {
            let fits = |k: &&Value| {
                k.get("kty").and_then(Value::as_str) == Some(kty)
                    && k.get("use")
                        .and_then(Value::as_str)
                        .is_none_or(|u| u == "sig")
            };
            if kid.is_empty() {
                let all: Vec<&Value> = keys.iter().filter(fits).collect();
                return (all.len() == 1).then(|| all[0].clone());
            }
            keys.iter()
                .filter(fits)
                .find(|k| k.get("kid").and_then(Value::as_str) == Some(kid))
                .cloned()
        };
        let (found, uri, may_fetch) = {
            let cached = lock(&self.cached);
            let c = cached.as_ref().ok_or("The provider's keys are not known")?;
            (
                pick(&c.keys),
                c.discovery.jwks_uri.clone(),
                c.keys_fetched.elapsed() >= KEYS_AGAIN,
            )
        };
        if let Some(key) = found {
            return Ok(key);
        }
        if !may_fetch {
            return Err(format!("The provider has no key '{kid}'"));
        }
        let keys = fetch_keys(&uri, ca)?;
        let found = pick(&keys);
        if let Some(c) = lock(&self.cached).as_mut() {
            c.keys = keys;
            c.keys_fetched = Instant::now();
        }
        found.ok_or_else(|| format!("The provider has no key '{kid}'"))
    }

    /// Starts a flow: the address to send the browser to, and the state for its cookie.
    ///
    /// # Errors
    ///
    /// When no provider is set up, or what it publishes cannot be read.
    pub fn begin(
        &self,
        settings: &Settings,
        public_url: &str,
        force_login: bool,
    ) -> Result<(String, String), String> {
        let discovery = self.discovery(settings, false)?;
        let state = random_url_text(24)?;
        let nonce = random_url_text(24)?;
        let verifier = random_url_text(48)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let redirect = redirect_uri(public_url);
        let mut scopes: Vec<&str> = settings.oidc_scopes.split_whitespace().collect();
        if !scopes.contains(&"openid") {
            scopes.insert(0, "openid");
        }
        let scope = scopes.join(" ");
        let mut pairs = vec![
            ("response_type", "code"),
            ("client_id", settings.oidc_client_id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("scope", scope.as_str()),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        if force_login {
            pairs.push(("prompt", "login"));
        }
        let url = with_query(&discovery.authorization_endpoint, &pairs);
        let mut flows = lock(&self.flows);
        flows.retain(|_, f| f.started.elapsed() < Duration::from_secs(FLOW_SECONDS));
        if flows.len() >= MAX_FLOWS
            && let Some(oldest) = flows
                .iter()
                .min_by_key(|(_, f)| f.started)
                .map(|(k, _)| k.clone())
        {
            flows.remove(&oldest);
        }
        flows.insert(
            state.clone(),
            Flow {
                verifier,
                nonce,
                redirect_uri: redirect,
                started: Instant::now(),
            },
        );
        Ok((url, state))
    }

    /// Ends a flow with the provider's code: the person it signed in.
    ///
    /// # Errors
    ///
    /// [`Failure`] says why there is no sign-in.
    pub fn finish(
        &self,
        settings: &Settings,
        state: &str,
        cookie_state: &str,
        code: &str,
    ) -> Result<Person, Failure> {
        if state.is_empty()
            || !crate::auth::constant_time_eq(state.as_bytes(), cookie_state.as_bytes())
        {
            return Err(Failure::new(
                "flow",
                "The sign-in was started in another browser, or long ago",
            ));
        }
        let flow = lock(&self.flows)
            .remove(state)
            .filter(|f| f.started.elapsed() < Duration::from_secs(FLOW_SECONDS))
            .ok_or_else(|| {
                Failure::new("flow", "The sign-in took too long, or was used already")
            })?;
        let discovery = self
            .discovery(settings, false)
            .map_err(|e| Failure::new("provider", e))?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", flow.redirect_uri.as_str()),
            ("client_id", settings.oidc_client_id.as_str()),
            ("code_verifier", flow.verifier.as_str()),
        ];
        let mut request = agent(&settings.oidc_ca_file)
            .map_err(|e| Failure::new("provider", e))?
            .post(&discovery.token_endpoint)
            .header("accept", "application/json");
        if discovery.secret_in_form && !settings.oidc_client_secret.is_empty() {
            form.push(("client_secret", settings.oidc_client_secret.as_str()));
        } else if !settings.oidc_client_secret.is_empty() {
            let pair = format!(
                "{}:{}",
                encode(&settings.oidc_client_id),
                encode(&settings.oidc_client_secret)
            );
            let basic = base64::engine::general_purpose::STANDARD.encode(pair);
            request = request.header("authorization", &format!("Basic {basic}"));
        }
        let answer = request.send_form(form).map_err(|e| {
            Failure::new(
                "provider",
                format!("The token endpoint could not be reached: {e}"),
            )
        })?;
        let tokens =
            read_json(answer, "The token endpoint").map_err(|e| Failure::new("token", e))?;
        let id_token = tokens
            .get("id_token")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new("token", "The provider sent no ID token"))?;
        let claims = self.verify(settings, &discovery, id_token, &flow.nonce)?;
        let subject = claims
            .get("sub")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if subject.is_empty() {
            return Err(Failure::new("token", "The ID token names no account (sub)"));
        }
        let mut claims = claims;
        let by_email = settings.username_claim == "email";
        let wants = |claims: &Map<String, Value>| {
            !claims.contains_key(&settings.username_claim)
                || !claims.contains_key(&settings.groups_claim)
                || (by_email && !claims.contains_key("email_verified"))
        };
        if wants(&claims)
            && !discovery.userinfo_endpoint.is_empty()
            && let Some(access) = tokens.get("access_token").and_then(Value::as_str)
        {
            match get_json(&settings.oidc_ca_file, &discovery.userinfo_endpoint, Some(access), "UserInfo") {
                Ok(Value::Object(info))
                    if info.get("sub").and_then(Value::as_str) == Some(subject.as_str()) =>
                {
                    for (k, v) in info {
                        claims.entry(k).or_insert(v);
                    }
                }
                Ok(_) => log::warn!("UserInfo answered for another account, and is left aside"),
                Err(e) => log::warn!("{e}"),
            }
        }
        let name = match claims.get(&settings.username_claim) {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => {
                return Err(Failure::new(
                    "claim",
                    format!(
                        "The provider gave no '{}' for this account",
                        settings.username_claim
                    ),
                ));
            }
        };
        // An address that the provider did not check is what its account wrote there.
        let verified = match claims.get("email_verified") {
            Some(Value::Bool(yes)) => *yes,
            Some(Value::String(text)) => text == "true",
            _ => false,
        };
        if by_email && !verified {
            return Err(Failure::new(
                "claim",
                format!("The provider does not say that it checked the address '{name}' (email_verified)"),
            ));
        }
        Ok(Person {
            name,
            account: crate::signin::account(&discovery.issuer, &subject),
            groups: groups(claims.get(&settings.groups_claim)),
        })
    }

    /// Checks an ID token and gives its claims.
    fn verify(
        &self,
        settings: &Settings,
        discovery: &Discovery,
        token: &str,
        nonce: &str,
    ) -> Result<Map<String, Value>, Failure> {
        let bad =
            |detail: &str| Failure::new("token", format!("The ID token is not valid: {detail}"));
        let mut parts = token.split('.');
        let (Some(head), Some(body), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad("it is not a signed JWT"));
        };
        let decode = |part: &str| {
            URL_SAFE_NO_PAD
                .decode(part.trim_end_matches('='))
                .map_err(|_| bad("not base64url"))
        };
        let header: Value =
            serde_json::from_slice(&decode(head)?).map_err(|_| bad("its header"))?;
        let alg = header
            .get("alg")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kid = header
            .get("kid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if header.get("crit").is_some() {
            return Err(bad("it asks for more than this server knows (crit)"));
        }
        let kty = match alg {
            "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => "RSA",
            "ES256" | "ES384" => "EC",
            "EdDSA" => "OKP",
            other => return Err(bad(&format!("its algorithm '{other}' is not taken"))),
        };
        let key = self.key(kid, kty, &settings.oidc_ca_file).map_err(|e| Failure::new("token", e))?;
        let signed = format!("{head}.{body}");
        let signature = decode(sig)?;
        verify_signature(alg, &key, signed.as_bytes(), &signature).map_err(|e| bad(&e))?;
        let claims: Value =
            serde_json::from_slice(&decode(body)?).map_err(|_| bad("its claims"))?;
        let Value::Object(claims) = claims else {
            return Err(bad("its claims"));
        };
        let now = now_secs();
        if claims.get("iss").and_then(Value::as_str) != Some(discovery.issuer.as_str()) {
            return Err(bad("it is of another issuer"));
        }
        let audience: Vec<&str> = match claims.get("aud") {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !audience.contains(&settings.oidc_client_id.as_str()) {
            return Err(bad("it is for another client"));
        }
        let azp = claims.get("azp").and_then(Value::as_str);
        if azp.is_some_and(|azp| azp != settings.oidc_client_id)
            || (audience.len() > 1 && azp.is_none())
        {
            return Err(bad("it was given to another client"));
        }
        let time = |name: &str| claims.get(name).and_then(Value::as_f64).map(|t| t as i64);
        match time("exp") {
            Some(exp) if exp + SKEW > now => {}
            Some(_) => return Err(bad("it has expired; is this server's clock right?")),
            None => return Err(bad("it has no expiry")),
        }
        if time("iat").is_none() {
            return Err(bad("it does not say when it was made"));
        }
        if time("nbf").is_some_and(|nbf| nbf - SKEW > now)
            || time("iat").is_some_and(|iat| iat - SKEW > now)
        {
            return Err(bad("it is from the future; is this server's clock right?"));
        }
        let given = claims
            .get("nonce")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !crate::auth::constant_time_eq(given.as_bytes(), nonce.as_bytes()) {
            return Err(bad("it is of another sign-in"));
        }
        Ok(claims)
    }

    /// What **Test** shows of the provider: what it published, read anew.
    pub fn test(&self, settings: &Settings, public_url: &str) -> Value {
        match self.discovery(settings, true) {
            Err(error) => json!({ "ok": false, "error": error }),
            Ok(d) => {
                let keys = lock(&self.cached).as_ref().map_or(0, |c| c.keys.len());
                let asked: Vec<&str> = settings.oidc_scopes.split_whitespace().collect();
                let missing: Vec<&str> = asked
                    .iter()
                    .copied()
                    .filter(|s| {
                        !d.scopes_supported.is_empty() && !d.scopes_supported.iter().any(|t| t == s)
                    })
                    .collect();
                json!({
                    "ok": keys > 0,
                    "error": if keys == 0 { "The provider publishes no keys" } else { "" },
                    "issuer": d.issuer,
                    "authorization_endpoint": d.authorization_endpoint,
                    "token_endpoint": d.token_endpoint,
                    "userinfo_endpoint": d.userinfo_endpoint,
                    "end_session_endpoint": d.end_session_endpoint,
                    "keys": keys,
                    "scopes_not_offered": missing,
                    "redirect_uri": redirect_uri(public_url),
                })
            }
        }
    }

    /// Where to send a browser that signs out, to end its sign-in at the provider too, where the
    /// provider says how (RP-initiated logout).
    pub fn end_session_url(&self, settings: &Settings, public_url: &str) -> Option<String> {
        let cached = lock(&self.cached);
        let c = cached
            .as_ref()
            .filter(|c| c.asked == settings.oidc_issuer)?;
        let end = &c.discovery.end_session_endpoint;
        (!end.is_empty()).then(|| {
            let back = format!("{}/", public_url.trim_end_matches('/'));
            with_query(
                end,
                &[
                    ("client_id", &settings.oidc_client_id),
                    ("post_logout_redirect_uri", &back),
                ],
            )
        })
    }
}

/// The groups a claim lists: an array, or text with commas between them.
pub fn groups(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(all)) => all
            .iter()
            .filter_map(|g| match g {
                Value::String(s) => Some(s.trim().to_owned()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .filter(|g| !g.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn b64_field(key: &Value, name: &str) -> Result<Vec<u8>, String> {
    let text = key
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the key has no '{name}'"))?;
    URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| format!("the key's '{name}' is not base64url"))
}

/// Checks a JWS signature with a published key (a JWK).
fn verify_signature(
    alg: &str,
    key: &Value,
    message: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    use ring::signature as sig;
    let wrong = |_| "its signature is wrong".to_owned();
    if let Some(key_alg) = key.get("alg").and_then(Value::as_str)
        && key_alg != alg
    {
        return Err(format!("the key is for {key_alg}, not {alg}"));
    }
    match alg {
        "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => {
            let (n, e) = (b64_field(key, "n")?, b64_field(key, "e")?);
            let params: &sig::RsaParameters = match alg {
                "RS256" => &sig::RSA_PKCS1_2048_8192_SHA256,
                "RS384" => &sig::RSA_PKCS1_2048_8192_SHA384,
                "RS512" => &sig::RSA_PKCS1_2048_8192_SHA512,
                "PS256" => &sig::RSA_PSS_2048_8192_SHA256,
                "PS384" => &sig::RSA_PSS_2048_8192_SHA384,
                _ => &sig::RSA_PSS_2048_8192_SHA512,
            };
            sig::RsaPublicKeyComponents { n: &n, e: &e }
                .verify(params, message, signature)
                .map_err(wrong)
        }
        "ES256" | "ES384" => {
            let (curve, size, algorithm): (&str, usize, &sig::EcdsaVerificationAlgorithm) =
                if alg == "ES256" {
                    ("P-256", 32, &sig::ECDSA_P256_SHA256_FIXED)
                } else {
                    ("P-384", 48, &sig::ECDSA_P384_SHA384_FIXED)
                };
            if key.get("crv").and_then(Value::as_str) != Some(curve) {
                return Err(format!("the key is not on {curve}"));
            }
            let (x, y) = (b64_field(key, "x")?, b64_field(key, "y")?);
            if x.len() != size || y.len() != size {
                return Err("the key's point is not of its curve".into());
            }
            let mut point = Vec::with_capacity(1 + 2 * size);
            point.push(4);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            sig::UnparsedPublicKey::new(algorithm, point)
                .verify(message, signature)
                .map_err(wrong)
        }
        "EdDSA" => {
            if key.get("crv").and_then(Value::as_str) != Some("Ed25519") {
                return Err("only Ed25519 is taken for EdDSA".into());
            }
            sig::UnparsedPublicKey::new(&sig::ED25519, b64_field(key, "x")?)
                .verify(message, signature)
                .map_err(wrong)
        }
        other => Err(format!("its algorithm '{other}' is not taken")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Against a made-up provider on loopback, which signs its ID tokens with a P-256 key.

    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;

    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};

    use super::*;

    /// A provider: its issuer, and what the next ID token says (`claims`), changed by a test.
    pub struct Provider {
        pub issuer: String,
        pub claims: Arc<Mutex<Map<String, Value>>>,
        pub seen: Arc<Mutex<Vec<String>>>,
    }

    fn jwt(key: &EcdsaKeyPair, kid: &str, claims: &Value) -> String {
        let head =
            URL_SAFE_NO_PAD.encode(json!({ "alg": "ES256", "kid": kid, "typ": "JWT" }).to_string());
        let body = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signed = format!("{head}.{body}");
        let sig = key
            .sign(&SystemRandom::new(), signed.as_bytes())
            .expect("a signature");
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    impl Provider {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
            let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
            let rng = SystemRandom::new();
            let pkcs8 =
                EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let key =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .unwrap();
            let point = key.public_key().as_ref().to_vec();
            let jwk = json!({ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig",
                "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) });
            let claims = Arc::new(Mutex::new(Map::new()));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (kept, saw, iss) = (claims.clone(), seen.clone(), issuer.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut buf = vec![0u8; 16384];
                    let mut got = 0;
                    while let Ok(n) = stream.read(&mut buf[got..]) {
                        got += n;
                        let text = String::from_utf8_lossy(&buf[..got]).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = text
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if got >= end + 4 + len || n == 0 {
                                break;
                            }
                        }
                        if n == 0 {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&buf[..got]).to_string();
                    lock(&saw).push(request.clone());
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let body = if path.starts_with("/.well-known/openid-configuration") {
                        json!({ "issuer": iss, "authorization_endpoint": format!("{iss}/authorize"),
                            "token_endpoint": format!("{iss}/token"), "jwks_uri": format!("{iss}/jwks"),
                            "userinfo_endpoint": format!("{iss}/userinfo"),
                            "end_session_endpoint": format!("{iss}/logout"),
                            "scopes_supported": ["openid", "profile", "groups"] })
                    } else if path == "/jwks" {
                        json!({ "keys": [jwk] })
                    } else if path == "/token" {
                        let mut claims = lock(&kept).clone();
                        claims.entry("iss").or_insert(json!(iss));
                        claims.entry("exp").or_insert(json!(now_secs() + 300));
                        claims.entry("iat").or_insert(json!(now_secs()));
                        let nonce = lock(&kept).get("nonce").cloned();
                        if nonce.is_none() {
                            // The nonce of the flow, from the authorize request that the test made.
                            let wanted = lock(&saw).iter().rev().find_map(|r| {
                                r.split("nonce=")
                                    .nth(1)
                                    .map(|v| v.split(['&', ' ']).next().unwrap_or("").to_owned())
                            });
                            claims.insert("nonce".into(), json!(wanted.unwrap_or_default()));
                        }
                        json!({ "access_token": "at", "token_type": "Bearer",
                            "id_token": jwt(&key, "k1", &Value::Object(claims)) })
                    } else if path == "/userinfo" {
                        json!({ "sub": lock(&kept).get("sub").cloned().unwrap_or(json!("")), "groups": ["from-userinfo"] })
                    } else {
                        json!({})
                    };
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            Self {
                issuer,
                claims,
                seen,
            }
        }

        pub fn settings(&self) -> Settings {
            let issuer = self.issuer.clone();
            Settings::from_lookup(move |name| match name {
                "EMUSERVER_OIDC_ISSUER" => Some(issuer.clone()),
                "EMUSERVER_OIDC_CLIENT_ID" => Some("emuserver".into()),
                "EMUSERVER_OIDC_CLIENT_SECRET" => Some("s3cret".into()),
                _ => None,
            })
        }

        pub fn set(&self, claims: Value) {
            *lock(&self.claims) = claims.as_object().cloned().unwrap_or_default();
        }
    }

    /// The browser's part: it follows the address `begin` gave to the provider, which "signs in".
    fn authorize(url: &str) {
        let _ = agent("").unwrap().get(url).call();
    }

    #[test]
    fn a_flow_ends_in_the_person_the_provider_signed_in() {
        let provider = Provider::start();
        let settings = provider.settings();
        let oidc = Oidc::default();
        provider.set(json!({ "sub": "u-1", "aud": "emuserver", "preferred_username": "alice", "groups": ["admins", "players"] }));
        let (url, state) = oidc
            .begin(&settings, "https://games.example.com", false)
            .unwrap();
        assert!(url.starts_with(&format!(
            "{}/authorize?response_type=code&client_id=emuserver",
            provider.issuer
        )));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&encode("https://games.example.com/api/auth/oidc/callback")));
        authorize(&url);
        let person = oidc.finish(&settings, &state, &state, "the-code").unwrap();
        assert_eq!(
            person,
            Person {
                name: "alice".into(),
                account: format!("{} u-1", provider.issuer),
                groups: vec!["admins".into(), "players".into()]
            }
        );
        let token_request = lock(&provider.seen)
            .iter()
            .find(|r| r.starts_with("POST /token"))
            .cloned()
            .unwrap();
        assert!(token_request.contains("code_verifier="), "PKCE");
        assert!(
            token_request
                .to_ascii_lowercase()
                .contains("authorization: basic "),
            "the client's secret"
        );
        assert_eq!(
            oidc.finish(&settings, &state, &state, "the-code")
                .unwrap_err()
                .code,
            "flow",
            "a flow ends once"
        );
    }

    #[test]
    fn a_flow_of_another_browser_or_token_is_refused() {
        let provider = Provider::start();
        let settings = provider.settings();
        let oidc = Oidc::default();
        let (url, state) = oidc.begin(&settings, "https://g.example", false).unwrap();
        authorize(&url);
        assert_eq!(
            oidc.finish(&settings, &state, "other", "c")
                .unwrap_err()
                .code,
            "flow"
        );
        for (claims, why) in [
            (
                json!({ "sub": "u", "aud": "someone-else", "preferred_username": "a" }),
                "another client",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a", "exp": 1000 }),
                "expired",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a", "iss": "https://evil" }),
                "another issuer",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a", "nonce": "replayed" }),
                "another sign-in",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "azp": "other", "preferred_username": "a" }),
                "given to another client",
            ),
            (
                json!({ "sub": "u", "aud": ["emuserver", "other"], "preferred_username": "a" }),
                "given to another client",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a", "iat": now_secs() + 3600 }),
                "from the future",
            ),
            (
                json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a", "iat": null }),
                "when it was made",
            ),
            (
                json!({ "aud": "emuserver", "preferred_username": "a" }),
                "names no account",
            ),
        ] {
            provider.set(claims);
            let (url, state) = oidc.begin(&settings, "https://g.example", false).unwrap();
            authorize(&url);
            let failure = oidc.finish(&settings, &state, &state, "c").unwrap_err();
            assert!(failure.detail.contains(why), "{why}: {}", failure.detail);
        }
    }

    #[test]
    fn what_the_id_token_leaves_out_is_read_from_userinfo() {
        let provider = Provider::start();
        let settings = provider.settings();
        let oidc = Oidc::default();
        provider.set(json!({ "sub": "u-2", "aud": ["emuserver", "other"], "azp": "emuserver", "preferred_username": "bob" }));
        let (url, state) = oidc.begin(&settings, "https://g.example", false).unwrap();
        authorize(&url);
        let person = oidc.finish(&settings, &state, &state, "c").unwrap();
        assert_eq!(person.groups, ["from-userinfo"]);
        let test = oidc.test(&settings, "https://g.example");
        assert_eq!(test["ok"], true);
        assert_eq!(test["scopes_not_offered"], json!(["email"]));
        let end = oidc
            .end_session_url(&settings, "https://g.example")
            .unwrap();
        assert!(end.starts_with(&format!("{}/logout?client_id=emuserver", provider.issuer)));
    }

    #[test]
    fn a_key_that_is_new_at_the_provider_is_fetched_once_a_minute_at_most() {
        let provider = Provider::start();
        let settings = provider.settings();
        let oidc = Oidc::default();
        provider.set(json!({ "sub": "u", "aud": "emuserver", "preferred_username": "a" }));
        oidc.discovery(&settings, false).unwrap();
        // The keys of before the provider changed them, as they are when that was a while ago.
        let age = |by: Duration| {
            let mut cached = lock(&oidc.cached);
            let c = cached.as_mut().unwrap();
            c.keys = vec![json!({ "kty": "EC", "kid": "old" })];
            c.keys_fetched = Instant::now().checked_sub(by).unwrap_or(c.keys_fetched);
        };
        let finish = || {
            let (url, state) = oidc.begin(&settings, "https://g.example", false).unwrap();
            authorize(&url);
            oidc.finish(&settings, &state, &state, "c")
        };
        age(Duration::ZERO);
        assert!(finish().unwrap_err().detail.contains("no key 'k1'"));
        age(KEYS_AGAIN);
        assert_eq!(finish().unwrap().name, "a");
    }

    #[test]
    fn an_address_is_a_name_only_where_the_provider_checked_it() {
        let provider = Provider::start();
        let mut settings = provider.settings();
        settings.username_claim = "email".into();
        let oidc = Oidc::default();
        let finish = |claims: Value| {
            provider.set(claims);
            let (url, state) = oidc.begin(&settings, "https://g.example", false).unwrap();
            authorize(&url);
            oidc.finish(&settings, &state, &state, "c")
        };
        let mine = json!({ "sub": "u", "aud": "emuserver", "email": "a@example.com" });
        assert!(finish(mine.clone()).unwrap_err().detail.contains("email_verified"));
        let mut checked = mine;
        checked["email_verified"] = json!(false);
        assert_eq!(finish(checked.clone()).unwrap_err().code, "claim");
        checked["email_verified"] = json!(true);
        assert_eq!(finish(checked).unwrap().name, "a@example.com");
    }

    #[test]
    fn a_provider_is_asked_over_https_alone_but_on_this_machine() {
        let why = discover("http://auth.example.com", "").unwrap_err();
        assert!(why.contains("not an https:// address"), "{why}");
        assert!(agent("/nowhere/ca.pem").unwrap_err().contains("EMUSERVER_OIDC_CA_FILE"));
    }

    #[test]
    fn a_signature_is_checked_with_the_key_and_algorithm_it_names() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = key.public_key().as_ref();
        let jwk = json!({ "kty": "EC", "crv": "P-256", "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) });
        let sig = key.sign(&rng, b"message").unwrap();
        assert!(verify_signature("ES256", &jwk, b"message", sig.as_ref()).is_ok());
        assert!(verify_signature("ES256", &jwk, b"massage", sig.as_ref()).is_err());
        assert!(verify_signature("ES384", &jwk, b"message", sig.as_ref()).is_err());
        assert!(verify_signature("HS256", &jwk, b"message", sig.as_ref()).is_err());
        assert_eq!(groups(Some(&json!("a, b,,c"))), ["a", "b", "c"]);
    }
}
