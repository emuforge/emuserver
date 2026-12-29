//! **Signing in from elsewhere**, as the server answers it: who a request is (the root key, a key
//! or a cookie, and else a reverse proxy's header), the sign-in page's ways in, the OpenID Connect
//! flow, and **Settings, Server, Sign-in**. What each part does is in [`crate::signin`],
//! [`crate::oidc`] and [`crate::proxy_auth`].

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{self, AuthIdentity};
use crate::{AppState, check_key_admin, gate, net, now_secs, oidc, proxy_auth, public_url_for, signin};

/// The sign-in settings in use.
pub fn settings(state: &AppState) -> signin::Settings {
    signin::load(&state.db(), &state.signin_env)
}

/// Counts a key that is none for the address that sent it, which may be banned for it.
pub fn count_guess(state: &AppState, headers: &HeaderMap, key: &str) {
    let Some(source) = net::bannable(&state.proxies, headers) else { return };
    if let Some(seconds) = state.lockout.guess(&source, key) {
        log::warn!("Banned {source} for {seconds} seconds: too many different wrong keys");
    }
}

/// How many seconds the address of a request is still banned, where it is. Who is signed in goes on:
/// a home has one address on the internet for everybody in it.
pub fn banned(state: &AppState, headers: &HeaderMap) -> Option<u64> {
    let left = state.lockout.banned(&net::bannable(&state.proxies, headers)?)?;
    let guess = auth::extract_token(headers).is_none_or(|token| token.starts_with("efr_"));
    (guess || identify_any(state, headers).is_none()).then_some(left)
}

/// Who a request is, also somebody who may only wait ([`AuthIdentity::shut_out`]).
pub fn identify_any(state: &AppState, headers: &HeaderMap) -> Option<AuthIdentity> {
    let now = now_secs();
    // The root key can be tried on every route: wrong ones count as at the sign-in.
    let guess = auth::extract_token(headers).filter(|token| token.starts_with("efr_"));
    let source = guess.as_ref().map(|_| net::source(&state.proxies, headers));
    let locked = source.as_deref().is_some_and(|s| state.lockout.left(s).is_some());
    if locked && !net::behind_a_stranger(&state.proxies, headers) {
        return None;
    }
    let db = state.db();
    let settings = signin::load(&db, &state.signin_env);
    if let Some(ident) = auth::auth_identity(
        &db,
        &state.root_key_hash,
        settings.root_sign_in,
        headers,
        now,
    ) {
        return Some(ident);
    }
    if let Some(source) = source {
        if !locked {
            log::warn!("A wrong root key was refused from {source}");
        }
        state.lockout.count(&source);
        drop(db);
        count_guess(state, headers, guess.as_deref().unwrap_or_default());
        return None;
    }
    // A key that is none signs nobody in by a header beside it: a proxy may let what has a key past
    // its sign-in, for the app.
    if let Some(key) = auth::bearer(headers) {
        if key.starts_with("efk_") && crate::admin::made_up(&db, key) {
            drop(db);
            count_guess(state, headers, key);
        }
        return None;
    }
    if !settings.proxy_enabled()
        || !state
            .proxy_check
            .believed(&settings, &state.proxies, headers)
    {
        return None;
    }
    // The browser's cookies of the proxy go with what another site's page asks, too.
    if net::of_another_site(headers) {
        return None;
    }
    let (name, groups) = proxy_auth::named(&settings, headers)?;
    match signin::ensure_login(&db, &settings, &name, "proxy", "", &groups, now) {
        Ok(admitted) => {
            let permissions = crate::admin::profile_policy(&db, &admitted.profile_id)
                .unwrap_or_else(|| crate::access::KeyPermissions::for_profile(admitted.is_admin));
            let capabilities = permissions.capabilities();
            let role = permissions.role;
            let is_admin = admitted.is_admin && !admitted.held;
            let can_issue_keys = !admitted.held && (is_admin || permissions.can_issue_keys);
            Some(AuthIdentity {
                owner: admitted.profile_id.clone(),
                profile_id: admitted.profile_id,
                profile_name: admitted.profile_name,
                is_admin,
                role,
                can_issue_keys,
                permissions,
                key_id: None,
                key_name: None,
                session_token: None,
                capabilities,
                via: "proxy",
                shut_out: admitted.held.then_some("held"),
            })
        }
        Err(refused) => {
            log::debug!(
                "The proxy's sign-in of '{}' is refused: {}",
                net::printable(&name),
                net::printable(refused.message())
            );
            None
        }
    }
}

/// Who a request is, where they may do something.
pub fn identify(state: &AppState, headers: &HeaderMap) -> Option<AuthIdentity> {
    identify_any(state, headers).filter(|ident| ident.shut_out.is_none())
}

/// Human-readable message for a [`AuthIdentity::shut_out`] reason.
pub fn shut_out_message(why: &str) -> &'static str {
    match why {
        "held" => "An admin of this server has to let you in first.",
        "disabled" => "An admin of this server switched your login off.",
        "app_disabled" => "This key is restricted to web access only.",
        "web_disabled" => "This key is restricted to native app access only.",
        _ => "Sign in on the web again, and this device's key works again.",
    }
}

/// The answer to somebody who may only wait.
pub fn shut_out_answer(why: &str) -> Response {
    let status = match why {
        "held" | "disabled" | "app_disabled" | "web_disabled" => StatusCode::FORBIDDEN,
        _ => StatusCode::UNAUTHORIZED,
    };
    let message = shut_out_message(why);
    (status, Json(json!({ "error": why, "message": message }))).into_response()
}

/// Checks a proxy that signs people in before the page's first question is answered, where there is
/// no result yet.
pub async fn settle_proxy(state: &Arc<AppState>, headers: &HeaderMap) {
    let settings = settings(state);
    if settings.proxy_enabled()
        && state.proxies.trusts_peer(headers)
        && proxy_auth::named(&settings, headers).is_some()
    {
        state
            .proxy_check
            .settle(&settings, &state.proxies, headers, false)
            .await;
    }
}

/// Ends a sign-in from elsewhere here: the login's keys sleep from now. Where the person should end
/// it at the provider too, the address of that.
pub fn sign_out(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let ident = identify_any(state, headers)?;
    let settings = settings(state);
    match ident.via {
        "oidc" => {
            signin::end_sign_in(&state.db(), &ident.owner);
            // A page that goes to the provider by itself would sign straight in again.
            (settings.auto_sign_in == "oidc")
                .then(|| {
                    state
                        .oidc
                        .end_session_url(&settings, &public_url_for(state, headers))
                })
                .flatten()
        }
        "proxy" => {
            signin::end_sign_in(&state.db(), &ident.owner);
            Some(settings.proxy_auth_logout_url).filter(|url| !url.is_empty())
        }
        _ => None,
    }
}

fn error(status: StatusCode, text: impl Into<String>) -> Response {
    (status, Json(json!({ "error": text.into() }))).into_response()
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /api/auth/config`: the ways in, for the sign-in page. Nothing in it is secret.
pub async fn api_auth_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let trusted = state.proxies.trusts_peer(&headers);
    no_store(Json(settings(&state).public_view(trusted)).into_response())
}

/// `GET /api/auth/proxy`: what a request carried when it arrived, for the check of a proxy that
/// signs people in.
pub async fn api_proxy_check(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let settings = settings(&state);
    no_store(
        Json(proxy_auth::answer(
            &state.proxy_check,
            &settings,
            &state.proxies,
            &headers,
        ))
        .into_response(),
    )
}

#[derive(Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    force: Option<String>,
}

/// A page that sends the browser on from this server's own address, so that the cookie that the
/// answer sets goes with it (a redirect from the provider's site would leave a strict one out).
fn onward(target: &str, cookies: &[String]) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=referrer content=no-referrer>\
         <meta http-equiv=refresh content=\"0;url={target}\"><title>emuserver</title>\
         <p><a href=\"{target}\">Go on</a></p>"
    );
    let mut response = (StatusCode::OK, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.append(header::SET_COOKIE, value);
        }
    }
    response
}

/// Where the callback sends the browser: the page, from `/api/auth/oidc/callback`, also where the
/// server is in a folder of a site.
const HOME: &str = "../../../";

fn flow_cookie(value: &str, seconds: u64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{}={value}; Path=/api/auth/oidc; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}",
        oidc::FLOW_COOKIE
    )
}

fn failed(code: &str, detail: &str, secure: bool) -> Response {
    log::warn!(
        "An OpenID Connect sign-in was refused ({code}): {}",
        net::printable(detail)
    );
    onward(
        &format!("{HOME}#signin-error={}", oidc::encode(code)),
        &[flow_cookie("", 0, secure)],
    )
}

/// `GET /api/auth/oidc/login`: sends the browser to the provider.
pub async fn api_oidc_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<LoginQuery>,
) -> Response {
    let settings = settings(&state);
    if !settings.oidc_enabled() {
        return error(
            StatusCode::NOT_FOUND,
            "no OpenID Connect provider is set up",
        );
    }
    let bucket = net::source(&state.proxies, &headers);
    if !state.rate_limiter.allow(
        &format!("oidc:{bucket}"),
        30,
        std::time::Duration::from_secs(60),
    ) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many sign-ins, try again shortly",
        );
    }
    let secure = net::is_https(&state.proxies, &headers);
    let public_url = public_url_for(&state, &headers);
    let force = q.force.is_some_and(|f| f == "1" || f == "true");
    let flows = Arc::clone(&state.oidc);
    let begun =
        tokio::task::spawn_blocking(move || flows.begin(&settings, &public_url, force)).await;
    match begun {
        Ok(Ok((url, flow))) => {
            let mut response = StatusCode::FOUND.into_response();
            let headers = response.headers_mut();
            if let Ok(location) = HeaderValue::from_str(&url) {
                headers.insert(header::LOCATION, location);
            }
            if let Ok(cookie) =
                HeaderValue::from_str(&flow_cookie(&flow, oidc::FLOW_SECONDS, secure))
            {
                headers.insert(header::SET_COOKIE, cookie);
            }
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(Err(e)) => failed("provider", &e, secure),
        Err(e) => failed("provider", &e.to_string(), secure),
    }
}

#[derive(Deserialize)]
pub struct Callback {
    #[serde(default)]
    state: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

fn cookie_value(headers: &HeaderMap, name: &str) -> String {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else { continue };
        for part in raw.split(';') {
            if let Some(v) = part.trim().strip_prefix(&format!("{name}=")) {
                return v.to_owned();
            }
        }
    }
    String::new()
}

/// `GET /api/auth/oidc/callback`: the provider sends the browser back here with a code, which
/// becomes a sign-in to the login that the provider names.
pub async fn api_oidc_callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let secure = net::is_https(&state.proxies, &headers);
    if !q.error.is_empty() {
        let detail = format!("{} {}", q.error, q.error_description);
        let code = if q.error == "access_denied" {
            "denied"
        } else {
            "provider"
        };
        return failed(code, &detail, secure);
    }
    let settings = settings(&state);
    let flow_state = cookie_value(&headers, oidc::FLOW_COOKIE);
    let (flows, asked) = (Arc::clone(&state.oidc), settings.clone());
    let finished =
        tokio::task::spawn_blocking(move || flows.finish(&asked, &q.state, &flow_state, &q.code))
            .await;
    let person = match finished {
        Ok(Ok(person)) => person,
        Ok(Err(failure)) => return failed(failure.code, &failure.detail, secure),
        Err(e) => return failed("provider", &e.to_string(), secure),
    };
    let now = now_secs();
    let made = {
        let db = state.db();
        signin::ensure_login(
            &db,
            &settings,
            &person.name,
            "oidc",
            &person.account,
            &person.groups,
            now,
        )
        .map_err(|refused| (refused.code(), refused.message().to_owned()))
        .and_then(|admitted| {
            let expires = now + settings.sign_in_seconds();
            auth::create_session_via(
                &db,
                &admitted.profile_id,
                admitted.is_admin,
                None,
                "oidc",
                expires,
                now,
            )
            .map(|token| (admitted, token))
            .map_err(|e| ("failed", e))
        })
    };
    match made {
        Err((code, detail)) => failed(code, &detail, secure),
        Ok((admitted, token)) => {
            log::info!(
                "'{}' signed in from {} with OpenID Connect{}{}",
                net::printable(&person.name),
                net::source(&state.proxies, &headers),
                if admitted.created {
                    ", a new login"
                } else {
                    ""
                },
                if admitted.held {
                    ", waiting for an admin"
                } else {
                    ""
                }
            );
            let session = auth::session_cookie(&token, settings.sign_in_seconds(), secure);
            onward(HOME, &[session, flow_cookie("", 0, secure)])
        }
    }
}

/// What an admin sees in **Sign-in**.
fn admin_view(state: &AppState, headers: &HeaderMap) -> Value {
    let db = state.db();
    let settings = signin::load(&db, &state.signin_env);
    let view = signin::admin_view(&db, &state.signin_env);
    let logins = signin::logins(&db);
    drop(db);
    let public_url = public_url_for(state, headers);
    let peer = net::peer(headers);
    json!({
        "settings": view,
        "logins": logins,
        "root_sign_in": settings.root_sign_in,
        "admins_from_provider": !settings.admin_group.is_empty(),
        "trusted_proxies": state.proxies.text(),
        "arrival": {
            "peer": peer.map(|p| p.to_string()),
            "trusted": peer.is_some_and(|p| state.proxies.trusts(p)),
            "client": net::client_ip(&state.proxies, headers).map(|p| p.to_string()),
            "https": net::is_https(&state.proxies, headers),
            "request_url": net::request_url(&state.proxies, headers),
            "public_url": public_url,
            "public_url_set": net::set_public_url().is_some(),
        },
        "proxy": state.proxy_check.view(&settings, &state.proxies),
        "urls": {
            "oidc_redirect": oidc::redirect_uri(&public_url),
            "proxy_check": format!("{public_url}{}", proxy_auth::CHECK_PATH),
        },
    })
}

/// `GET /api/server/signin`: the sign-in settings, where each comes from, how this request reached
/// the server, what the proxy's check found, and the logins.
pub async fn api_signin_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_key_admin(&state, &headers) {
        return resp;
    }
    no_store(Json(admin_view(&state, &headers)).into_response())
}

/// `PUT /api/server/signin`: changes what an admin may write. A setting left out stays, one given
/// as `""` or `null` goes back to the environment's.
pub async fn api_signin_put(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(changes): Json<Map<String, Value>>,
) -> Response {
    let ident = match check_key_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    if let Err(e) = signin::write(&state.db(), &changes) {
        return error(StatusCode::BAD_REQUEST, e);
    }
    let names: Vec<&String> = changes.keys().collect();
    log::info!(
        "{} changed the sign-in settings: {names:?}",
        net::printable(&ident.profile_name)
    );
    no_store(Json(admin_view(&state, &headers)).into_response())
}

#[derive(Deserialize)]
pub struct TestReq {
    mode: String,
}

/// `POST /api/server/signin/test`: asks the provider what it publishes (`oidc`), or checks the
/// proxy anew (`proxy`), with what is saved.
pub async fn api_signin_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TestReq>,
) -> Response {
    if let Err(resp) = check_key_admin(&state, &headers) {
        return resp;
    }
    let settings = settings(&state);
    match req.mode.as_str() {
        "oidc" => {
            let public_url = public_url_for(&state, &headers);
            let flows = Arc::clone(&state.oidc);
            match tokio::task::spawn_blocking(move || flows.test(&settings, &public_url)).await {
                Ok(found) => Json(found).into_response(),
                Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        "proxy" => {
            if !settings.proxy_enabled() {
                return error(
                    StatusCode::BAD_REQUEST,
                    "no header signs people in: set the user header first",
                );
            }
            let found = state
                .proxy_check
                .settle(&settings, &state.proxies, &headers, true)
                .await;
            Json(json!({ "result": found, "proxy": state.proxy_check.view(&settings, &state.proxies) })).into_response()
        }
        _ => error(StatusCode::BAD_REQUEST, "the test is of 'oidc' or 'proxy'"),
    }
}

#[derive(Deserialize, Default)]
pub struct ProfilePatch {
    /// Optional updated display name for the profile.
    #[serde(default)]
    name: Option<String>,
    /// The login name: somebody who signs in with it gets this profile. `null` or `""` makes the
    /// profile no login again.
    #[serde(default, deserialize_with = "some_or_null")]
    login: Option<Option<String>>,
    #[serde(default)]
    approve: bool,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    unbind: bool,
    #[serde(default)]
    is_admin: Option<bool>,
    #[serde(default)]
    role: Option<crate::access::Role>,
    #[serde(default)]
    can_issue_keys: Option<bool>,
    #[serde(default)]
    allow_web: Option<bool>,
    #[serde(default)]
    allow_app: Option<bool>,
    #[serde(default)]
    allow_stream: Option<bool>,
    #[serde(default)]
    allow_download: Option<bool>,
    #[serde(default)]
    allow_multiplayer: Option<bool>,
    #[serde(default, deserialize_with = "some_or_null_vec")]
    allowed_systems: Option<Option<Vec<String>>>,
    #[serde(default)]
    kiosk: Option<crate::access::KioskPolicy>,
    #[serde(default)]
    kiosk_tier: Option<crate::access::KioskTier>,
    #[serde(default)]
    allowed_games: Option<Vec<String>>,
    #[serde(default)]
    kids: Option<crate::access::KidsPolicy>,
    #[serde(default)]
    permissions: Option<crate::access::KeyPermissions>,
}

/// A field that is there as `null` is `Some(None)`; one that is not there is `None`.
fn some_or_null<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::<String>::deserialize(d)?))
}

fn some_or_null_vec<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<Vec<String>>>, D::Error> {
    Ok(Some(Option::<Vec<String>>::deserialize(d)?))
}

/// `PATCH /api/server/profiles/{id}`: an admin updates a profile's login state, admin status,
/// display name, or virtual-user access policy (`role`, `can_issue_keys`, capabilities, systems,
/// kiosk, kids). Narrowing a profile immediately applies to every child key and live socket.
pub async fn api_profile_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ProfilePatch>,
) -> Response {
    let ident = match check_key_admin(&state, &headers) {
        Ok(i) => i,
        Err(resp) => return resp,
    };
    let demoting_self = req.is_admin == Some(false)
        || req.role.is_some_and(|r| r != crate::access::Role::Admin)
        || req.disabled == Some(true);
    if (id == ident.owner || id == ident.profile_id) && demoting_self {
        return error(
            StatusCode::BAD_REQUEST,
            "an admin does not shut themself out",
        );
    }
    let wants_kiosk = req.kiosk.is_some() || req.kiosk_tier.is_some() || req.allowed_games.is_some();
    let wants_kids = req.kids.is_some();
    if wants_kiosk && wants_kids {
        return error(
            StatusCode::BAD_REQUEST,
            "cannot combine kiosk and kids policies on one profile",
        );
    }
    if let Some(explicit) = req.role {
        if wants_kiosk && explicit != crate::access::Role::Kiosk {
            return error(StatusCode::BAD_REQUEST, "kiosk policy requires role 'kiosk'");
        }
        if wants_kids && explicit != crate::access::Role::Kids {
            return error(StatusCode::BAD_REQUEST, "kids policy requires role 'kids'");
        }
    }
    let touches_policy = req.name.is_some()
        || req.role.is_some()
        || req.can_issue_keys.is_some()
        || req.allow_web.is_some()
        || req.allow_app.is_some()
        || req.allow_stream.is_some()
        || req.allow_download.is_some()
        || req.allow_multiplayer.is_some()
        || req.allowed_systems.is_some()
        || wants_kiosk
        || wants_kids
        || req.permissions.is_some();
    if id == "admin" && (req.role.is_some_and(|r| r != crate::access::Role::Admin) || req.is_admin == Some(false)) {
        return error(StatusCode::BAD_REQUEST, "the root's profile is always the admin");
    }
    let now = now_secs();
    let result = {
        let db = state.db();
        let remove = matches!(&req.login, Some(None))
            || matches!(&req.login, Some(Some(name)) if name.trim().is_empty());
        let change = signin::LoginChange {
            login: req
                .login
                .clone()
                .flatten()
                .filter(|name| !name.trim().is_empty()),
            approve: req.approve,
            disabled: req.disabled,
            unbind: req.unbind,
            remove,
        };
        let touches_login = remove
            || change.login.is_some()
            || change.approve
            || change.disabled.is_some()
            || change.unbind;
        let login = if touches_login {
            signin::change_login(&db, &id, &change, now)
        } else {
            Ok(signin::login_of(&db, &id))
        };
        login.and_then(|login| {
            if touches_policy {
                let current = crate::admin::profile_policy(&db, &id)
                    .ok_or_else(|| "there is no such profile".to_owned())?;
                let mut policy = req.permissions.clone().unwrap_or(current);
                if let Some(role) = req.role {
                    policy.role = role;
                } else if let Some(admin) = req.is_admin {
                    policy.role = if admin {
                        crate::access::Role::Admin
                    } else if policy.role == crate::access::Role::Admin {
                        crate::access::Role::User
                    } else {
                        policy.role
                    };
                } else if wants_kiosk {
                    policy.role = crate::access::Role::Kiosk;
                } else if wants_kids {
                    policy.role = crate::access::Role::Kids;
                }
                if let Some(v) = req.can_issue_keys {
                    policy.can_issue_keys = v;
                }
                if let Some(v) = req.allow_web {
                    policy.allow_web = v;
                }
                if let Some(v) = req.allow_app {
                    policy.allow_app = v;
                }
                if let Some(v) = req.allow_stream {
                    policy.allow_stream = v;
                }
                if let Some(v) = req.allow_download {
                    policy.allow_download = v;
                }
                if let Some(v) = req.allow_multiplayer {
                    policy.allow_multiplayer = v;
                }
                if let Some(systems) = req.allowed_systems.clone() {
                    policy.allowed_systems = systems;
                }
                if let Some(kiosk) = req.kiosk.clone() {
                    policy.kiosk = Some(kiosk);
                }
                if req.kiosk_tier.is_some() || req.allowed_games.is_some() {
                    let k = policy.kiosk.get_or_insert_with(crate::access::KioskPolicy::default);
                    if let Some(tier) = req.kiosk_tier {
                        k.tier = tier;
                    }
                    if let Some(games) = req.allowed_games.clone() {
                        k.allowed_games = games;
                    }
                }
                if let Some(kids) = req.kids.clone() {
                    policy.kids = Some(kids);
                }
                crate::admin::update_profile_policy(&db, &id, req.name.as_deref(), policy)?;
            } else if let Some(admin) = req.is_admin {
                crate::admin::set_admin(&db, &id, admin)?;
            }
            if req.disabled == Some(true) {
                auth::delete_sessions_of(&db, &id);
            }
            Ok(login)
        })
    };
    match result {
        Err(e) => error(StatusCode::BAD_REQUEST, e),
        Ok(login) => {
            log::info!(
                "{} updated profile {}",
                net::printable(&ident.profile_name),
                net::printable(&id)
            );
            if req.disabled == Some(true) {
                gate::end_all_of(&state, &id, "The host's login was switched off");
            } else {
                gate::cut(&state);
                if touches_policy {
                    state.live.library_changed();
                }
            }
            let db = state.db();
            let profile = crate::admin::get_profile(&db, &id);
            Json(json!({ "profile": profile, "login": login, "is_admin": crate::admin::is_admin(&db, &id) })).into_response()
        }
    }
}
