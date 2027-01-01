//! Signing in from elsewhere, against the real program: a reverse proxy that signs people in, and an
//! OpenID Connect provider, each a made-up one on loopback.

mod common;

use std::net::TcpListener;

use common::{Provider, Server, forward_auth_proxy, free_port, get, now, proxy_env, send};
use serde_json::{Value, json};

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

#[test]
fn a_header_that_a_visitor_wrote_makes_nobody_of_them() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let proxy = format!("http://{}", listener.local_addr().expect("an address"));
    // The proxy of another address is trusted: what comes from here is a visitor's.
    let mut env = proxy_env(&proxy);
    env[0].1 = "10.255.255.1".into();
    let server = Server::start(&env);
    forward_auth_proxy(listener, server.url.clone());
    let written = [
        ("Remote-User", "alice"),
        ("Remote-Groups", "admins"),
        ("x-forwarded-for", "10.255.255.1"),
        ("x-emuserver-peer", "10.255.255.1"),
        ("x-emuserver-https", "1"),
        ("x-forwarded-proto", "https"),
        ("x-forwarded-host", "evil.example"),
    ];
    let me = get(&format!("{}/api/me", server.url), &written).json();
    assert_eq!(me["authenticated"], false, "{me}");
    let mut with_key = written.to_vec();
    let bearer = server.bearer();
    with_key.push(("authorization", &bearer));
    let arrival = get(&format!("{}/api/server/signin", server.url), &with_key).json()["arrival"].clone();
    assert_eq!(
        (arrival["peer"].clone(), arrival["client"].clone(), arrival["trusted"].clone(), arrival["https"].clone()),
        (json!("127.0.0.1"), json!("127.0.0.1"), json!(false), json!(false)),
        "{arrival}"
    );
    assert!(!arrival["request_url"].as_str().unwrap_or("").contains("evil"), "{arrival}");

    // From the trusted proxy: a key that is none, which a proxy may let past its sign-in, is not
    // made good by a name beside it; and a server whose public address is not set asks nobody that
    // a visitor names.
    let port = free_port();
    let mut env = proxy_env("");
    env.push(("EMUSERVER_PROXY_AUTH_UNCHECKED", "true".into()));
    let server = Server::start_on(port, &env);
    let games = format!("{}/api/games", server.url);
    assert_eq!(get(&games, &[("Remote-User", "alice")]).status, 200, "unchecked takes the proxy's word");
    assert_eq!(get(&games, &[("Remote-User", "alice"), ("authorization", "Bearer efk_00_00")]).status, 401);
    let trap = TcpListener::bind("127.0.0.1:0").expect("a port");
    trap.set_nonblocking(true).expect("a listener");
    let named = trap.local_addr().expect("an address").to_string();
    let server = Server::start(&proxy_env(""));
    let visitor = [("Remote-User", "alice"), ("host", named.as_str()), ("x-forwarded-host", named.as_str()), ("cookie", "sso=alice")];
    assert_eq!(get(&format!("{}/api/me", server.url), &visitor).json()["authenticated"], false);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(trap.accept().is_err(), "nobody was asked");
    let view = server.get(&server.root, "/api/server/signin").json();
    assert!(view["proxy"]["result"]["detail"].as_str().unwrap_or("").contains("EMUSERVER_PUBLIC_URL"), "{view}");
}

fn oidc_env(provider: &Provider) -> Vec<(&'static str, String)> {
    vec![
        ("EMUSERVER_OIDC_ISSUER", provider.issuer.clone()),
        ("EMUSERVER_OIDC_CLIENT_ID", "emuserver".into()),
        ("EMUSERVER_OIDC_CLIENT_SECRET", "s3cret".into()),
        ("EMUSERVER_ADMIN_GROUP", "admins".into()),
        ("EMUSERVER_HOLD_NEW_USERS", "false".into()),
    ]
}

#[test]
fn an_id_token_that_is_not_right_in_every_part_signs_nobody_in() {
    let provider = Provider::start();
    let server = Server::start(&oidc_env(&provider));
    let who = |more: Value| {
        let mut claims = json!({ "sub": "u-1", "preferred_username": "eve" });
        for (name, value) in more.as_object().expect("claims") {
            claims[name] = value.clone();
        }
        claims
    };
    for (what, wrong) in [
        ("a signature of something else", json!({ "forged": true })),
        ("no signature", json!({ "alg": "none" })),
        ("a signature with a shared secret", json!({ "alg": "HS256" })),
        ("a key that the provider has not", json!({ "kid": "k9" })),
        ("another issuer", json!({ "iss": "https://evil.example" })),
        ("another client", json!({ "aud": "other" })),
        ("a token given to another client", json!({ "aud": ["emuserver", "other"], "azp": "other" })),
        ("a token that ended", json!({ "exp": now() - 600 })),
        ("a token of tomorrow", json!({ "iat": now() + 86_400 })),
        ("the nonce of another sign-in", json!({ "nonce": "replayed" })),
        ("no account", json!({ "sub": "" })),
    ] {
        let end = provider.sign_in(&server, who(wrong));
        assert_eq!(end.unwrap_err(), "../../../#signin-error=token", "{what}");
    }
    let none = provider.sign_in(&server, json!({ "sub": "u-1" }));
    assert_eq!(none.unwrap_err(), "../../../#signin-error=claim");
    let logins = server.get(&server.root, "/api/server/signin").json()["logins"].clone();
    assert_eq!(logins, json!([]), "none of them left a login");
    // What the provider wrote stays on one line of the log.
    let refused = get(
        &format!("{}/api/auth/oidc/callback?error=x&error_description=a%0A%5BINFO%5D%20Admin%20signed%20in", server.url),
        &[],
    );
    assert_eq!(refused.status, 200);
    assert!(!server.log().lines().any(|l| l.starts_with("[INFO] Admin")), "{}", server.log());
    // Two minutes of the clocks being apart are fine.
    assert!(provider.sign_in(&server, who(json!({ "iat": now() + 60, "exp": now() - 60 }))).is_ok());
}

#[test]
fn an_account_keeps_its_login_and_a_login_its_account() {
    let provider = Provider::start();
    let mut env = oidc_env(&provider);
    env.push(("EMUSERVER_PUBLIC_URL", "https://games.example.com".into()));
    let server = Server::start(&env);
    // The address to come back to is the setting's, whatever the request says.
    let login = get(&format!("{}/api/auth/oidc/login", server.url), &[("host", "evil.example"), ("x-forwarded-host", "evil.example")]);
    let to = login.headers.get("location").cloned().unwrap_or_default();
    assert!(to.contains("redirect_uri=https%3A%2F%2Fgames.example.com%2Fapi%2Fauth%2Foidc%2Fcallback"), "{to}");

    let me = |browser: &str| server.get(browser, "/api/me").json();
    let bob = provider.sign_in(&server, json!({ "sub": "b-1", "preferred_username": "bob" })).unwrap();
    let id = me(&bob)["profile_id"].clone();
    // Renamed at the provider, bob is still bob here; and who takes the old name is somebody else.
    let renamed = provider.sign_in(&server, json!({ "sub": "b-1", "preferred_username": "robert" })).unwrap();
    assert_eq!(me(&renamed)["profile_id"], id);
    let taker = provider.sign_in(&server, json!({ "sub": "x-9", "preferred_username": "bob" }));
    assert_eq!(taker.unwrap_err(), "../../../#signin-error=bound");

    // A group that is taken away at the provider is gone with the next sign-in, in every browser.
    let admin = provider.sign_in(&server, json!({ "sub": "a-1", "preferred_username": "alice", "groups": ["admins"] })).unwrap();
    assert_eq!(me(&admin)["is_admin"], true);
    let later = provider.sign_in(&server, json!({ "sub": "a-1", "preferred_username": "alice", "groups": [] })).unwrap();
    assert_eq!((me(&admin)["is_admin"].clone(), me(&later)["is_admin"].clone()), (json!(false), json!(false)));

    // A device's key sleeps while its login is signed out, and wakes with it.
    let path = format!("/api/server/profiles/{}", id.as_str().expect("an id"));
    let made = server.ask(&server.root, "POST", "/api/server/keys", &json!({ "name": "phone", "profile_id": id })).json();
    let key = made["key"].as_str().expect("a key").to_owned();
    assert_eq!(server.get(&key, "/api/games").status, 200);
    server.ask(&bob, "POST", "/api/auth/logout", &Value::Null);
    assert_eq!((server.get(&bob, "/api/games").status, server.get(&key, "/api/games").status), (401, 401));
    let again = provider.sign_in(&server, json!({ "sub": "b-1", "preferred_username": "bob" })).unwrap();
    assert_eq!(server.get(&key, "/api/games").status, 200);

    // The login is switched off, on again, and taken away: its browsers are out each time.
    assert_eq!(server.ask(&server.root, "PATCH", &path, &json!({ "disabled": true })).status, 200);
    assert_eq!((server.get(&again, "/api/games").status, server.get(&key, "/api/games").status), (401, 403));
    let off = provider.sign_in(&server, json!({ "sub": "b-1", "preferred_username": "bob" }));
    assert_eq!(off.unwrap_err(), "../../../#signin-error=disabled");
    server.ask(&server.root, "PATCH", &path, &json!({ "disabled": false }));
    let again = provider.sign_in(&server, json!({ "sub": "b-1", "preferred_username": "bob" })).unwrap();
    assert_eq!(server.ask(&server.root, "PATCH", &path, &json!({ "login": null })).status, 200);
    assert_eq!(server.get(&again, "/api/games").status, 401, "no login, no sign-in");
}

#[test]
fn a_root_key_that_was_replaced_or_switched_off_takes_its_browsers_with_it() {
    let port = free_port();
    let server = Server::start_on(port, &[]);
    let browser = server.sign_in(&server.root);
    let (_, device, _) = server.person("Player");
    let phone = server.sign_in(&device);
    let games = |s: &Server, who: &str| s.get(who, "/api/games").status;
    let server = server.again(port, &[]);
    assert_eq!((games(&server, &browser), games(&server, &phone)), (200, 200), "a start changes nothing");
    let server = server.again(port, &[("EMUSERVER_ROOT_SIGN_IN", "false".into())]);
    assert_eq!((games(&server, &browser), games(&server, &phone)), (401, 200));
    std::fs::remove_file(server.home.path().join("data/root_key")).expect("the key's file");
    let old = server.root.clone();
    let server = server.again(port, &[]);
    assert_ne!(server.root, old);
    assert_eq!((games(&server, &old), games(&server, &browser), games(&server, &phone)), (401, 401, 200));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(server.home.path().join("data/root_key")).expect("a file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn new_user_default_policy_applies_to_oidc_logins_and_can_be_edited_per_profile() {
    let provider = Provider::start();
    let mut env = oidc_env(&provider);
    env.push(("EMUSERVER_HOLD_NEW_USERS", "false".into()));
    let server = Server::start(&env);

    // Setting admin as the default policy for auto-created external users is refused.
    let bad = server.ask(
        &server.root,
        "PUT",
        "/api/server/signin",
        &json!({ "new_user_policy": { "role": "admin" } }),
    );
    assert_eq!(bad.status, 400);

    // Configure a restricted Kids default policy via PUT /api/server/signin.
    let put = server.ask(
        &server.root,
        "PUT",
        "/api/server/signin",
        &json!({
            "new_user_policy": {
                "role": "kids",
                "can_issue_keys": false,
                "allow_web": true,
                "allow_app": true,
                "allow_stream": true,
                "allow_download": false,
                "allow_multiplayer": false,
                "allow_save_sync": false,
                "allowed_systems": ["nes"],
                "kids": {
                    "allow_save_states": true,
                    "allow_save_delete": false,
                    "allow_favorites_edit": false,
                    "allow_settings": false
                }
            }
        }),
    );
    assert_eq!(put.status, 200, "{}", put.body);
    let view = put.json();
    assert_eq!(view["settings"]["new_user_policy"]["from"], "page");
    assert_eq!(view["settings"]["new_user_policy"]["value"]["role"], "kids");

    // A newly auto-created OIDC user inherits that policy immediately.
    let kid_cookie = provider
        .sign_in(&server, json!({ "sub": "kid-1", "preferred_username": "maya" }))
        .expect("oidc sign-in");
    let me = server.get(&kid_cookie, "/api/me").json();
    assert_eq!(me["authenticated"], true, "{me}");
    assert_eq!(me["role"], "kids");
    assert_eq!(me["permissions"]["allow_download"], false);
    assert_eq!(me["permissions"]["allow_multiplayer"], false);
    assert_eq!(me["permissions"]["allow_save_sync"], false);
    assert_eq!(me["permissions"]["allowed_systems"], json!(["nes"]));

    // Admin edits that login's profile via PATCH /api/server/profiles/{id}, lifting restrictions.
    let pid = me["profile_id"].as_str().expect("profile_id").to_owned();
    let patch = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/profiles/{pid}"),
        &json!({
            "role": "user",
            "can_issue_keys": true,
            "allow_download": true,
            "allow_multiplayer": true,
            "allow_save_sync": true,
            "allowed_systems": null
        }),
    );
    assert_eq!(patch.status, 200, "{}", patch.body);

    let after = server.get(&kid_cookie, "/api/me").json();
    assert_eq!(after["role"], "user");
    assert_eq!(after["permissions"]["can_issue_keys"], true);
    assert_eq!(after["permissions"]["allow_download"], true);
    assert_eq!(after["permissions"]["allow_save_sync"], true);
    assert_eq!(after["permissions"]["allowed_systems"], Value::Null);
}

#[test]
fn front_door_hardening_hides_proxy_headers_blocks_held_probe_and_enforces_bans_with_garbage_xff() {
    let provider = Provider::start();
    let server = Server::start(&[
        ("EMUSERVER_TRUSTED_PROXIES", "127.0.0.1".into()),
        ("EMUSERVER_PROXY_AUTH_USER_HEADER", "Remote-User".into()),
        ("EMUSERVER_PROXY_AUTH_GROUPS_HEADER", "Remote-Groups".into()),
        ("EMUSERVER_OIDC_ISSUER", provider.issuer.clone()),
        ("EMUSERVER_OIDC_CLIENT_ID", "emuserver".into()),
        ("EMUSERVER_OIDC_CLIENT_SECRET", "s3cret".into()),
        ("EMUSERVER_WEBTRANSPORT", "true".into()),
    ]);

    // Unauthenticated callers on /api/auth/proxy do not learn configured header names, even if
    // they send a user header through an unverified/unsettled proxy.
    let unauth = get(&format!("{}/api/auth/proxy", server.url), &[]).json();
    assert!(unauth.get("headers").is_none(), "{unauth}");
    let unverified = get(
        &format!("{}/api/auth/proxy", server.url),
        &[("Remote-User", "alice")],
    )
    .json();
    assert!(unverified.get("headers").is_none(), "{unverified}");

    // Signed-in callers still receive the configured header names for browser self-checks.
    let authed = get(
        &format!("{}/api/auth/proxy", server.url),
        &[("authorization", &server.bearer())],
    )
    .json();
    assert_eq!(
        authed["headers"],
        json!(["Remote-User", "Remote-Groups"]),
        "{authed}"
    );

    // Held logins cannot mint WebTransport probe offers.
    let held_cookie = provider
        .sign_in(&server, json!({ "sub": "h-1", "preferred_username": "helduser" }))
        .expect("oidc sign-in");
    let probe = send(
        "POST",
        &format!("{}/api/webtransport/probe", server.url),
        &[("cookie", &held_cookie)],
        "",
    );
    assert_eq!(probe.status, 401, "{}", probe.body);

    // Unauthenticated room WebTransport /line rejects bogus tickets with 404 before upgrade.
    let bogus_line = get(
        &format!("{}/api/rooms/77/webtransport/line?wt=bogus", server.url),
        &[
            ("connection", "Upgrade"),
            ("upgrade", "websocket"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
    );
    assert_eq!(bogus_line.status, 404, "{}", bogus_line.body);

    // Client-injected garbage on the left of X-Forwarded-For cannot evade IP bans behind a proxy.
    for i in 0..10 {
        let resp = send(
            "POST",
            &format!("{}/api/auth/login", server.url),
            &[("x-forwarded-for", "garbage, 203.0.113.55")],
            &json!({ "key": format!("efk_deadbeef_{i:048x}") }).to_string(),
        );
        assert_eq!(resp.status, 401, "guess {i}: {}", resp.body);
    }
    let banned = get(
        &format!("{}/api/auth/config", server.url),
        &[("x-forwarded-for", "garbage, 203.0.113.55")],
    );
    assert_eq!(banned.status, 403, "{}", banned.body);
}
