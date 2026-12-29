//! End-to-end integration tests for access control:
//! two-level virtual-user profiles & child app keys (`admin`, `user`, `kids`), web/app channel
//! enforcement, per-system restrictions, download/streaming/multiplayer capabilities,
//! Kids catalog ("Add to kids") & capability enforcement, CLI key issuance, rescan, and docs proxy.

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use common::Server;
use serde_json::{Value, json};

/// Starts a server with NES, SNES, and GBA ROMs plus the fake streaming session binary.
fn multi_system_server() -> (Server, String, String, String) {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(home.path().join("library/nes")).expect("nes dir");
    std::fs::create_dir_all(home.path().join("library/snes")).expect("snes dir");
    std::fs::create_dir_all(home.path().join("library/gba")).expect("gba dir");

    let nes_rom: Vec<u8> = b"NES\x1a"
        .iter()
        .copied()
        .chain((0..4096u32).map(|n| (n * 5) as u8))
        .collect();
    std::fs::write(home.path().join("library/nes/Super Mario Bros.nes"), nes_rom).expect("nes");
    std::fs::write(home.path().join("library/snes/Super Metroid.sfc"), vec![0x22; 32768])
        .expect("snes");
    std::fs::write(home.path().join("library/gba/Minish Cap.gba"), vec![0x33; 16384]).expect("gba");

    let env = common::fake_session(home.path());
    let server = Server::start_in_dir(home, &env);
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let games = server.get(&server.root, "/api/games").json();
        if let Some(arr) = games.as_array()
            && arr.len() == 3
        {
            let find = |sys: &str| {
                arr.iter()
                    .find(|g| g["system"] == sys)
                    .and_then(|g| g["id"].as_str())
                    .map(str::to_owned)
            };
            if let (Some(nes), Some(snes), Some(gba)) = (find("nes"), find("snes"), find("gba")) {
                return (server, nes, snes, gba);
            }
        }
        assert!(Instant::now() < end, "games did not index");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Not a test: fake session entrypoint invoked by `common::fake_session`.
#[test]
#[ignore = "the server's own child"]
fn emuserver_session() {
    common::serve_session();
}

#[test]
fn role_non_escalation_and_admin_key_list_and_patch() {
    let (server, nes_id, snes_id, _gba_id) = multi_system_server();

    // Server key reports admin role and full permissions on /api/me and /api/auth/login.
    let me = server.get(&server.root, "/api/me").json();
    assert_eq!(me["authenticated"], true);
    assert_eq!(me["role"], "admin");
    assert_eq!(me["is_admin"], true);
    assert_eq!(me["permissions"]["role"], "admin");
    assert_eq!(me["permissions"]["allowed_systems"], Value::Null);

    let login = server.ask("", "POST", "/api/auth/login", &json!({ "key": server.root }));
    assert_eq!(login.status, 200);
    assert_eq!(login.json()["role"], "admin");
    assert_eq!(login.json()["permissions"]["allow_stream"], true);

    // Non-admin profile cannot be granted role=admin even if requested.
    let prof = server
        .ask(&server.root, "POST", "/api/server/profiles", &json!({ "name": "Guest" }))
        .json();
    let prof_id = prof["id"].as_str().expect("profile id");
    let made = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({ "name": "Attempted Admin", "profile_id": prof_id, "role": "admin" }),
    );
    assert_eq!(made.status, 201, "{}", made.body);
    let key = made.json()["key"].as_str().expect("key").to_owned();
    let key_id = made.json()["info"]["id"].as_str().expect("key id").to_owned();
    assert_eq!(made.json()["info"]["role"], "user");
    assert_eq!(server.get(&key, "/api/me").json()["is_admin"], false);
    assert_eq!(server.get(&key, "/api/me").json()["role"], "user");
    assert_eq!(server.get(&key, "/api/server/keys").status, 403);

    // Admin can issue a low-privilege user key bound to the admin profile itself.
    let low_priv = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Low Priv Admin Profile Key",
            "profile_id": "admin",
            "role": "user",
            "allowed_systems": ["nes"]
        }),
    );
    assert_eq!(low_priv.status, 201, "{}", low_priv.body);
    let low_key = low_priv.json()["key"].as_str().expect("key").to_owned();
    assert_eq!(server.get(&low_key, "/api/me").json()["is_admin"], false);
    assert_eq!(server.get(&low_key, "/api/me").json()["role"], "user");
    assert_eq!(server.ask(&low_key, "POST", "/api/library/rescan", &Value::Null).status, 403);
    assert_eq!(server.get(&low_key, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&low_key, &format!("/api/games/{snes_id}/rom")).status, 403);

    // Admin lists keys and patches key permissions in place.
    let listed = server.get(&server.root, "/api/server/keys");
    assert_eq!(listed.status, 200);
    assert!(listed.json().as_array().expect("keys").len() >= 2);

    let patched = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{key_id}"),
        &json!({
            "name": "Narrowed Guest",
            "allow_download": false,
            "allowed_systems": ["snes"]
        }),
    );
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.json()["info"]["name"], "Narrowed Guest");
    assert_eq!(patched.json()["info"]["permissions"]["allow_download"], false);
    assert_eq!(patched.json()["info"]["permissions"]["allowed_systems"], json!(["snes"]));
    assert_eq!(server.get(&key, "/api/games").json().as_array().map(Vec::len), Some(1));
    assert_eq!(server.get(&key, &format!("/api/games/{snes_id}/rom")).status, 200);
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/rom")).status, 403);
}

#[test]
fn web_only_and_app_only_keys_enforce_channel_boundaries() {
    let (server, nes_id, _, _) = multi_system_server();

    // App-only key (`client: "app"` defaults `allow_web: false`).
    let app_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({ "name": "Handheld App", "client": "app", "role": "user" }),
    );
    assert_eq!(app_res.status, 201);
    let app_key = app_res.json()["key"].as_str().expect("key").to_owned();
    assert_eq!(app_res.json()["info"]["permissions"]["allow_app"], true);
    assert_eq!(app_res.json()["info"]["permissions"]["allow_web"], false);
    // Bearer works, web login refused with 403 web_disabled.
    assert_eq!(server.get(&app_key, "/api/me").json()["authenticated"], true);
    assert_eq!(server.get(&app_key, &format!("/api/games/{nes_id}/rom")).status, 200);
    let web_try = server.ask("", "POST", "/api/auth/login", &json!({ "key": app_key }));
    assert_eq!(web_try.status, 403, "{}", web_try.body);
    assert_eq!(web_try.json()["error"], "web_disabled");

    // Web-only key (`client: "web"` defaults `allow_app: false`).
    let web_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({ "name": "Browser Only", "client": "web", "role": "user" }),
    );
    assert_eq!(web_res.status, 201);
    let web_key = web_res.json()["key"].as_str().expect("key").to_owned();
    let web_key_id = web_res.json()["info"]["id"].as_str().expect("id").to_owned();
    // Direct bearer refused on protected endpoints and reported as shut_out=app_disabled on /api/me.
    let me_bearer = server.get(&web_key, "/api/me").json();
    assert_eq!(me_bearer["authenticated"], false);
    assert_eq!(me_bearer["shut_out"], "app_disabled");
    assert_eq!(server.get(&web_key, "/api/games").status, 403);
    // Browser login and cookie session succeed.
    let cookie = server.sign_in(&web_key);
    assert_eq!(server.get(&cookie, "/api/me").json()["authenticated"], true);
    assert_eq!(server.get(&cookie, "/api/games").status, 200);

    // Turning off allow_web on the key immediately locks out the existing browser session.
    let patch = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{web_key_id}"),
        &json!({ "allow_web": false }),
    );
    assert_eq!(patch.status, 200);
    assert_eq!(server.get(&cookie, "/api/games").status, 403);
    assert_eq!(server.get(&cookie, "/api/me").json()["shut_out"], "web_disabled");
}

#[test]
fn per_system_streaming_download_and_multiplayer_boundaries() {
    let (server, nes_id, snes_id, gba_id) = multi_system_server();

    // Stream-only key restricted to NES + GBA, no downloads, no multiplayer.
    let res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Stream Only NES GBA",
            "role": "user",
            "allow_stream": true,
            "allow_download": false,
            "allow_multiplayer": false,
            "allowed_systems": ["nes", "gba"]
        }),
    );
    assert_eq!(res.status, 201, "{}", res.body);
    let key = res.json()["key"].as_str().expect("key").to_owned();

    // Only NES and GBA games are listed; SNES is hidden and blocked.
    let games = server.get(&key, "/api/games").json();
    let systems: Vec<&str> = games
        .as_array()
        .expect("games")
        .iter()
        .filter_map(|g| g["system"].as_str())
        .collect();
    assert_eq!(systems.len(), 2);
    assert!(systems.contains(&"nes") && systems.contains(&"gba") && !systems.contains(&"snes"));

    // ROM/file reads for allowed systems still succeed when allow_download=false so browser/native
    // play is never broken (allow_download controls local library download UI only). Disallowed
    // systems (SNES) remain forbidden on all endpoints.
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/files")).status, 200);
    assert_eq!(server.get(&key, &format!("/api/games/{snes_id}/rom")).status, 403);
    assert_eq!(server.ask(&key, "POST", &format!("/api/plays/{snes_id}"), &Value::Null).status, 403);
    assert_eq!(server.ask(&key, "POST", &format!("/api/plays/{gba_id}"), &Value::Null).status, 200);

    // Streaming allowed for NES, blocked for SNES; multiplayer rooms blocked.
    let stream_ok = server.ask(&key, "POST", "/api/streams", &json!({ "game_id": nes_id }));
    assert_eq!(stream_ok.status, 201, "{}", stream_ok.body);
    let stream_id = stream_ok.json()["id"].as_str().expect("stream id").to_owned();
    assert_eq!(
        server.ask(&key, "PATCH", &format!("/api/streams/{stream_id}"), &json!({ "multiplayer": true })).status,
        403
    );
    assert_eq!(
        server.ask(&key, "POST", "/api/streams", &json!({ "game_id": snes_id })).status,
        403
    );
    assert_eq!(
        server.ask(&key, "POST", "/api/rooms", &json!({ "game_id": nes_id, "listed": true })).status,
        403
    );

    // No-stream key: capabilities report streaming_available=false and POST /api/streams returns 403.
    let no_stream_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({ "name": "No Stream", "role": "user", "allow_stream": false, "allow_download": true }),
    );
    let no_stream = no_stream_res.json()["key"].as_str().expect("key").to_owned();
    let caps = server.get(&no_stream, "/api/streams/capabilities").json();
    assert_eq!(caps["streaming_available"], false);
    assert_eq!(caps["native_cores"], json!([]));
    assert_eq!(server.ask(&no_stream, "POST", "/api/streams", &json!({ "game_id": nes_id })).status, 403);
    assert_eq!(server.ask(&no_stream, "POST", "/api/rooms", &json!({ "game_id": nes_id })).status, 403);
}

#[test]
fn kids_profile_and_add_to_kids_workflow() {
    let (server, nes_id, snes_id, gba_id) = multi_system_server();

    let kid_prof = server
        .ask(
            &server.root,
            "POST",
            "/api/server/profiles",
            &json!({
                "name": "Kids",
                "role": "kids",
                "allowed_systems": ["nes", "snes"]
            }),
        )
        .json();
    let kid_key = kid_prof["key"].as_str().expect("kid profile key").to_owned();

    // Initially empty kids catalog: kids profile sees 0 games and cannot fetch ROMs.
    let cfg = server.get(&kid_key, "/api/kids/config").json();
    assert_eq!(cfg["kids_mode_enforced"], true);
    assert_eq!(cfg["can_manage"], false);
    assert_eq!(server.get(&kid_key, "/api/games").json(), json!([]));
    assert_eq!(server.get(&kid_key, &format!("/api/games/{nes_id}/rom")).status, 403);

    // Kids profile cannot modify kids catalog by default.
    assert_eq!(server.ask(&kid_key, "POST", "/api/kids/games", &json!({ "game_id": nes_id })).status, 403);

    // Admin adds NES (by game_id) and GBA (by canonical key) to kids list.
    let add1 = server.ask(&server.root, "POST", "/api/kids/games", &json!({ "game_id": nes_id }));
    assert_eq!(add1.status, 201, "{}", add1.body);
    assert_eq!(add1.json()["key"], "nes:super mario bros");

    let add2 = server.ask(&server.root, "POST", "/api/kids/games", &json!({ "key": "gba:minish cap" }));
    assert_eq!(add2.status, 201, "{}", add2.body);

    // Kids profile has allowed_systems=["nes","snes"], so it sees NES (in kids + allowed) but NOT GBA or SNES.
    let kid_games = server.get(&kid_key, "/api/games").json();
    assert_eq!(kid_games.as_array().map(Vec::len), Some(1));
    assert_eq!(kid_games[0]["id"], nes_id);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{snes_id}/rom")).status, 403);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{gba_id}/rom")).status, 403);

    // Kids profile cannot delete saves by default.
    let save = server
        .ask(&kid_key, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("kid-save"))
        .json();
    let save_id = save["id"].as_i64().expect("save id");
    assert_eq!(server.ask(&kid_key, "DELETE", &format!("/api/saves/{save_id}"), &Value::Null).status, 403);

    // Admin removes NES from kids -> immediately disappears for kids profile.
    let del = server.ask(&server.root, "DELETE", "/api/kids/games", &json!({ "game_id": nes_id }));
    assert_eq!(del.status, 200);
    assert_eq!(del.json()["removed"], true);
    assert_eq!(server.get(&kid_key, "/api/games").json(), json!([]));
    assert_eq!(server.get(&kid_key, &format!("/api/games/{nes_id}/rom")).status, 403);

    // Bulk replace adds SNES.
    let rep = server.ask(&server.root, "PUT", "/api/kids/games", &json!({ "keys": ["snes:super metroid"] }));
    assert_eq!(rep.status, 200);
    let after = server.get(&kid_key, "/api/games").json();
    assert_eq!(after.as_array().map(Vec::len), Some(1));
    assert_eq!(after[0]["id"], snes_id);
}

#[test]
fn cli_key_create_list_and_revoke_work_against_data_dir() {
    let (server, nes_id, snes_id, _) = multi_system_server();
    let data_dir = server.home.path().join("data");

    let out = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_DATA_DIR", &data_dir)
        .args([
            "key",
            "create",
            "--name",
            "CLI NES Key",
            "--role",
            "user",
            "--systems",
            "nes",
            "--download",
            "false",
            "--stream",
            "true",
            "--json",
        ])
        .output()
        .expect("cli create");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let created: Value = serde_json::from_slice(&out.stdout).expect("json");
    let key = created["key"].as_str().expect("key").to_owned();
    let key_id = created["info"]["id"].as_str().expect("id").to_owned();
    assert_eq!(created["info"]["role"], "user");
    assert_eq!(created["info"]["permissions"]["allow_download"], false);

    // Key works immediately against the running server and enforces its CLI-configured scope.
    let games = server.get(&key, "/api/games").json();
    assert_eq!(games.as_array().map(Vec::len), Some(1));
    assert_eq!(games[0]["id"], nes_id);
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&key, &format!("/api/games/{snes_id}/rom")).status, 403);

    let list_out = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_DATA_DIR", &data_dir)
        .args(["key", "list", "--json"])
        .output()
        .expect("cli list");
    assert!(list_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_out.stdout).expect("list json");
    assert!(list_json.as_array().expect("arr").iter().any(|k| k["id"] == key_id));

    let rev_out = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_DATA_DIR", &data_dir)
        .args(["key", "revoke", &key_id])
        .output()
        .expect("cli revoke");
    assert!(rev_out.status.success());
    assert_eq!(server.get(&key, "/api/games").status, 401);
}

#[test]
fn saves_and_savestates_enforce_kids_and_game_scope_boundaries() {
    let (server, nes_id, snes_id, _) = multi_system_server();

    // Tag only NES as Kids.
    assert_eq!(
        server.ask(&server.root, "POST", "/api/kids/games", &json!({ "game_id": nes_id })).status,
        201
    );

    // Seed battery + savestate on NES and battery on SNES under the admin profile.
    let nes_bat = server
        .ask(&server.root, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("nb"))
        .json()["id"]
        .as_i64()
        .expect("nes bat id");
    let nes_state = server
        .ask(&server.root, "POST", &format!("/api/games/{nes_id}/saves?kind=state"), &json!("ns"))
        .json()["id"]
        .as_i64()
        .expect("nes state id");
    let snes_bat = server
        .ask(&server.root, "POST", &format!("/api/games/{snes_id}/saves?kind=battery"), &json!("sb"))
        .json()["id"]
        .as_i64()
        .expect("snes bat id");

    // Kids app key on the same profile with allow_save_states=false.
    let kids_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "NES Kids Key",
            "profile_id": "admin",
            "role": "kids",
            "kids": {
                "allow_save_states": false,
                "allow_save_delete": false,
                "allow_settings": false,
                "allow_favorites_edit": false
            }
        }),
    );
    assert_eq!(kids_res.status, 201, "{}", kids_res.body);
    let kids_key = kids_res.json()["key"].as_str().expect("key").to_owned();

    // Savestate reads/writes/uses/pictures are all blocked with 403.
    assert_eq!(
        server.get(&kids_key, &format!("/api/games/{nes_id}/saves/latest?kind=state")).status,
        403
    );
    assert_eq!(server.get(&kids_key, &format!("/api/saves/{nes_state}")).status, 403);
    assert_eq!(
        server.ask(&kids_key, "POST", &format!("/api/saves/{nes_state}/use"), &Value::Null).status,
        403
    );
    assert_eq!(server.get(&kids_key, &format!("/api/saves/{nes_state}/picture")).status, 403);
    assert_eq!(
        server.ask(&kids_key, "PUT", &format!("/api/saves/{nes_state}/picture"), &Value::Null).status,
        403
    );

    // Non-kids SNES game's saves are hidden from /api/saves and blocked by ID.
    assert_eq!(server.get(&kids_key, &format!("/api/saves/{snes_bat}")).status, 403);
    assert_eq!(
        server.ask(&kids_key, "POST", &format!("/api/saves/{snes_bat}/use"), &Value::Null).status,
        403
    );

    // Allowed NES battery save is readable, and savestates are filtered from listings.
    assert_eq!(server.get(&kids_key, &format!("/api/saves/{nes_bat}")).status, 200);
    let nes_saves = server.get(&kids_key, &format!("/api/games/{nes_id}/saves")).json();
    let nes_saves_arr = nes_saves.as_array().expect("nes saves");
    assert_eq!(nes_saves_arr.len(), 1);
    assert_eq!(nes_saves_arr[0]["kind"], "battery");

    let all_saves = server.get(&kids_key, "/api/saves").json();
    let all_arr = all_saves.as_array().expect("all saves");
    assert_eq!(all_arr.len(), 1);
    assert_eq!(all_arr[0]["system"], "nes");
    assert!(all_arr[0]["saves"].as_array().expect("s").iter().all(|s| s["kind"] != "state"));
}

#[test]
fn streams_listing_and_key_patch_role_inference_enforce_boundaries() {
    let (server, nes_id, _, _) = multi_system_server();

    // Launch a public/multiplayer NES stream as admin.
    let started = server.ask(
        &server.root,
        "POST",
        "/api/streams",
        &json!({ "game_id": nes_id, "multiplayer": true }),
    );
    assert_eq!(started.status, 201, "{}", started.body);

    let (other_pid, _, _) = server.person("Other");

    // 1. No-stream key sees empty stream list.
    let no_stream = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "NoStream", "profile_id": other_pid, "role": "user", "allow_stream": false }),
        )
        .json()["key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(server.get(&no_stream, "/api/streams").json(), json!([]));

    // 2. No-multiplayer key does not see another user's multiplayer stream.
    let no_mp = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "NoMP", "profile_id": other_pid, "role": "user", "allow_multiplayer": false }),
        )
        .json()["key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(server.get(&no_mp, "/api/streams").json(), json!([]));

    // 3. System-restricted key (`snes` only) does not see NES stream.
    let snes_only = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "SnesOnly", "profile_id": other_pid, "role": "user", "allowed_systems": ["snes"] }),
        )
        .json()["key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(server.get(&snes_only, "/api/streams").json(), json!([]));

    // 4. Kids key hides NES stream until NES is added to kids catalog.
    let kid_key = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "KidsMP", "profile_id": other_pid, "role": "kids" }),
        )
        .json()["key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(server.get(&kid_key, "/api/streams").json(), json!([]));
    assert_eq!(
        server.ask(&server.root, "POST", "/api/kids/games", &json!({ "game_id": nes_id })).status,
        201
    );
    assert_eq!(server.get(&kid_key, "/api/streams").json().as_array().map(Vec::len), Some(1));

    // 5. PATCH /api/server/keys/{id} infers kids role when omitted and rejects conflicts.
    let user_key_res = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "PatchTarget", "profile_id": other_pid, "role": "user" }),
        )
        .json();
    let patch_id = user_key_res["info"]["id"].as_str().expect("id");

    let to_kids = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "kids": { "allow_save_delete": true } }),
    );
    assert_eq!(to_kids.status, 200, "{}", to_kids.body);
    assert_eq!(to_kids.json()["info"]["role"], "kids");
    assert_eq!(to_kids.json()["info"]["permissions"]["kids"]["allow_save_delete"], true);

    let conflict = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "role": "user", "kids": {} }),
    );
    assert_eq!(conflict.status, 400);
}

#[test]
fn virtual_user_profiles_hierarchical_child_keys_and_policy_narrowing() {
    let (server, nes_id, snes_id, gba_id) = multi_system_server();

    // Admin creates a "Parent" virtual-user profile with can_issue_keys=true, restricted to NES+SNES,
    // downloads disabled, streaming enabled. Creating a profile automatically mints its Level-1
    // primary Profile Key (is_profile_key = true).
    let parent_prof = server.ask(
        &server.root,
        "POST",
        "/api/server/profiles",
        &json!({
            "name": "Parent",
            "role": "user",
            "can_issue_keys": true,
            "allow_download": false,
            "allow_stream": true,
            "allow_multiplayer": true,
            "allowed_systems": ["nes", "snes"]
        }),
    );
    assert_eq!(parent_prof.status, 201, "{}", parent_prof.body);
    let parent_json = parent_prof.json();
    let parent_id = parent_json["id"].as_str().expect("parent id").to_owned();
    assert_eq!(parent_json["role"], "user");
    assert_eq!(parent_json["can_issue_keys"], true);
    assert_eq!(parent_json["key_count"], 1);
    assert_eq!(parent_json["profile"]["id"], parent_id);
    assert_eq!(parent_json["permissions"]["allow_download"], false);
    assert_eq!(parent_json["permissions"]["allowed_systems"], json!(["nes", "snes"]));
    let parent_key = parent_json["key"].as_str().expect("auto profile key").to_owned();
    let parent_key_id = parent_json["key_info"]["id"].as_str().expect("profile key id").to_owned();
    assert!(parent_key.starts_with("efk_"));
    assert_eq!(parent_json["key_info"]["is_profile_key"], true);
    assert_eq!(parent_json["key_info"]["can_issue_keys"], true);
    assert!(parent_json["pairing_string"].as_str().is_some_and(|s| s.contains(&parent_key)));
    assert!(parent_json["browser_url"].as_str().is_some_and(|s| s.contains(&parent_key)));
    assert_eq!(server.get(&parent_key, "/api/me").json()["can_issue_keys"], true);
    assert_eq!(server.get(&parent_key, "/api/server/info").json()["can_issue_keys"], true);

    // Root admin profile uses the server key and refuses regenerate-key with 400.
    assert_eq!(
        server.ask(&server.root, "POST", "/api/server/profiles/admin/regenerate-key", &Value::Null).status,
        400
    );

    // Parent cannot create/edit/delete profiles, regenerate profile keys, or mint keys for another profile.
    assert_eq!(
        server.ask(&parent_key, "POST", "/api/server/profiles", &json!({ "name": "Rogue" })).status,
        403
    );
    assert_eq!(
        server.ask(&parent_key, "POST", &format!("/api/server/profiles/{parent_id}/regenerate-key"), &Value::Null).status,
        403
    );
    assert_eq!(
        server.ask(&parent_key, "POST", "/api/server/keys", &json!({ "name": "AdminSteal", "profile_id": "admin" })).status,
        403
    );
    assert_eq!(
        server.ask(&parent_key, "DELETE", "/api/server/profiles/admin/keys", &Value::Null).status,
        403
    );

    // Level 2: Parent (using its Profile Key) creates a scoped child App Key and attempts to
    // escalate role/download/systems; server strictly intersects with Parent's policy (zero escalation).
    let child_res = server.ask(
        &parent_key,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Living Room Child",
            "role": "admin",
            "allow_download": true,
            "allowed_systems": ["snes", "gba"]
        }),
    );
    assert_eq!(child_res.status, 201, "{}", child_res.body);
    let child_key = child_res.json()["key"].as_str().expect("child key").to_owned();
    let child_id = child_res.json()["info"]["id"].as_str().expect("child id").to_owned();
    assert_eq!(child_res.json()["info"]["is_profile_key"], false);
    assert_eq!(child_res.json()["info"]["role"], "user");
    assert_eq!(child_res.json()["info"]["can_issue_keys"], false);
    assert_eq!(child_res.json()["info"]["permissions"]["allow_download"], false);
    assert_eq!(child_res.json()["info"]["permissions"]["allowed_systems"], json!(["snes"]));

    // Child App Key sees only SNES (intersection of [nes,snes] and [snes,gba]); ROM read for SNES
    // still succeeds for play even with allow_download=false, while NES/GBA and key issuance are 403.
    let child_games = server.get(&child_key, "/api/games").json();
    assert_eq!(child_games.as_array().map(Vec::len), Some(1));
    assert_eq!(child_games[0]["id"], snes_id);
    assert_eq!(server.get(&child_key, &format!("/api/games/{nes_id}/rom")).status, 403);
    assert_eq!(server.get(&child_key, &format!("/api/games/{gba_id}/rom")).status, 403);
    assert_eq!(server.get(&child_key, &format!("/api/games/{snes_id}/rom")).status, 200);
    assert_eq!(
        server.ask(&child_key, "POST", "/api/server/keys", &json!({ "name": "Nested" })).status,
        403
    );

    // Parent lists ONLY its own Level-2 App Keys (1 key: Living Room Child), never its primary
    // Profile Key or admin's keys, and cannot patch or revoke its own primary Profile Key.
    let parent_keys = server.get(&parent_key, "/api/server/keys").json();
    assert_eq!(parent_keys.as_array().map(Vec::len), Some(1));
    assert_eq!(parent_keys[0]["id"], child_id);
    assert_eq!(parent_keys[0]["is_profile_key"], false);
    assert_eq!(
        server.ask(&parent_key, "PATCH", &format!("/api/server/keys/{parent_key_id}"), &json!({ "name": "Hijack" })).status,
        403
    );
    assert_eq!(
        server.ask(&parent_key, "DELETE", &format!("/api/server/keys/{parent_key_id}"), &Value::Null).status,
        403
    );

    // Admin sees BOTH the primary Profile Key (is_profile_key=true) and the child App Key (false).
    let admin_keys = server.get(&server.root, "/api/server/keys").json();
    let admin_arr = admin_keys.as_array().expect("admin keys array");
    assert!(admin_arr.iter().any(|k| k["id"] == parent_key_id && k["is_profile_key"] == true));
    assert!(admin_arr.iter().any(|k| k["id"] == child_id && k["is_profile_key"] == false));

    // Parent can manage its Level-2 App Keys via a browser cookie session too.
    let parent_cookie = server.sign_in(&parent_key);
    assert_eq!(server.get(&parent_cookie, "/api/me").json()["can_issue_keys"], true);
    let patched_child = server.ask(
        &parent_cookie,
        "PATCH",
        &format!("/api/server/keys/{child_id}"),
        &json!({ "name": "Renamed Child", "allow_download": true }),
    );
    assert_eq!(patched_child.status, 200, "{}", patched_child.body);
    assert_eq!(patched_child.json()["info"]["name"], "Renamed Child");
    assert_eq!(patched_child.json()["info"]["permissions"]["allow_download"], false);

    // Admin regenerates Parent's primary Profile Key: old Profile Key is revoked (401),
    // Level-2 child App Key stays active (200), and new Profile Key works immediately.
    let regen = server.ask(
        &server.root,
        "POST",
        &format!("/api/server/profiles/{parent_id}/regenerate-key"),
        &Value::Null,
    );
    assert_eq!(regen.status, 200, "{}", regen.body);
    let parent_key_2 = regen.json()["key"].as_str().expect("regenerated key").to_owned();
    assert_ne!(parent_key_2, parent_key);
    assert_eq!(regen.json()["key_info"]["is_profile_key"], true);
    assert_eq!(regen.json()["profile"]["key_count"], 2);
    assert_eq!(server.get(&parent_key, "/api/games").status, 401);
    assert_eq!(server.get(&parent_key_2, "/api/games").status, 200);
    assert_eq!(server.get(&child_key, "/api/games").status, 200);

    // Admin narrows Parent profile: removes SNES (now NES-only) and turns off can_issue_keys.
    // Both the primary Profile Key AND every child App Key IMMEDIATELY reflect the narrowed policy!
    let narrow = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/profiles/{parent_id}"),
        &json!({ "allowed_systems": ["nes"], "can_issue_keys": false }),
    );
    assert_eq!(narrow.status, 200, "{}", narrow.body);
    assert_eq!(narrow.json()["profile"]["can_issue_keys"], false);
    assert_eq!(narrow.json()["profile"]["key_count"], 2);
    // Child key had ["snes"], parent now has ["nes"] -> intersection is [] (0 games)!
    assert_eq!(server.get(&child_key, "/api/games").json(), json!([]));
    // Parent key can no longer issue or revoke keys!
    assert_eq!(
        server.ask(&parent_key_2, "POST", "/api/server/keys", &json!({ "name": "Denied" })).status,
        403
    );

    // Admin revokes the entire key chain under Parent profile (primary Profile Key + child App Key).
    let revoke_all = server.ask(
        &server.root,
        "DELETE",
        &format!("/api/server/profiles/{parent_id}/keys"),
        &Value::Null,
    );
    assert_eq!(revoke_all.status, 200, "{}", revoke_all.body);
    assert_eq!(revoke_all.json()["revoked"], 2);
    assert_eq!(server.get(&parent_key_2, "/api/games").status, 401);
    assert_eq!(server.get(&child_key, "/api/games").status, 401);
}

#[test]
fn kids_capabilities_enforce_coop_savestates_settings_and_downloads() {
    let (server, nes_id, _, _) = multi_system_server();
    assert_eq!(
        server.ask(&server.root, "POST", "/api/kids/games", &json!({ "game_id": nes_id })).status,
        201
    );

    // Create a locked-down Kids virtual-user profile: no co-op/multiplayer, no savestates,
    // no settings edits, no save deletes, streaming allowed, downloads allowed.
    let kids_prof = server.ask(
        &server.root,
        "POST",
        "/api/server/profiles",
        &json!({
            "name": "Young Kid",
            "role": "kids",
            "allow_multiplayer": false,
            "allow_stream": true,
            "allow_download": true,
            "kids": {
                "allow_save_states": false,
                "allow_save_delete": false,
                "allow_settings": false,
                "allow_favorites_edit": false
            }
        }),
    );
    assert_eq!(kids_prof.status, 201, "{}", kids_prof.body);
    let kids_pid = kids_prof.json()["id"].as_str().expect("kids pid").to_owned();
    let kids_key = server
        .ask(&server.root, "POST", "/api/server/keys", &json!({ "name": "Tablet", "profile_id": kids_pid }))
        .json()["key"]
        .as_str()
        .expect("kids key")
        .to_owned();

    // Settings, hotkeys, files writes blocked; savestates blocked; battery saves allowed.
    assert_eq!(server.ask(&kids_key, "PUT", "/api/settings", &json!({ "text": "x" })).status, 403);
    assert_eq!(server.ask(&kids_key, "PUT", "/api/hotkeys", &json!({ "text": "x" })).status, 403);
    assert_eq!(server.ask(&kids_key, "PUT", "/api/files", &json!({ "a": "b" })).status, 403);
    assert_eq!(
        server.ask(&kids_key, "POST", &format!("/api/games/{nes_id}/saves?kind=state"), &json!("s")).status,
        403
    );
    assert_eq!(
        server.get(&kids_key, &format!("/api/games/{nes_id}/saves/latest?kind=state")).status,
        403
    );

    // Co-op rooms (listed/open) blocked, while solo streaming room works with invite links disabled.
    assert_eq!(
        server.ask(&kids_key, "POST", "/api/rooms", &json!({ "game_id": nes_id, "listed": true })).status,
        403
    );
    assert_eq!(
        server.ask(&kids_key, "POST", "/api/rooms", &json!({ "game_id": nes_id, "open": true })).status,
        403
    );
    let solo = server.ask(&kids_key, "POST", "/api/rooms", &json!({ "game_id": nes_id }));
    assert_eq!(solo.status, 201, "{}", solo.body);
    assert_eq!(solo.json()["links"]["disabled"], true);

    // Admin enables savestates, settings, and co-op on the Kids profile -> immediately allowed!
    let relaxed = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/profiles/{kids_pid}"),
        &json!({
            "allow_multiplayer": true,
            "kids": {
                "allow_save_states": true,
                "allow_save_delete": false,
                "allow_settings": true,
                "allow_favorites_edit": false
            }
        }),
    );
    assert_eq!(relaxed.status, 200, "{}", relaxed.body);
    assert_eq!(server.ask(&kids_key, "PUT", "/api/settings", &json!({ "text": "ok" })).status, 200);
    assert_eq!(
        server.ask(&kids_key, "POST", &format!("/api/games/{nes_id}/saves?kind=state"), &json!("s")).status,
        201
    );
    let coop = server.ask(&kids_key, "POST", "/api/rooms", &json!({ "game_id": nes_id, "listed": true }));
    assert_eq!(coop.status, 201, "{}", coop.body);
}

#[test]
fn server_rescan_reports_total_added_and_removed_counts() {
    let (server, _, _, _) = multi_system_server();

    let first = server.ask(&server.root, "POST", "/api/server/rescan", &Value::Null);
    assert_eq!(first.status, 200, "{}", first.body);
    let f = first.json();
    assert_eq!(f["ok"], true);
    assert_eq!(f["total"], 3);
    assert_eq!(f["games"], 3);
    assert_eq!(f["added"], 0);
    assert_eq!(f["removed"], 0);
    assert_eq!(f["message"], "Rescan complete: 3 games (no changes)");

    // Add a fourth ROM and rescan via /api/server/rescan.
    let extra = server.home.path().join("library/nes/Mega Man 2.nes");
    let rom: Vec<u8> = b"NES\x1a".iter().copied().chain((0..2048u32).map(|n| (n * 3) as u8)).collect();
    std::fs::write(&extra, rom).expect("write extra rom");
    let added = server.ask(&server.root, "POST", "/api/server/rescan", &Value::Null);
    assert_eq!(added.status, 200, "{}", added.body);
    let a = added.json();
    assert_eq!(a["total"], 4);
    assert_eq!(a["added"], 1);
    assert_eq!(a["removed"], 0);
    assert_eq!(a["message"], "Rescan complete: 4 games (1 added, 0 removed)");

    // Remove the ROM and rescan via /api/library/rescan alias.
    std::fs::remove_file(&extra).expect("remove extra rom");
    let removed = server.ask(&server.root, "POST", "/api/library/rescan", &Value::Null);
    assert_eq!(removed.status, 200, "{}", removed.body);
    let r = removed.json();
    assert_eq!(r["total"], 3);
    assert_eq!(r["added"], 0);
    assert_eq!(r["removed"], 1);
    assert_eq!(r["message"], "Rescan complete: 3 games (0 added, 1 removed)");
}

#[test]
fn docs_proxy_enforces_allowlist_sanitization_cache_and_stale_fallback() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock docs upstream");
    let addr = listener.local_addr().expect("mock addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let offline = Arc::new(AtomicBool::new(false));
    let version = Arc::new(AtomicUsize::new(1));
    let hits = Arc::new(AtomicUsize::new(0));

    let stop_bg = Arc::clone(&stop);
    let offline_bg = Arc::clone(&offline);
    let version_bg = Arc::clone(&version);
    let hits_bg = Arc::clone(&hits);
    let mock_thread = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    hits_bg.fetch_add(1, Ordering::Relaxed);
                    let (status, body) = if offline_bg.load(Ordering::Relaxed) {
                        ("503 Service Unavailable", "upstream unavailable".to_owned())
                    } else if path == "/emuserver/main/docs/SUMMARY.md" {
                        let v = version_bg.load(Ordering::Relaxed);
                        ("200 OK", format!("# emuserver docs v{v}\n"))
                    } else if path == "/frontend/main/docs/overview.md" {
                        ("200 OK", "# Frontend Overview\n".to_owned())
                    } else {
                        ("404 Not Found", "missing".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/markdown; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let base_url = format!("http://{addr}");
    let home = tempfile::tempdir().expect("tempdir");
    let server = Server::start_in_dir(home, &[("EMUSERVER_DOCS_BASE_URL", base_url)]);

    // Unauthenticated request is rejected.
    assert_eq!(server.get("", "/api/docs/emuserver/SUMMARY.md").status, 401);
    // Disallowed repo is rejected with 404.
    assert_eq!(server.get(&server.root, "/api/docs/not-an-emuforge-repo/SUMMARY.md").status, 404);
    // Non-markdown and traversal paths are rejected with 400.
    assert_eq!(server.get(&server.root, "/api/docs/emuserver/README.txt").status, 400);
    assert_eq!(server.get(&server.root, "/api/docs/emuserver/sub/../secret.md").status, 400);

    // First fetch hits upstream (miss) and caches on disk.
    let first = server.get(&server.root, "/api/docs/emuserver/SUMMARY.md");
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body, "# emuserver docs v1\n");
    assert_eq!(first.headers.get("x-docs-cache").map(String::as_str), Some("miss"));
    let hits_after_first = hits.load(Ordering::Relaxed);
    assert_eq!(hits_after_first, 1);

    // Bump upstream version: second fetch without refresh serves from 24h disk cache (hit).
    version.store(2, Ordering::Relaxed);
    let cached = server.get(&server.root, "/api/docs/emuserver/SUMMARY.md");
    assert_eq!(cached.status, 200, "{}", cached.body);
    assert_eq!(cached.body, "# emuserver docs v1\n");
    assert_eq!(cached.headers.get("x-docs-cache").map(String::as_str), Some("hit"));
    assert_eq!(hits.load(Ordering::Relaxed), hits_after_first);

    // ?refresh=1 bypasses cache freshness and fetches v2 (miss).
    let refreshed = server.get(&server.root, "/api/docs/emuserver/SUMMARY.md?refresh=1");
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    assert_eq!(refreshed.body, "# emuserver docs v2\n");
    assert_eq!(refreshed.headers.get("x-docs-cache").map(String::as_str), Some("miss"));

    // Upstream 404 returns 404.
    assert_eq!(server.get(&server.root, "/api/docs/emuserver/missing.md").status, 404);

    // Upstream failure falls back to stale cache when available, or 502 when uncached.
    offline.store(true, Ordering::Relaxed);
    let stale = server.get(&server.root, "/api/docs/emuserver/SUMMARY.md?refresh=1");
    assert_eq!(stale.status, 200, "{}", stale.body);
    assert_eq!(stale.body, "# emuserver docs v2\n");
    assert_eq!(stale.headers.get("x-docs-cache").map(String::as_str), Some("stale"));

    let uncached_fail = server.get(&server.root, "/api/docs/frontend/overview.md");
    assert_eq!(uncached_fail.status, 502, "{}", uncached_fail.body);

    stop.store(true, Ordering::Relaxed);
    let _ = mock_thread.join();
}

#[test]
fn allow_save_sync_false_blocks_all_server_save_and_state_ops_and_child_escalation() {
    let (server, nes_id, _, _) = multi_system_server();

    // Seed a save on admin first to verify save IDs cannot be touched by a save-sync-disabled user.
    let seeded_save_id = server
        .ask(&server.root, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("seed"))
        .json()["id"]
        .as_i64()
        .expect("seeded save id");

    // Admin creates a profile with allow_save_sync=false, allow_download=false, can_issue_keys=true.
    let prof = server.ask(
        &server.root,
        "POST",
        "/api/server/profiles",
        &json!({
            "name": "Untrusted Guest",
            "role": "user",
            "can_issue_keys": true,
            "allow_download": false,
            "allow_save_sync": false,
            "allow_stream": true
        }),
    );
    assert_eq!(prof.status, 201, "{}", prof.body);
    let pj = prof.json();
    assert_eq!(pj["permissions"]["allow_save_sync"], false);
    assert_eq!(pj["permissions"]["allow_download"], false);
    let prof_key = pj["key"].as_str().expect("profile key").to_owned();

    // Child app key trying to re-enable allow_save_sync stays false (zero escalation).
    let child = server.ask(
        &prof_key,
        "POST",
        "/api/server/keys",
        &json!({ "name": "Guest Device", "allow_save_sync": true }),
    );
    assert_eq!(child.status, 201, "{}", child.body);
    assert_eq!(child.json()["info"]["permissions"]["allow_save_sync"], false);
    let child_key = child.json()["key"].as_str().expect("child key").to_owned();

    // ROM reads still succeed for playing even when both allow_download and allow_save_sync are false.
    assert_eq!(server.get(&child_key, &format!("/api/games/{nes_id}/rom")).status, 200);

    // Save read endpoints return empty lists / 404.
    assert_eq!(server.get(&child_key, "/api/saves").json(), json!([]));
    assert_eq!(server.get(&child_key, &format!("/api/games/{nes_id}/saves")).json(), json!([]));
    assert_eq!(server.get(&child_key, &format!("/api/games/{nes_id}/saves/latest?kind=battery")).status, 404);
    assert_eq!(server.get(&child_key, &format!("/api/saves/{seeded_save_id}")).status, 404);
    assert_eq!(server.get(&child_key, &format!("/api/saves/{seeded_save_id}/picture")).status, 404);

    // All save write / mutation / delete endpoints return 403.
    let up = server.ask(&child_key, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("bad"));
    assert_eq!(up.status, 403, "{}", up.body);
    assert_eq!(up.json()["error"], "Save sync disabled for this account");
    assert_eq!(server.ask(&child_key, "POST", &format!("/api/saves/{seeded_save_id}/use"), &Value::Null).status, 403);
    assert_eq!(server.ask(&child_key, "PUT", &format!("/api/saves/{seeded_save_id}/picture"), &json!("pic")).status, 403);
    assert_eq!(server.ask(&child_key, "DELETE", &format!("/api/saves/{seeded_save_id}"), &Value::Null).status, 403);

    // Stream & room server-side save/state endpoints are also blocked with 403.
    let stream_res = server.ask(&child_key, "POST", "/api/streams", &json!({ "game_id": nes_id }));
    assert_eq!(stream_res.status, 201, "{}", stream_res.body);
    let stream_id = stream_res.json()["id"].as_str().expect("stream id").to_owned();
    assert_eq!(server.ask(&child_key, "POST", &format!("/api/streams/{stream_id}/save"), &Value::Null).status, 403);
    assert_eq!(server.ask(&child_key, "POST", &format!("/api/streams/{stream_id}/state/save"), &json!({ "slot": 1 })).status, 403);
    assert_eq!(server.ask(&child_key, "POST", &format!("/api/streams/{stream_id}/state/load"), &json!({ "save_id": seeded_save_id })).status, 403);

    let room_res = server.ask(&child_key, "POST", "/api/rooms", &json!({ "game_id": nes_id }));
    assert_eq!(room_res.status, 201, "{}", room_res.body);
    let room_id = room_res.json()["room"].as_str().expect("room id").to_owned();
    assert_eq!(server.get(&child_key, &format!("/api/rooms/{room_id}/state")).status, 403);
    assert_eq!(server.ask(&child_key, "PUT", &format!("/api/rooms/{room_id}/state"), &json!("crafted")).status, 403);
}

#[test]
fn web_only_non_streaming_key_hides_systems_without_wasm_cores() {
    let (server, _, _, _) = multi_system_server();

    // Without any installed WASM cores, a strictly web-only non-streaming key sees 0 games
    // (defense in depth against advertising unplayable native-only systems).
    let web_only_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Web No Stream",
            "client": "web",
            "allow_web": true,
            "allow_app": false,
            "allow_stream": false
        }),
    );
    assert_eq!(web_only_res.status, 201, "{}", web_only_res.body);
    let web_key = web_only_res.json()["key"].as_str().expect("web key").to_owned();
    let web_cookie = server.sign_in(&web_key);
    assert_eq!(server.get(&web_cookie, "/api/games").json(), json!([]));
    assert_eq!(server.get(&web_cookie, "/api/server/info").json()["games"], 0);

    // Native app key (even without streaming) still sees all 3 games because native apps can run
    // local native cores.
    let app_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Native App No Stream",
            "client": "app",
            "allow_web": false,
            "allow_app": true,
            "allow_stream": false
        }),
    );
    let app_key = app_res.json()["key"].as_str().expect("app key").to_owned();
    assert_eq!(server.get(&app_key, "/api/games").json().as_array().map(Vec::len), Some(3));
}
