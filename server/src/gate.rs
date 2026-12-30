//! **What stands before every route**: [`gate`] refuses what a page of another site has a browser
//! ask, and what nobody who is known here sends, before its body is read; and [`while_good`] ends a
//! socket when the way in that opened it is gone. Who may do what is each route's own check
//! (`check_auth` and the two built on it in `main.rs`).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::auth::{self, AuthIdentity};
use crate::{AppState, accounts, net, now_secs};

/// How often the ways in of everybody connected are looked at, for a key whose time is up.
const LOOK: Duration = Duration::from_secs(15);

fn refused(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

/// The middleware of the whole server.
pub async fn gate(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    net::tell_of_a_stranger(&state.proxies, headers);
    let path = request.uri().path();
    let api = path.starts_with("/api/");
    let changes = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let socket = headers.contains_key(header::UPGRADE);
    // A page cannot send a key in `Authorization` to another site; a cookie goes by itself.
    let bearer = auth::bearer(headers).is_some();
    let answer = if let Some(left) = accounts::banned(&state, headers) {
        let mut answer = refused(
            StatusCode::FORBIDDEN,
            "too many wrong keys came from this address",
        );
        answer
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(left));
        answer
    } else if (changes || socket) && !bearer && net::of_another_site(headers) {
        refused(
            StatusCode::FORBIDDEN,
            "a page of another site asked for this",
        )
    } else if api
        && changes
        && !matches!(
            path,
            "/api/auth/login" | "/api/auth/logout" | "/api/webtransport/probe"
        )
        && !(path.starts_with("/api/rooms/") && path.ends_with("/webtransport"))
        && accounts::identify_any(&state, headers).is_none()
    {
        refused(StatusCode::UNAUTHORIZED, "unauthorized")
    } else {
        next.run(request).await
    };
    guarded(answer, api)
}

/// The headers that keep a browser from taking an answer for something else: a picture or text from
/// elsewhere for a page of this server's, or this server's page for a part of another's.
fn guarded(mut answer: Response, api: bool) -> Response {
    let headers = answer.headers_mut();
    let policy = if api {
        "default-src 'none'; frame-ancestors 'none'"
    } else {
        "frame-ancestors 'self'"
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    answer
}

/// Ends the connections of everybody whose way in is gone. What takes one away calls it.
pub fn cut(state: &AppState) {
    let db = state.db();
    let now = now_secs();
    state.live.cut(|who| !auth::still_good(&db, who, now));
}

/// Looks for ways in that ended by themselves, for as long as the server runs.
pub async fn look(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(LOOK).await;
        cut(&state);
    }
}

/// Ends what somebody has running here, who is not to come in any more.
pub fn end_all_of(state: &AppState, profile_id: &str, why: &str) {
    state.rooms.end_of(profile_id, why);
    state.streams.stop_of(profile_id);
    cut(state);
}

/// Runs the open socket of somebody who signed in until it closes, or the way in that opened it is
/// gone. A room ends the sockets of whoever is in it itself ([`crate::rooms::gone`]).
pub async fn while_good(
    state: Arc<AppState>,
    who: Option<AuthIdentity>,
    socket: impl Future<Output = ()>,
) {
    let mut gone = state.live.gone();
    let ended = async {
        while who
            .as_ref()
            .is_none_or(|who| auth::still_good(&state.db(), who, now_secs()))
        {
            if gone.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        () = socket => {}
        () = ended => {}
    }
}
