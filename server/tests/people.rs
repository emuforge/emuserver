//! Several people on one server, against the real program: what each of them keeps, what they may do,
//! what a friend with a room's link reaches, and what is left to somebody who was sent away.

mod common;

use std::time::{Duration, Instant};

use common::{Server, Socket, get, send};
use serde_json::{Value, json};

/// Not a test: the made-up session that the server starts ([`common::fake_session`]).
#[test]
#[ignore = "the server's own child"]
fn emuserver_session() {
    common::serve_session();
}

/// The status that a route answers with. Its body may have no end, as that of the events.
fn status(server: &Server, who: &str, path: &str) -> u16 {
    let mut request = ureq::get(format!("{}{path}", server.url));
    if !who.is_empty() {
        request = request.header("authorization", format!("Bearer {who}"));
    }
    match request.call() {
        Ok(answer) => answer.status().as_u16(),
        Err(ureq::Error::StatusCode(status)) => status,
        Err(e) => panic!("{path}: {e}"),
    }
}

fn soon(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Who may ask for a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum May {
    /// Anybody, also somebody who is not signed in.
    Anybody,
    /// Anybody with a room's link or ticket, which is asked for in the route itself.
    Guest,
    /// Everybody with a profile.
    Person,
    Admin,
    /// An admin who did not come in with a device's key.
    AdminByHand,
}

/// Every route, who may ask for it, and a body that it takes.
fn routes() -> Vec<(&'static str, &'static str, May, Value)> {
    use May::{Admin, AdminByHand, Anybody, Guest, Person};
    let none = || Value::Null;
    vec![
        ("GET", "/", Anybody, none()),
        ("GET", "/{*path}", Anybody, none()),
        ("GET", "/api/me", Anybody, none()),
        ("POST", "/api/auth/logout", Anybody, none()),
        ("GET", "/api/auth/config", Anybody, none()),
        ("GET", "/api/auth/proxy", Anybody, none()),
        ("GET", "/api/rooms/proxy-check", Anybody, none()),
        ("GET", "/api/auth/oidc/login", Anybody, none()),
        ("GET", "/api/auth/oidc/callback", Anybody, none()),
        ("GET", "/api/server/signin", AdminByHand, none()),
        ("PUT", "/api/server/signin", AdminByHand, json!({})),
        (
            "POST",
            "/api/server/signin/test",
            AdminByHand,
            json!({ "mode": "oidc" }),
        ),
        ("GET", "/api/cores", Person, none()),
        ("GET", "/api/cores/coming", Person, none()),
        ("POST", "/api/cores/refresh", Admin, none()),
        ("POST", "/api/cores/check", Admin, none()),
        (
            "PUT",
            "/api/cores/{id}/channel",
            Admin,
            json!({ "channel": "stable" }),
        ),
        ("GET", "/api/cores/{id}/gpu.mjs", Person, none()),
        ("GET", "/api/cores/{id}", Person, none()),
        ("GET", "/api/games", Person, none()),
        ("GET", "/api/games/{id}/rom", Person, none()),
        ("GET", "/api/games/{id}/files", Person, none()),
        ("GET", "/api/games/{id}/files/{*name}", Person, none()),
        ("POST", "/api/plays/{id}", Person, none()),
        ("GET", "/api/games/{id}/saves", Person, none()),
        ("POST", "/api/games/{id}/saves", Person, json!("save")),
        ("GET", "/api/games/{id}/saves/latest", Person, none()),
        ("GET", "/api/saves", Person, none()),
        ("GET", "/api/saves/{id}", Person, none()),
        ("DELETE", "/api/saves/{id}", Person, none()),
        ("POST", "/api/saves/{id}/use", Person, none()),
        ("GET", "/api/saves/{id}/picture", Person, none()),
        ("PUT", "/api/saves/{id}/picture", Person, json!("picture")),
        ("POST", "/api/library/rescan", Admin, none()),
        ("POST", "/api/server/rescan", Admin, none()),
        ("GET", "/api/server/info", Person, none()),
        ("GET", "/api/server/profiles", Person, none()),
        (
            "POST",
            "/api/server/profiles",
            Admin,
            json!({ "name": "Somebody" }),
        ),
        ("DELETE", "/api/server/profiles/{id}", Admin, none()),
        (
            "DELETE",
            "/api/server/profiles/{id}/keys",
            AdminByHand,
            none(),
        ),
        (
            "POST",
            "/api/server/profiles/{id}/regenerate-key",
            AdminByHand,
            none(),
        ),
        (
            "PATCH",
            "/api/server/profiles/{id}",
            AdminByHand,
            json!({ "approve": true }),
        ),
        (
            "POST",
            "/api/server/folders",
            Admin,
            json!({ "path": "/nowhere/at/all" }),
        ),
        (
            "DELETE",
            "/api/server/folders",
            Admin,
            json!({ "path": "/nowhere/at/all" }),
        ),
        ("GET", "/api/server/keys", Admin, none()),
        (
            "POST",
            "/api/server/keys",
            AdminByHand,
            json!({ "name": "one" }),
        ),
        (
            "PATCH",
            "/api/server/keys/{id}",
            AdminByHand,
            json!({ "name": "two" }),
        ),
        ("DELETE", "/api/server/keys/{id}", AdminByHand, none()),
        ("GET", "/api/kids/config", Person, none()),
        ("GET", "/api/kids/games", Person, none()),
        (
            "POST",
            "/api/kids/games",
            Admin,
            json!({ "key": "nes:test" }),
        ),
        ("PUT", "/api/kids/games", Admin, json!({ "keys": [] })),
        (
            "DELETE",
            "/api/kids/games",
            Admin,
            json!({ "key": "nes:test" }),
        ),
        ("GET", "/api/events", Person, none()),
        ("POST", "/api/meta/ask?client=1", Person, json!([])),
        ("GET", "/api/streams/capabilities", Person, none()),
        ("POST", "/api/webtransport/probe", Person, none()),
        ("GET", "/api/streams", Person, none()),
        ("POST", "/api/streams", Person, json!({ "game_id": "none" })),
        (
            "PATCH",
            "/api/streams/{id}",
            Person,
            json!({ "multiplayer": true }),
        ),
        ("DELETE", "/api/streams/{id}", Person, none()),
        ("POST", "/api/streams/{id}/save", Person, none()),
        (
            "POST",
            "/api/streams/{id}/state/save",
            Person,
            json!({ "slot": 1 }),
        ),
        (
            "POST",
            "/api/streams/{id}/state/load",
            Person,
            json!({ "save_id": 1 }),
        ),
        ("GET", "/api/streams/{id}/ws", Person, none()),
        ("POST", "/api/streams/{id}/webtransport", Person, none()),
        (
            "GET",
            "/api/streams/{id}/webtransport/line?wt=none",
            Person,
            none(),
        ),
        ("GET", "/api/streams/{id}/game", Person, none()),
        ("GET", "/api/rooms", Person, none()),
        ("POST", "/api/rooms", Person, json!({ "game_id": "none" })),
        ("GET", "/api/rooms/{id}", Person, none()),
        ("DELETE", "/api/rooms/{id}", Person, none()),
        ("GET", "/api/rooms/{id}/state", Person, none()),
        ("PUT", "/api/rooms/{id}/state", Person, json!("state")),
        ("GET", "/api/rooms/{id}/ws", Guest, none()),
        ("GET", "/api/rooms/{id}/media?ticket=none", Guest, none()),
        (
            "POST",
            "/api/rooms/{id}/webtransport?ticket=none",
            Guest,
            none(),
        ),
        (
            "GET",
            "/api/rooms/{id}/webtransport/line?wt=none",
            Guest,
            none(),
        ),
        ("GET", "/api/rooms/{id}/game?ticket=none", Guest, none()),
        ("GET", "/api/settings", Person, none()),
        ("PUT", "/api/settings", Person, json!({ "text": "" })),
        ("GET", "/api/files", Person, none()),
        ("PUT", "/api/files", Person, json!({})),
        ("GET", "/api/hotkeys", Person, none()),
        ("PUT", "/api/hotkeys", Person, json!({ "text": "" })),
        ("GET", "/api/art/{*key}", Person, none()),
        ("GET", "/api/docs/{repo}/{*path}", Person, none()),
    ]
}

#[test]
fn every_route_is_for_whom_the_table_says() {
    // The routes of the program itself: one that is not in the table fails here.
    let source = include_str!("../src/main.rs");
    let router = &source[source.find("let app = Router::new()").expect("the router")..];
    let router = &router[..router.find(".with_state(").expect("its end")];
    let mut asked = 0;
    for part in router.split(".route(").skip(1) {
        let route = part.split(',').next().unwrap_or("").trim();
        if route.starts_with("proxy_auth::") {
            continue;
        }
        let path = route.trim_matches('"');
        let methods = &part[part.find(',').expect("methods")..];
        for method in ["get", "post", "put", "patch", "delete"] {
            if !methods.contains(&format!("{method}(")) || path == "/api/auth/login" {
                continue;
            }
            asked += 1;
            assert!(
                routes()
                    .iter()
                    .any(|(m, p, ..)| *m == method.to_uppercase()
                        && p.split('?').next() == Some(path)),
                "{method} {path} is not in the table"
            );
        }
    }
    assert!(asked > 50, "the router was not read: {asked}");

    let server = Server::start(&[]);
    let (_, player, _) = server.person("Player");
    let (admins, admin_key, _) = server.person("Second admin");
    let made = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/profiles/{admins}"),
        &json!({ "is_admin": true }),
    );
    assert_eq!(made.status, 200, "{}", made.body);
    let root = server.root.clone();
    let mut wrong = Vec::new();
    for (method, path, may, body) in routes() {
        let at = path
            .replace("{id}", "77")
            .replace("{*path}", "x.js")
            .replace("{*name}", "x")
            .replace("{*key}", "x.webp");
        for (name, who, allowed) in [
            ("nobody", "", may == May::Anybody),
            ("a wrong key", "efk_00_00", may == May::Anybody),
            (
                "a player",
                player.as_str(),
                !matches!(may, May::Admin | May::AdminByHand),
            ),
            (
                "an admin's device",
                admin_key.as_str(),
                may != May::AdminByHand,
            ),
            ("the root key", root.as_str(), true),
        ] {
            let status = if path.contains("/ws")
                || path.contains("/game?")
                || path.contains("/media")
                || path.contains("/webtransport/line")
                || path.ends_with("{id}/game")
            {
                server.socket(who, &at).err().unwrap_or(101)
            } else if path == "/api/events" {
                status(&server, who, &at)
            } else {
                server.ask(who, method, &at, &body).status
            };
            // A room says to a stranger only that it is not there.
            let refused = if may == May::Guest {
                status == 404
            } else {
                matches!(status, 401 | 403)
            };
            let right = if may == May::Guest {
                refused
            } else {
                refused != allowed && status < 500 && status != 422
            };
            if !right {
                wrong.push(format!("{method} {path} answers {name} with {status}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn each_person_has_their_own_things_and_sees_nobody_elses() {
    let server = Server::start_streaming(&[]);
    let (anna, anna_key, _) = server.person("Anna");
    let (ben, ben_key, _) = server.person("Ben");
    let game = server.game().expect("a game");
    let (a, b) = (server.sign_in(&anna_key), server.sign_in(&ben_key));
    for (who, text) in [(&a, "anna"), (&b, "ben")] {
        let text = json!({ "text": text });
        assert_eq!(server.ask(who, "PUT", "/api/settings", &text).status, 200);
        assert_eq!(server.ask(who, "PUT", "/api/hotkeys", &text).status, 200);
        assert_eq!(
            server
                .ask(
                    who,
                    "PUT",
                    "/api/files",
                    &json!({ "controls": text["text"] })
                )
                .status,
            200
        );
    }
    let saves = format!("/api/games/{game}/saves");
    let kept = server.ask(
        &a,
        "POST",
        &format!("{saves}?kind=battery"),
        &json!("anna's"),
    );
    assert!(kept.status < 300, "{}", kept.body);
    let save = kept.json()["id"].as_i64().expect("a save");
    for path in ["/api/settings", "/api/hotkeys", "/api/files"] {
        let theirs = server.get(&b, path).body;
        assert!(
            theirs.contains("ben") && !theirs.contains("anna"),
            "{path}: {theirs}"
        );
    }
    assert_eq!(
        server.get(&b, &saves).json().as_array().map(Vec::len),
        Some(0)
    );
    for (method, path) in [
        ("GET", format!("/api/saves/{save}")),
        ("DELETE", format!("/api/saves/{save}")),
        ("POST", format!("/api/saves/{save}/use")),
        ("GET", format!("/api/saves/{save}/picture")),
    ] {
        assert_eq!(
            server.ask(&b, method, &path, &Value::Null).status,
            404,
            "{method} {path}"
        );
    }
    assert_eq!(
        server.get(&a, &format!("/api/saves/{save}")).body,
        "\"anna's\""
    );

    // Who else is on the server is the admin's to know.
    let info = server.get(&b, "/api/server/info").json();
    assert_eq!(info["profiles"].as_array().map(Vec::len), Some(1), "{info}");
    assert_eq!(info["profiles"][0]["id"], ben);
    assert_eq!(
        (info["keys"].clone(), info["folders"].clone()),
        (json!([]), json!([]))
    );
    let all = server.get(&server.root, "/api/server/profiles").body;
    assert!(
        all.contains(&anna)
            && all.contains(&ben)
            && !server.get(&b, "/api/server/profiles").body.contains(&anna)
    );

    // Somebody else's running game is neither theirs to see nor to stop.
    let started = server.ask(&a, "POST", "/api/streams", &json!({ "game_id": game }));
    assert!(started.status < 300, "{}", started.body);
    let stream = started.json()["id"].as_str().expect("a stream").to_owned();
    assert_eq!(server.get(&b, "/api/streams").json(), json!([]));
    for (method, path, body) in [
        ("DELETE", format!("/api/streams/{stream}"), Value::Null),
        (
            "PATCH",
            format!("/api/streams/{stream}"),
            json!({ "multiplayer": true }),
        ),
        ("POST", format!("/api/streams/{stream}/save"), Value::Null),
        (
            "POST",
            format!("/api/streams/{stream}/state/save"),
            json!({ "slot": 1 }),
        ),
    ] {
        let status = server.ask(&b, method, &path, &body).status;
        assert!(matches!(status, 403 | 404), "{method} {path}: {status}");
    }
    for path in ["ws", "game"] {
        assert_eq!(
            server
                .socket(&b, &format!("/api/streams/{stream}/{path}"))
                .err(),
            Some(404)
        );
        assert!(
            server
                .socket(&a, &format!("/api/streams/{stream}/{path}"))
                .is_ok()
        );
    }
    // Also when it is listed: others come through a room, which says what they may do.
    assert_eq!(
        server
            .ask(
                &a,
                "PATCH",
                &format!("/api/streams/{stream}"),
                &json!({ "multiplayer": true })
            )
            .status,
        200
    );
    assert_eq!(
        server
            .socket(&b, &format!("/api/streams/{stream}/game"))
            .err(),
        Some(404)
    );
}

/// Someone in a room: their socket, and their ticket.
fn enter(server: &Server, who: &str, room: &str, invite: &str) -> (Socket, String) {
    let invite = if invite.is_empty() {
        String::new()
    } else {
        format!("&invite={invite}")
    };
    let mut socket = server
        .socket(
            who,
            &format!("/api/rooms/{room}/ws?client=web&name=Friend{invite}"),
        )
        .expect("in the room");
    let welcome = socket.hear("welcome").expect("a welcome");
    (
        socket,
        welcome["ticket"].as_str().expect("a ticket").to_owned(),
    )
}

#[test]
fn a_friend_with_a_link_reaches_their_room_and_nothing_else() {
    let server = Server::start_streaming(&[]);
    let (_, anna, _) = server.person("Anna");
    let (room, play, watch) = server.room(&anna);
    let other = server.room(&server.root).0;
    let (mut host, host_ticket) = enter(&server, &anna, &room, "");
    let (_friend, ticket) = enter(&server, "", &room, &watch);
    assert_ne!(ticket, host_ticket);

    // The link opens this room alone, and is no way in to anything of the server's.
    assert_eq!(
        server
            .socket("", &format!("/api/rooms/{other}/ws?invite={watch}"))
            .err(),
        Some(404)
    );
    assert_eq!(
        server
            .socket("", &format!("/api/rooms/{room}/ws?invite=wrong"))
            .err(),
        Some(404)
    );
    assert_eq!(
        server.socket("", &format!("/api/rooms/{room}/ws")).err(),
        Some(404)
    );
    assert_eq!(
        server
            .socket("", &format!("/api/rooms/{other}/media?ticket={ticket}"))
            .err(),
        Some(404)
    );
    for (method, path, may, body) in routes() {
        if may != May::Anybody
            && may != May::Guest
            && !path.ends_with("/ws")
            && !path.ends_with("/game")
            && !path.contains("/webtransport/line")
        {
            let id = if path.contains("/rooms/") {
                &room
            } else {
                "77"
            };
            let at = path
                .replace("{id}", id)
                .replace("{*name}", "x")
                .replace("{*key}", "x.webp");
            for secret in [&watch, &play, &ticket] {
                let status = server.ask(secret, method, &at, &body).status;
                assert_eq!(status, 401, "{method} {path} with a link's token");
                let cookie = format!("ef_session={secret}");
                assert_eq!(
                    server.ask(&cookie, method, &at, &body).status,
                    401,
                    "{method} {path} with its cookie"
                );
            }
        }
    }

    // In it they see and hear the game, and change nothing of it.
    let mut media = server
        .socket("", &format!("/api/rooms/{room}/media?ticket={ticket}"))
        .expect("the stream");
    media.say("SETTINGS,{\"video_bitrate\":1}");
    media.say("STOP_VIDEO");
    media.say("REQUEST_KEYFRAME");
    assert_eq!(
        media.next(|t| Some(t.to_owned())).as_deref(),
        Some("heard REQUEST_KEYFRAME")
    );
    let mut game = server
        .socket("", &format!("/api/rooms/{room}/game?ticket={ticket}"))
        .expect("the game");
    game.say("{\"type\":\"quit\"}");
    game.say("{\"type\":\"ping\",\"at\":5}");
    let heard = game.next(|t| Some(t.to_owned())).unwrap_or_default();
    assert!(!heard.contains("quit"), "{heard}");

    // The host has them leave: all of it closes, and their ticket is none any more.
    let members = members_heard(&mut host);
    let id = members
        .iter()
        .find(|(_, role)| role == "viewer")
        .expect("the friend")
        .0;
    host.say(&json!({ "type": "kick", "member": id }).to_string());
    assert!(media.closes(), "the picture");
    assert!(game.closes(), "the game");
    assert_eq!(
        server
            .socket("", &format!("/api/rooms/{room}/media?ticket={ticket}"))
            .err(),
        Some(404)
    );

    // The room ends, and its links with it.
    assert_eq!(
        server
            .ask(&anna, "DELETE", &format!("/api/rooms/{room}"), &Value::Null)
            .status,
        200
    );
    assert_eq!(
        server
            .socket("", &format!("/api/rooms/{room}/ws?invite={play}"))
            .err(),
        Some(404)
    );
}

/// Who is in a room once somebody came to its host, as the host hears it: each one's number and role.
fn members_heard(host: &mut Socket) -> Vec<(u64, String)> {
    host.next(|text| {
        let value: Value = serde_json::from_str(text).ok()?;
        let members = value["room"]["members"]
            .as_array()
            .filter(|all| all.len() > 1)?;
        let one = |m: &Value| {
            (
                m["id"].as_u64().unwrap_or(0),
                m["role"].as_str().unwrap_or("").to_owned(),
            )
        };
        Some(members.iter().map(one).collect())
    })
    .expect("the room's state")
}

#[test]
fn a_way_in_that_is_taken_away_closes_what_it_opened() {
    let server = Server::start_streaming(&[]);
    let root = server.root.clone();
    let (anna, key, key_id) = server.person("Anna");
    let game = server.game().expect("a game");
    let start = |who: &str| {
        let made = server.ask(who, "POST", "/api/streams", &json!({ "game_id": game }));
        assert!(made.status < 300, "{}", made.body);
        made.json()["id"].as_str().expect("a stream").to_owned()
    };

    // Two browsers of one key, and the app: signing one out leaves the others.
    let stream = start(&key);
    let path = format!("/api/streams/{stream}/game");
    let (one, two) = (server.sign_in(&key), server.sign_in(&key));
    let mut first = server.socket(&one, &path).expect("a socket");
    let mut second = server.socket(&two, &path).expect("a socket");
    let mut app = server.socket(&key, &path).expect("a socket");
    assert_eq!(
        server
            .ask(&one, "POST", "/api/auth/logout", &Value::Null)
            .status,
        200
    );
    assert!(first.closes(), "the browser that signed out");
    assert!(second.answers() && app.answers(), "and no other");

    // The key is revoked, and everything that came in with it is out.
    let (room, ..) = server.room(&key);
    let (mut hosting, _) = enter(&server, &key, &room, "");
    assert_eq!(
        server
            .ask(
                &root,
                "DELETE",
                &format!("/api/server/keys/{key_id}"),
                &Value::Null
            )
            .status,
        200
    );
    assert!(second.closes() && app.closes() && hosting.closes());
    assert_eq!(server.get(&two, "/api/games").status, 401);

    // A login that is switched off, and a profile that is deleted, have nothing running either.
    for way in ["disabled", "deleted"] {
        let new_key = server
            .ask(
                &root,
                "POST",
                "/api/server/keys",
                &json!({ "name": "new", "profile_id": anna }),
            )
            .json();
        let key = new_key["key"].as_str().expect("a key").to_owned();
        let stream = start(&key);
        let (room, play, _) = server.room(&key);
        let mut playing = server
            .socket(&key, &format!("/api/streams/{stream}/ws"))
            .expect("a socket");
        let (mut hosting, _) = enter(&server, &key, &room, "");
        let (mut friend, _) = enter(&server, "", &room, &play);
        let at = format!("/api/server/profiles/{anna}");
        let done = if way == "disabled" {
            server.ask(
                &root,
                "PATCH",
                &at,
                &json!({ "login": "anna", "disabled": true }),
            )
        } else {
            server.ask(&root, "DELETE", &at, &Value::Null)
        };
        assert_eq!(done.status, 200, "{}", done.body);
        assert!(playing.closes() && hosting.closes(), "{way}");
        assert!(friend.hear("ended").is_some(), "the friend is told");
        soon("their games end", || {
            server.get(&root, "/api/streams").json() == json!([])
        });
        assert_eq!(server.get(&root, "/api/rooms").json(), json!([]), "{way}");
        assert!(
            matches!(server.get(&key, "/api/games").status, 401 | 403),
            "{way}"
        );
        if way == "disabled" {
            // Made no login again, the profile's keys work as before.
            assert_eq!(
                server
                    .ask(&root, "PATCH", &at, &json!({ "login": null }))
                    .status,
                200
            );
        }
    }
}

#[test]
fn a_demoted_or_deleted_admin_loses_access_at_once() {
    let server = Server::start(&[]);
    let (second, key, _) = server.person("Second admin");
    let at = format!("/api/server/profiles/{second}");
    let set = |admin: bool| {
        server
            .ask(&server.root, "PATCH", &at, &json!({ "is_admin": admin }))
            .status
    };
    assert_eq!(set(true), 200);
    let browser = server.sign_in(&key);
    let me = server.get(&browser, "/api/me").json();
    assert_eq!(
        (me["profile_id"].clone(), me["is_admin"].clone()),
        (json!(second), json!(true))
    );
    // Once demoted, they immediately lose admin rights.
    assert_eq!(set(false), 200);
    assert_eq!(server.get(&browser, "/api/me").json()["is_admin"], false);
    assert_eq!(
        server
            .ask(&browser, "POST", "/api/library/rescan", &Value::Null)
            .status,
        403
    );
    // Once deleted, their browser session is rejected immediately.
    assert_eq!(
        server.ask(&server.root, "DELETE", &at, &Value::Null).json()["ok"],
        true
    );
    assert_eq!(
        server.get(&browser, "/api/games").status,
        401,
        "and nobody once their profile is gone"
    );
}

#[test]
fn wrong_keys_lock_their_address_out_for_a_while_and_nobody_else() {
    let server = Server::start(&[
        ("EMUSERVER_TRUSTED_PROXIES", "127.0.0.1".into()),
        ("EMUSERVER_LOCKOUT_SECONDS", "3600".into()),
    ]);
    let login = |from: &str, key: &str| {
        let answer = send(
            "POST",
            &format!("{}/api/auth/login", server.url),
            &[("x-forwarded-for", from)],
            &json!({ "key": key }).to_string(),
        );
        (answer.status, answer.headers.contains_key("retry-after"))
    };
    let (_, device, _) = server.person("Player");
    // An app that goes on with a key that is gone locks nobody out.
    for _ in 0..8 {
        assert_eq!(login("203.0.113.5", "efk_00_00"), (401, false));
    }
    for _ in 0..5 {
        assert_eq!(login("203.0.113.5", "efr_wrong"), (401, false));
    }
    assert_eq!(login("203.0.113.5", "efr_wrong"), (429, true));
    assert_eq!(
        login("203.0.113.5", &server.root),
        (429, true),
        "the right one neither"
    );
    let bearer = [
        ("x-forwarded-for", "203.0.113.5"),
        ("authorization", &*server.bearer()),
    ];
    assert_eq!(
        get(&format!("{}/api/games", server.url), &bearer).status,
        401,
        "nor on another route"
    );
    assert_eq!(
        login("1.1.1.1, 203.0.113.5", &server.root).0,
        429,
        "whatever they write before their address"
    );
    assert_eq!(
        login("198.51.100.7", &server.root).0,
        200,
        "somebody else is not"
    );
    // The keys themselves are never in the log.
    let log = server.log();
    assert!(
        log.contains("A wrong key was refused from 203.0.113.5"),
        "{log}"
    );
    assert!(!log.contains("efr_wrong") && !log.contains(&device));

    // It ends by itself.
    let short = Server::start(&[("EMUSERVER_LOCKOUT_SECONDS", "3".into())]);
    let try_key = |key: &str| {
        short
            .ask("", "POST", "/api/auth/login", &json!({ "key": key }))
            .status
    };
    soon("a lockout", || try_key("wrong") == 429);
    soon("its end", || try_key(&short.root) == 200);

    // Behind a proxy that the server was not told of, everybody has one address: a stranger's wrong
    // keys do not keep the right one out.
    let untold = Server::start(&[]);
    let try_key = |key: &str| {
        let body = json!({ "key": key }).to_string();
        send(
            "POST",
            &format!("{}/api/auth/login", untold.url),
            &[("x-forwarded-for", "203.0.113.5")],
            &body,
        )
        .status
    };
    for _ in 0..5 {
        assert_eq!(try_key("wrong"), 401);
    }
    assert_eq!(try_key("wrong"), 429);
    assert_eq!(try_key(&untold.root), 200);
}

#[test]
fn an_address_that_guesses_keys_is_banned_for_a_while() {
    let server = Server::start(&[
        ("EMUSERVER_TRUSTED_PROXIES", "127.0.0.1".into()),
        ("EMUSERVER_BAN_SECONDS", "4".into()),
    ]);
    let login = |from: &str, key: &str| {
        let body = json!({ "key": key }).to_string();
        send(
            "POST",
            &format!("{}/api/auth/login", server.url),
            &[("x-forwarded-for", from)],
            &body,
        )
        .status
    };
    let page = |from: &str, more: &[(&str, &str)]| {
        let mut headers = vec![("x-forwarded-for", from)];
        headers.extend_from_slice(more);
        get(&format!("{}/", server.url), &headers).status
    };
    let (_, device, _) = server.person("Player");
    let browser = server.sign_in(&server.root);
    let (guest, home) = ("203.0.113.5", "192.168.1.5");
    // The same wrong key again and again is an old app, and no guess.
    for _ in 0..30 {
        assert_eq!(login(guest, "efk_00_00"), 401);
    }
    assert_ne!(page(guest, &[]), 403);
    for i in 1..10 {
        assert_eq!(login(guest, &format!("efk_00_0{i}")), 401);
        assert_eq!(login(home, &format!("efk_00_0{i}")), 401);
    }
    // Every answer is a refusal, the page's and the right root key's too.
    assert_eq!(page(guest, &[]), 403);
    assert_eq!(login(guest, &server.root), 403);
    assert_eq!(page(guest, &[("authorization", &server.bearer())]), 403);
    // Who is signed in goes on, and so does everybody else.
    assert_ne!(page(guest, &[("cookie", &browser)]), 403);
    assert_ne!(
        page(guest, &[("authorization", &format!("Bearer {device}"))]),
        403
    );
    assert_ne!(page("198.51.100.7", &[]), 403);
    // An address of a home's own network is never banned.
    assert_eq!(login(home, "efk_00_99"), 401);
    assert_ne!(page(home, &[]), 403);
    assert!(
        server.log().contains("Banned 203.0.113.5 for 4 seconds"),
        "{}",
        server.log()
    );
    soon("its end", || login(guest, &server.root) == 200);
}

#[test]
fn a_page_of_another_site_does_nothing_with_a_browsers_cookie() {
    let server = Server::start_streaming(&[]);
    let browser = server.sign_in(&server.root);
    let host = server.url.trim_start_matches("http://").to_owned();
    let own = server.url.clone();
    let post = |origin: &[(&str, &str)]| {
        let mut headers = vec![("cookie", browser.as_str())];
        headers.extend_from_slice(origin);
        send(
            "POST",
            &format!("{}/api/library/rescan", server.url),
            &headers,
            "",
        )
        .status
    };
    assert_eq!(post(&[("origin", &own)]), 200);
    assert_eq!(post(&[]), 200, "a client that is no browser");
    let port = format!("http://{}:1", host.split(':').next().expect("a host"));
    for foreign in ["https://evil.example", "null", port.as_str()] {
        assert_eq!(post(&[("origin", foreign)]), 403, "{foreign}");
    }
    assert_eq!(post(&[("sec-fetch-site", "same-site")]), 403);
    let (room, ..) = server.room(&server.root);
    let path = format!("/api/rooms/{room}/ws");
    assert_eq!(
        server
            .socket_with(&browser, &path, &[("origin", "https://evil.example")])
            .err(),
        Some(403)
    );
    assert!(
        server
            .socket_with(&browser, &path, &[("origin", &own)])
            .is_ok()
    );

    // No other site shows the page in a frame, and an answer is what it says it is.
    let page = server.get("", "/api/me");
    assert_eq!(
        page.headers
            .get("x-content-type-options")
            .map(String::as_str),
        Some("nosniff")
    );
    assert!(page.headers["content-security-policy"].contains("frame-ancestors 'none'"));
    assert!(
        server.get("", "/").headers["content-security-policy"].contains("frame-ancestors 'self'")
    );
}

#[test]
fn what_a_stranger_sends_is_refused_before_it_is_read() {
    use std::io::{Read as _, Write as _};
    let server = Server::start(&[]);
    let mut stream =
        std::net::TcpStream::connect(server.url.trim_start_matches("http://")).expect("the server");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("a timeout");
    // Sixty megabytes are announced, and none come.
    write!(stream, "PUT /api/files HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\ncontent-length: 60000000\r\n\r\n")
        .expect("a request");
    let mut answer = [0u8; 12];
    stream
        .read_exact(&mut answer)
        .expect("an answer without the body");
    assert_eq!(&answer, b"HTTP/1.1 401");
    let long = json!({ "key": "x".repeat(100_000) });
    assert_eq!(server.ask("", "POST", "/api/auth/login", &long).status, 413);
}
