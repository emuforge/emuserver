//! End-to-end integration tests for Lane 1 access control:
//! fine-grained key permissions (`admin`, `user`, `kids`, `kiosk`), web/app channel enforcement,
//! per-system restrictions, download/streaming/multiplayer capabilities, kiosk tiers,
//! passkey-protected kids mode & "Add to kids" workflow, and CLI key issuance.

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
    assert_eq!(server.get(&key, &format!("/api/games/{snes_id}/rom")).status, 403);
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

    // Downloads are disabled even for allowed systems; SNES is forbidden on all endpoints.
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/rom")).status, 403);
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/files")).status, 403);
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
fn kiosk_mode_tiers_and_lockdown_enforcement() {
    let (server, nes_id, snes_id, gba_id) = multi_system_server();

    // 1. single_game tier: only the first pinned game is visible/launchable.
    let single_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Arcade Cabinet",
            "role": "kiosk",
            "kiosk": {
                "tier": "single_game",
                "allowed_games": ["nes:super mario bros", snes_id],
                "allow_save_states": false,
                "allow_settings": false,
                "auto_launch": true
            }
        }),
    );
    assert_eq!(single_res.status, 201, "{}", single_res.body);
    let single = single_res.json()["key"].as_str().expect("key").to_owned();
    let listed = server.get(&single, "/api/games").json();
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!(listed[0]["id"], nes_id);
    assert_eq!(server.get(&single, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&single, &format!("/api/games/{snes_id}/rom")).status, 403);

    // Kiosk lockdown: settings/hotkeys/files mutations and savestates are blocked.
    assert_eq!(server.ask(&single, "PUT", "/api/settings", &json!({ "text": "x" })).status, 403);
    assert_eq!(server.ask(&single, "PUT", "/api/hotkeys", &json!({ "text": "x" })).status, 403);
    assert_eq!(server.ask(&single, "PUT", "/api/files", &json!({ "a": "b" })).status, 403);
    assert_eq!(
        server.ask(&single, "POST", &format!("/api/games/{nes_id}/saves?kind=state"), &json!("st")).status,
        403
    );
    // Battery save upload works, but deleting saves is forbidden in kiosk mode.
    let bat = server.ask(&single, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("bat"));
    assert_eq!(bat.status, 201, "{}", bat.body);
    let save_id = bat.json()["id"].as_i64().expect("save id");
    assert_eq!(server.ask(&single, "DELETE", &format!("/api/saves/{save_id}"), &Value::Null).status, 403);

    // 2. curated tier: both listed games (canonical key + file ID) are allowed; unlisted GBA blocked.
    let curated_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Living Room Curated",
            "role": "kiosk",
            "kiosk": {
                "tier": "curated",
                "allowed_games": ["nes:super mario bros", snes_id],
                "allow_save_states": true,
                "allow_settings": true,
                "auto_launch": false
            }
        }),
    );
    assert_eq!(curated_res.status, 201);
    let curated = curated_res.json()["key"].as_str().expect("key").to_owned();
    assert_eq!(server.get(&curated, "/api/games").json().as_array().map(Vec::len), Some(2));
    assert_eq!(server.get(&curated, &format!("/api/games/{gba_id}/rom")).status, 403);
    assert_eq!(server.ask(&curated, "PUT", "/api/settings", &json!({ "text": "ok" })).status, 200);
    assert_eq!(
        server.ask(&curated, "POST", &format!("/api/games/{nes_id}/saves?kind=state"), &json!("st")).status,
        201
    );

    // 3. systems tier: all games in allowed_systems.
    let systems_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "GBA Kiosk",
            "role": "kiosk",
            "kiosk_tier": "systems",
            "allowed_systems": ["gba"]
        }),
    );
    assert_eq!(systems_res.status, 201);
    let sys_kiosk = systems_res.json()["key"].as_str().expect("key").to_owned();
    let sys_games = server.get(&sys_kiosk, "/api/games").json();
    assert_eq!(sys_games.as_array().map(Vec::len), Some(1));
    assert_eq!(sys_games[0]["id"], gba_id);

    // 4. full tier: all 3 games visible, still locked down.
    let full_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({ "name": "Full Kiosk", "role": "kiosk", "kiosk_tier": "full" }),
    );
    assert_eq!(full_res.status, 201);
    let full_kiosk = full_res.json()["key"].as_str().expect("key").to_owned();
    assert_eq!(server.get(&full_kiosk, "/api/games").json().as_array().map(Vec::len), Some(3));
    assert_eq!(server.ask(&full_kiosk, "PUT", "/api/settings", &json!({ "text": "no" })).status, 403);
}

#[test]
fn kids_mode_passkey_and_add_to_kids_workflow() {
    let (server, nes_id, snes_id, gba_id) = multi_system_server();

    let kid_prof = server
        .ask(&server.root, "POST", "/api/server/profiles", &json!({ "name": "Kids" }))
        .json();
    let kid_pid = kid_prof["id"].as_str().expect("kid profile");
    let kid_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "Kids Tablet",
            "profile_id": kid_pid,
            "role": "kids",
            "allowed_systems": ["nes", "snes"]
        }),
    );
    assert_eq!(kid_res.status, 201, "{}", kid_res.body);
    let kid_key = kid_res.json()["key"].as_str().expect("kid key").to_owned();

    // Initially empty kids catalog: kids key sees 0 games and cannot fetch ROMs.
    let cfg = server.get(&kid_key, "/api/kids/config").json();
    assert_eq!(cfg["passkey_configured"], false);
    assert_eq!(cfg["kids_mode_enforced"], true);
    assert_eq!(cfg["can_manage"], false);
    assert_eq!(server.get(&kid_key, "/api/games").json(), json!([]));
    assert_eq!(server.get(&kid_key, &format!("/api/games/{nes_id}/rom")).status, 403);

    // Kids key cannot modify passkey or kids catalog.
    assert_eq!(server.ask(&kid_key, "PUT", "/api/kids/passkey", &json!({ "passkey": "1234" })).status, 403);
    assert_eq!(server.ask(&kid_key, "POST", "/api/kids/games", &json!({ "game_id": nes_id })).status, 403);

    // Admin adds NES (by game_id) and GBA (by canonical key) to kids list.
    let add1 = server.ask(&server.root, "POST", "/api/kids/games", &json!({ "game_id": nes_id }));
    assert_eq!(add1.status, 201, "{}", add1.body);
    assert_eq!(add1.json()["key"], "nes:super mario bros");

    let add2 = server.ask(&server.root, "POST", "/api/kids/games", &json!({ "key": "gba:minish cap" }));
    assert_eq!(add2.status, 201, "{}", add2.body);

    // Kids key has allowed_systems=["nes","snes"], so it sees NES (in kids + allowed) but NOT GBA or SNES.
    let kid_games = server.get(&kid_key, "/api/games").json();
    assert_eq!(kid_games.as_array().map(Vec::len), Some(1));
    assert_eq!(kid_games[0]["id"], nes_id);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{nes_id}/rom")).status, 200);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{snes_id}/rom")).status, 403);
    assert_eq!(server.get(&kid_key, &format!("/api/games/{gba_id}/rom")).status, 403);

    // Kids key cannot delete saves by default.
    let save = server
        .ask(&kid_key, "POST", &format!("/api/games/{nes_id}/saves?kind=battery"), &json!("kid-save"))
        .json();
    let save_id = save["id"].as_i64().expect("save id");
    assert_eq!(server.ask(&kid_key, "DELETE", &format!("/api/saves/{save_id}"), &Value::Null).status, 403);

    // Admin sets passkey and verifies correct/incorrect passkey checks.
    let set_pk = server.ask(&server.root, "PUT", "/api/kids/passkey", &json!({ "passkey": "2580" }));
    assert_eq!(set_pk.status, 200);
    assert_eq!(set_pk.json()["passkey_configured"], true);
    assert_eq!(server.get(&kid_key, "/api/me").json()["permissions"]["kids"]["passkey_configured"], true);
    assert_eq!(server.get(&server.root, "/api/server/info").json()["kids_passkey_configured"], true);

    let wrong = server.ask(&kid_key, "POST", "/api/kids/passkey/verify", &json!({ "passkey": "9999" }));
    assert_eq!(wrong.status, 403);
    assert_eq!(wrong.json()["valid"], false);

    let right = server.ask(&kid_key, "POST", "/api/kids/passkey/verify", &json!({ "passkey": "2580" }));
    assert_eq!(right.status, 200);
    assert_eq!(right.json()["valid"], true);

    // Admin removes NES from kids -> immediately disappears for kids key.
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
            "CLI Kiosk",
            "--role",
            "kiosk",
            "--kiosk-tier",
            "systems",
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
    assert_eq!(created["info"]["role"], "kiosk");
    assert_eq!(created["info"]["permissions"]["allow_download"], false);

    // Key works immediately against the running server and enforces its CLI-configured scope.
    let games = server.get(&key, "/api/games").json();
    assert_eq!(games.as_array().map(Vec::len), Some(1));
    assert_eq!(games[0]["id"], nes_id);
    assert_eq!(server.get(&key, &format!("/api/games/{nes_id}/rom")).status, 403);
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
fn saves_and_savestates_enforce_kiosk_and_game_scope_boundaries() {
    let (server, nes_id, snes_id, _) = multi_system_server();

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

    // Kiosk single_game key on the same profile with allow_save_states=false.
    let kiosk_res = server.ask(
        &server.root,
        "POST",
        "/api/server/keys",
        &json!({
            "name": "NES Cabinet",
            "profile_id": "admin",
            "role": "kiosk",
            "kiosk": {
                "tier": "single_game",
                "allowed_games": ["nes:super mario bros"],
                "allow_save_states": false,
                "allow_settings": false,
                "auto_launch": true
            }
        }),
    );
    assert_eq!(kiosk_res.status, 201, "{}", kiosk_res.body);
    let kiosk = kiosk_res.json()["key"].as_str().expect("key").to_owned();

    // Savestate reads/writes/uses/pictures are all blocked with 403.
    assert_eq!(
        server.get(&kiosk, &format!("/api/games/{nes_id}/saves/latest?kind=state")).status,
        403
    );
    assert_eq!(server.get(&kiosk, &format!("/api/saves/{nes_state}")).status, 403);
    assert_eq!(
        server.ask(&kiosk, "POST", &format!("/api/saves/{nes_state}/use"), &Value::Null).status,
        403
    );
    assert_eq!(server.get(&kiosk, &format!("/api/saves/{nes_state}/picture")).status, 403);
    assert_eq!(
        server.ask(&kiosk, "PUT", &format!("/api/saves/{nes_state}/picture"), &Value::Null).status,
        403
    );

    // Disallowed SNES game's saves are hidden from /api/saves and blocked by ID.
    assert_eq!(server.get(&kiosk, &format!("/api/saves/{snes_bat}")).status, 403);
    assert_eq!(
        server.ask(&kiosk, "POST", &format!("/api/saves/{snes_bat}/use"), &Value::Null).status,
        403
    );

    // Allowed NES battery save is readable, and savestates are filtered from listings.
    assert_eq!(server.get(&kiosk, &format!("/api/saves/{nes_bat}")).status, 200);
    let nes_saves = server.get(&kiosk, &format!("/api/games/{nes_id}/saves")).json();
    let nes_saves_arr = nes_saves.as_array().expect("nes saves");
    assert_eq!(nes_saves_arr.len(), 1);
    assert_eq!(nes_saves_arr[0]["kind"], "battery");

    let all_saves = server.get(&kiosk, "/api/saves").json();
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

    // 5. PATCH /api/server/keys/{id} infers kiosk/kids role when omitted and rejects conflicts.
    let user_key_res = server
        .ask(
            &server.root,
            "POST",
            "/api/server/keys",
            &json!({ "name": "PatchTarget", "profile_id": other_pid, "role": "user" }),
        )
        .json();
    let patch_id = user_key_res["info"]["id"].as_str().expect("id");

    let to_kiosk = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "kiosk_tier": "single_game", "allowed_games": ["nes:super mario bros"] }),
    );
    assert_eq!(to_kiosk.status, 200, "{}", to_kiosk.body);
    assert_eq!(to_kiosk.json()["info"]["role"], "kiosk");
    assert_eq!(to_kiosk.json()["info"]["permissions"]["kiosk"]["tier"], "single_game");
    assert_eq!(
        to_kiosk.json()["info"]["permissions"]["kiosk"]["allowed_games"],
        json!(["nes:super mario bros"])
    );

    let to_kids = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "kids": { "allow_save_delete": true } }),
    );
    assert_eq!(to_kids.status, 200, "{}", to_kids.body);
    assert_eq!(to_kids.json()["info"]["role"], "kids");
    assert_eq!(to_kids.json()["info"]["permissions"]["kids"]["allow_save_delete"], true);

    let conflict1 = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "role": "user", "kiosk_tier": "curated" }),
    );
    assert_eq!(conflict1.status, 400);

    let conflict2 = server.ask(
        &server.root,
        "PATCH",
        &format!("/api/server/keys/{patch_id}"),
        &json!({ "kiosk_tier": "curated", "kids": {} }),
    );
    assert_eq!(conflict2.status, 400);
}
