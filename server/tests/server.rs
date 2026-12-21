//! The server's HTTP interface, against the real program with a library of made-up games.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use forge_app::shell::{Button, View};
use forge_app::standalone::Waker;
use forge_app::ui_inspect::UiRecorder;
use frontend::front::Front;
use frontend::home::Home;
use frontend::library::Library;
use frontend::meta::Meta;
use frontend::meta::link::{Ask, GameRef, Tell};
use frontend::server_client::{NewSave, ServerClient};
use forge_app::slots::Slots;
use frontend::server_saves::GameSaves;
use frontend::server_sync;
use frontend::settings::Settings;
use serde_json::{Value, json};

struct Server {
    home: tempfile::TempDir,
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

fn game(file: &Path, what: u8, size: usize) {
    std::fs::create_dir_all(file.parent().expect("a folder")).expect("a folder");
    let mut bytes = b"NES\x1a".to_vec();
    bytes.extend((0..size).map(|at| (at as u8).wrapping_mul(31) ^ what));
    std::fs::write(file, bytes).expect("a game");
}

impl Server {
    fn start() -> Self {
        let home = tempfile::tempdir().expect("a folder");
        let at = |name: &str| home.path().join(name);
        for folder in ["library/nes", "web", "cores", "data"] {
            std::fs::create_dir_all(at(folder)).expect("a folder");
        }
        game(&at("library/nes/One (USA).nes"), 1, 600_000);
        game(&at("library/nes/Copy of one.nes"), 1, 600_000);
        game(&at("library/nes/Two.nes"), 2, 4096);
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a port")
            .port();
        let child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
            .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
            .env("EMUSERVER_CORE_DOWNLOADS", "off")
            .env("EMUSERVER_DATA_DIR", at("data"))
            .env("EMUSERVER_ROMS_DIR", at("library"))
            .env("EMUSERVER_CORES_DIR", at("cores"))
            .env("EMUSERVER_WEB_DIR", at("web"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the server");
        let mut server = Self { home, child, url: format!("http://127.0.0.1:{port}"), root: String::new() };
        server.wait(|s| ureq::get(format!("{}/api/me", s.url)).call().is_ok());
        server.root = std::fs::read_to_string(server.home.path().join("data/root_key"))
            .expect("the root key")
            .trim()
            .into();
        server.wait(|s| {
            let games = s.get(&s.root, "/api/games");
            let games = games.1.as_array().cloned().unwrap_or_default();
            games.len() == 3 && games.iter().all(|g| !g["game"].is_null())
        });
        server
    }

    fn wait(&self, mut done: impl FnMut(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !done(self) {
            assert!(Instant::now() < end, "the server did not get there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn send(&self, key: &str, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
        let agent: ureq::Agent =
            ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.url))
            .header(if key.contains('=') { "Cookie" } else { "Authorization" }, if key.contains('=') {
                key.to_owned()
            } else {
                format!("Bearer {key}")
            })
            .header("Content-Type", "application/json")
            .body(body.to_vec())
            .expect("a request");
        let mut answer = agent.run(request).expect("an answer");
        let status = answer.status().as_u16();
        let text = answer.body_mut().read_to_vec().expect("a body");
        (status, serde_json::from_slice(&text).unwrap_or(Value::Null))
    }

    fn get(&self, key: &str, path: &str) -> (u16, Value) {
        self.send(key, "GET", path, b"")
    }

    fn post(&self, key: &str, path: &str, body: &Value) -> (u16, Value) {
        self.send(key, "POST", path, body.to_string().as_bytes())
    }

    /// A player, and a key of theirs.
    fn player(&self, name: &str) -> (String, String, String) {
        let (_, made) = self.post(&self.root, "/api/server/profiles", &json!({ "name": name }));
        let profile = made["id"].as_str().expect("an id").to_owned();
        let body = json!({ "name": "phone", "profile_id": profile });
        let (_, made) = self.post(&self.root, "/api/server/keys", &body);
        let key = made["key"].as_str().expect("a key").to_owned();
        (profile, key, made["info"]["id"].as_str().expect("an id").to_owned())
    }

    fn games(&self, key: &str) -> Vec<Value> {
        self.get(key, "/api/games").1.as_array().expect("games").clone()
    }

    fn file(&self, name: &str) -> Value {
        self.games(&self.root).into_iter().find(|g| g["file"] == name).expect("a game")
    }

    /// Signs in as a browser does, and gives the cookie.
    fn sign_in(&self, key: &str) -> String {
        let answer = ureq::post(format!("{}/api/auth/login", self.url))
            .header("Content-Type", "application/json")
            .send(json!({ "key": key }).to_string())
            .expect("a session");
        let cookie = answer.headers()["set-cookie"].to_str().expect("text").to_owned();
        cookie.split(';').next().expect("a cookie").to_owned()
    }

    /// What somebody is told: their number, and then each event's name and data. The end of the
    /// events is the end of the channel.
    fn listen(&self, key: &str) -> (String, Receiver<(String, String)>) {
        let body = ureq::get(format!("{}/api/events", self.url))
            .header("Authorization", format!("Bearer {key}"))
            .call()
            .expect("events")
            .into_body()
            .into_reader();
        let (send, told) = channel();
        std::thread::spawn(move || {
            let mut name = String::new();
            for line in BufReader::new(body).lines().map_while(Result::ok) {
                if let Some(event) = line.strip_prefix("event: ") {
                    name = event.into();
                } else if let Some(data) = line.strip_prefix("data:") {
                    if send.send((name.clone(), data.trim_start().into())).is_err() {
                        return;
                    }
                }
            }
        });
        let (name, number) = told.recv_timeout(Duration::from_secs(5)).expect("a first event");
        assert_eq!(name, "hello");
        (number, told)
    }
}

fn next(told: &Receiver<(String, String)>, want: impl Fn(&Tell) -> bool) -> Tell {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let (name, data) = told.recv_timeout(left).expect("it was not told");
        if name != "meta" {
            continue;
        }
        let tell: Tell = serde_json::from_str(&data).expect("something to tell");
        if want(&tell) {
            return tell;
        }
    }
}

fn files(folder: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> =
        std::fs::read_dir(folder).expect("a folder").map(|e| e.expect("a file").path()).collect();
    all.sort();
    all
}

#[test]
fn the_game_folders_are_never_written_to() {
    let server = Server::start();
    let (_, kid, _) = server.player("Kid");
    let folder = server.home.path().join("library/nes");
    let before = files(&folder);
    for path in [
        "/api/games/..%2F..%2F..%2Flibrary%2Fnes/saves?kind=battery",
        "/api/games/..%2Flibrary%2Fnes/saves",
        "/api/games/nope/saves",
    ] {
        assert_eq!(server.send(&kid, "POST", path, b"x").0, 404, "{path}");
    }
    assert_eq!(files(&folder), before);
    for path in ["/api/art/..%2Froot_key", "/api/art/../root_key", "/..%2Fdata%2Froot_key"] {
        assert_ne!(server.get(&kid, path).0, 200, "{path}");
    }
}

#[test]
fn saves_are_of_a_game_and_not_of_its_file() {
    let server = Server::start();
    let (_, kid, _) = server.player("Kid");
    let id = |name: &str| server.file(name)["id"].as_str().expect("an id").to_owned();
    let (one, copy, two) = (id("One (USA).nes"), id("Copy of one.nes"), id("Two.nes"));
    let (client, admin) =
        (ServerClient::new(&server.url, &kid), ServerClient::new(&server.url, &server.root));
    let new = NewSave {
        kind: "battery",
        slot: 1,
        note: "",
        device: "Kid's PC \u{2013} \u{1f3ae}",
        core: "nesemu",
        build: "abc",
        session: "one",
        at: 100,
        use_it: true,
        replaces: None,
    };
    let first = client.bring_save(&one, &new, b"1").expect("kept");
    let second =
        client.bring_save(&one, &NewSave { session: "two", at: 200, ..new }, b"2").expect("kept");
    // The same game in another file goes on with it, and nobody else's does.
    let (used, bytes) = client.save_in_use(&copy, "battery", 1).expect("an answer").expect("one");
    assert_eq!((used.id, used.at, bytes.as_slice()), (second.id, 200, &b"2"[..]));
    assert_eq!((used.device.as_str(), used.core.as_str()), (new.device, "nesemu"));
    assert!(client.saves(&two).expect("saves").is_empty());
    assert!(admin.saves(&one).expect("saves").is_empty());
    // Another one is taken into use, by the one whose it is.
    assert!(admin.use_save(first.id).is_err() && admin.save_bytes(first.id).is_err());
    client.use_save(first.id).expect("in use");
    let list = client.saves(&one).expect("saves");
    assert_eq!(list.iter().map(|s| (s.id, s.in_use)).collect::<Vec<_>>(), [(first.id, true), (second.id, false)]);
    assert!(admin.delete_save(first.id).is_err());
    client.delete_save(first.id).expect("deleted");
    assert_eq!(client.save_in_use(&one, "battery", 1).expect("an answer").expect("one").0.id, second.id);
    let all = client.all_saves().expect("saves");
    assert_eq!((all.len(), all[0].system.as_str(), all[0].saves.len()), (1, "nes", 1));
    assert!(all[0].file == Some(one.clone()) || all[0].file == Some(copy));
    // A kind that there is none of is not taken for a battery's.
    let path = format!("/api/games/{one}/saves?kind=other");
    assert_eq!(server.send(&kid, "POST", &path, b"x").0, 400);
}

#[test]
fn a_save_goes_from_device_to_device() {
    let server = Server::start();
    let client = ServerClient::new(&server.url, &server.root);
    let file = server.file("Two.nes");
    let game = file["game"]["id"].as_str().expect("what it is").to_owned();
    let id = file["id"].as_str().expect("an id").to_owned();
    let home = tempfile::tempdir().expect("a folder");
    let device = |name: &str| {
        let core = home.path().join(name).join("nesemu");
        let saves = GameSaves::new(
            client.clone(),
            home.path().join(name),
            "srv-1".into(),
            (id.clone(), "nes".into(), game.clone()),
            ("nesemu".into(), "1".into(), core.clone()),
        );
        (saves, core.join(format!("saves/{game}.sav")))
    };
    let play = |(saves, file): &(GameSaves, PathBuf), then: &[u8]| {
        saves.before().expect("the save comes");
        let had = std::fs::read(file).ok();
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("a folder");
        std::fs::write(file, then).expect("a save");
        saves.after().expect("the save goes");
        had
    };
    let (pc, deck) = (device("pc"), device("deck"));
    assert_eq!(play(&pc, b"level 1"), None);
    assert_eq!(play(&deck, b"level 2").as_deref(), Some(&b"level 1"[..]));
    assert_eq!(play(&device("pc"), b"level 3").as_deref(), Some(&b"level 2"[..]));
    // To go back to another one is for every device.
    let old = client.saves(&id).expect("saves").into_iter().last().expect("the first one");
    client.use_save(old.id).expect("in use");
    let deck = device("deck");
    assert_eq!(play(&deck, b"level 1 b").as_deref(), Some(&b"level 1"[..]));
    // What was played away from the server is kept, also when another device was later.
    let later = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::write(&deck.1, b"away").expect("a save");
    std::fs::File::options().write(true).open(&deck.1).expect("a file").set_modified(later).expect("a time");
    play(&device("pc"), b"level 4");
    assert_eq!(play(&device("deck"), b"level 5").as_deref(), Some(&b"level 4"[..]));
    let kept: Vec<Vec<u8>> = client
        .saves(&id)
        .expect("saves")
        .iter()
        .map(|save| client.save_bytes(save.id).expect("bytes"))
        .collect();
    assert_eq!(kept[0], b"level 5", "the one in use is the first");
    for save in [&b"level 1"[..], b"level 2", b"level 3", b"level 1 b", b"away", b"level 4"] {
        assert!(kept.iter().any(|k| k == save), "{save:?} is lost");
    }
    assert_eq!(kept.len(), 7);
}

#[test]
fn savestates_are_in_the_same_slots_on_every_device() {
    let server = Server::start();
    let client = ServerClient::new(&server.url, &server.root);
    let file = server.file("Two.nes");
    let game = file["game"]["id"].as_str().expect("what it is").to_owned();
    let id = file["id"].as_str().expect("an id").to_owned();
    let home = tempfile::tempdir().expect("a folder");
    let device = |name: &str| {
        let core = home.path().join(name).join("nesemu");
        let saves = GameSaves::new(
            client.clone(),
            home.path().join(name),
            "srv-1".into(),
            (id.clone(), "nes".into(), game.clone()),
            ("nesemu".into(), "1".into(), core.clone()),
        );
        (saves, Slots::new(&core, "nesemu", &game))
    };
    let (pc, deck) = (device("pc"), device("deck"));
    let same = |d: &(GameSaves, Slots)| d.0.states().expect("the states are the same");
    let ago = |d: &(GameSaves, Slots), slot, seconds| {
        let at = std::time::SystemTime::now() - Duration::from_secs(seconds);
        let file = std::fs::File::options().write(true).open(d.1.state_path(slot));
        file.expect("a file").set_modified(at).expect("a time");
    };
    let picture = [9, 8, 7, 255, 1, 2, 3, 255];
    pc.1.save(3, b"three", (2, 1), &picture).expect("saved");
    ago(&pc, 3, 100);
    same(&pc);
    same(&deck);
    assert_eq!(deck.1.load(3).expect("it came"), b"three");
    assert_eq!(deck.1.picture(3), Some(((2, 1), picture.to_vec())));
    assert_eq!(deck.1.state_path(3).metadata().unwrap().modified().unwrap().elapsed().unwrap().as_secs() / 10, 10);

    // Written over, there is one in the slot, and none beside it.
    deck.1.save(3, b"three b", (2, 1), &picture).expect("saved");
    ago(&deck, 3, 90);
    same(&deck);
    same(&deck);
    let there = || client.saves(&id).expect("saves");
    assert_eq!(there().len(), 1);
    // Saved on both since: the last one is in the slot, and the other is kept.
    pc.1.save(3, b"away", (1, 1), &[0; 4]).expect("saved");
    ago(&pc, 3, 95);
    same(&pc);
    assert_eq!(pc.1.load(3).expect("the last one"), b"three b");
    let notes = |all: Vec<frontend::remote::Save>| -> Vec<(String, Vec<u8>)> {
        all.iter().map(|s| (s.note.clone(), client.save_bytes(s.id).expect("bytes"))).collect()
    };
    let slot = "slot-3".to_owned();
    assert_eq!(notes(there()), [(slot.clone(), b"three b".to_vec()), (String::new(), b"away".to_vec())]);
    pc.1.save(3, b"last", (1, 1), &[0; 4]).expect("saved");
    ago(&pc, 3, 50);
    deck.1.save(3, b"before", (1, 1), &[0; 4]).expect("saved");
    ago(&deck, 3, 60);
    same(&deck);
    same(&pc);
    same(&deck);
    assert_eq!((pc.1.load(3), deck.1.load(3)), (Ok(b"last".to_vec()), Ok(b"last".to_vec())));
    assert!(notes(there()).contains(&(String::new(), b"before".to_vec())), "it is kept");

    // Deleted on one device, it is gone from the server. The other device keeps its own.
    pc.1.delete(3).expect("deleted");
    same(&pc);
    assert!(!pc.1.is_used(3) && !there().iter().any(|s| s.note == slot));
    same(&deck);
    same(&pc);
    assert!(deck.1.is_used(3) && !pc.1.is_used(3));

    // Nobody else has them, and a picture has to be one.
    let state = there()[0].id;
    let (_, kid, _) = server.player("Kid");
    let path = format!("/api/saves/{state}/picture");
    assert_eq!(server.send(&server.root, "PUT", &path, b"<script>").0, 400);
    assert_eq!(server.send(&kid, "PUT", &path, b"\x89PNG").0, 404);
    assert_eq!(server.get(&kid, &path).0, 404);
}

#[test]
fn a_devices_key_is_only_a_way_in() {
    let server = Server::start();
    let body = json!({ "name": "admin's phone" });
    let (_, made) = server.post(&server.root, "/api/server/keys", &body);
    let phone = made["key"].as_str().expect("a key");
    // As a bearer, and as a session that it opened.
    for key in [phone, &server.sign_in(phone)] {
        assert_eq!(server.get(key, "/api/games").0, 200);
        assert_eq!(server.post(key, "/api/server/keys", &body).0, 403);
    }
    let root = server.sign_in(&server.root);
    assert_eq!(server.post(&root, "/api/server/keys", &body).0, 201);
    // A key for somebody who is not there is nobody's, and not the admin's.
    let nobody = json!({ "name": "x", "profile_id": "p_nobody" });
    assert_ne!(server.post(&server.root, "/api/server/keys", &nobody).0, 201);
}

#[test]
fn a_way_in_that_is_gone_is_gone_at_once() {
    let server = Server::start();
    let (_, key, key_id) = server.player("Guest");
    let session = server.sign_in(&key);
    let (_, told) = server.listen(&key);
    assert_eq!(server.get(&session, "/api/games").0, 200);
    let revoked = server.send(&server.root, "DELETE", &format!("/api/server/keys/{key_id}"), b"");
    assert_eq!(revoked.0, 200);
    assert_eq!(server.get(&key, "/api/games").0, 401);
    assert_eq!(server.get(&session, "/api/games").0, 401);
    while told.recv_timeout(Duration::from_secs(5)).is_ok() {}

    let (profile, key, _) = server.player("Kid");
    let session = server.sign_in(&key);
    server.send(&server.root, "DELETE", &format!("/api/server/profiles/{profile}"), b"");
    assert_eq!(server.get(&session, "/api/games").0, 401);
    assert_eq!(server.get(&key, "/api/games").0, 401);
}

#[test]
fn somebody_who_is_not_signed_in_sees_nothing_of_the_server() {
    let server = Server::start();
    let id = server.file("Two.nes")["id"].as_str().expect("an id").to_owned();
    // What is asked for need not be there: the answer is the same before anything is looked up.
    let save = 1;
    let gets = [
        "/api/games".to_owned(),
        format!("/api/games/{id}/rom"),
        format!("/api/games/{id}/files"),
        format!("/api/games/{id}/files/Two.nes"),
        format!("/api/games/{id}/saves"),
        format!("/api/games/{id}/saves/latest"),
        "/api/saves".into(),
        format!("/api/saves/{save}"),
        format!("/api/saves/{save}/picture"),
        "/api/server/info".into(),
        "/api/server/profiles".into(),
        "/api/cores".into(),
        "/api/cores/coming".into(),
        "/api/cores/nes".into(),
        "/api/settings".into(),
        "/api/files".into(),
        "/api/hotkeys".into(),
        "/api/art/anything.png".into(),
        "/api/streams".into(),
        "/api/streams/capabilities".into(),
        "/api/rooms".into(),
        "/api/rooms/nope".into(),
        "/api/rooms/nope/state".into(),
        "/api/events".into(),
    ];
    let posts = ["/api/library/rescan".to_owned(), "/api/rooms".into(), "/api/streams".into(), format!("/api/plays/{id}")];
    // Nobody, and somebody with a session that the server never made.
    for stranger in ["", "ef_session=made-up"] {
        for path in &gets {
            assert_eq!(server.get(stranger, path).0, 401, "GET {path} as {stranger:?}");
        }
        for path in &posts {
            assert_eq!(server.post(stranger, path, &json!({ "game_id": id })).0, 401, "POST {path} as {stranger:?}");
        }
        assert_eq!(server.get(stranger, "/api/me").1["authenticated"], false);
    }
}

#[test]
fn a_file_comes_whole_and_in_parts() {
    let server = Server::start();
    let one = server.file("One (USA).nes");
    let whole = std::fs::read(server.home.path().join("library/nes/One (USA).nes")).expect("a file");
    let get = |range: Option<&str>| {
        let mut request =
            ureq::get(format!("{}/api/games/{}/rom", server.url, one["id"].as_str().expect("id")))
                .header("Authorization", format!("Bearer {}", server.root));
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let mut answer = request.call().expect("a file");
        let mut bytes = Vec::new();
        answer.body_mut().as_reader().read_to_end(&mut bytes).expect("bytes");
        let length = answer.headers()["content-length"].to_str().expect("text").to_owned();
        assert_eq!(length, bytes.len().to_string());
        (answer.status().as_u16(), bytes)
    };
    assert_eq!(get(None), (200, whole.clone()));
    assert_eq!(get(Some("bytes=300000-")), (206, whole[300_000..].to_vec()));
    assert_eq!(get(Some("bytes=5-9")), (206, whole[5..10].to_vec()));
    assert_eq!(get(Some("bytes=-7")), (206, whole[whole.len() - 7..].to_vec()));
}

#[test]
fn metadata_is_the_admins_to_change_and_everybodys_to_see() {
    let server = Server::start();
    let (_, kid, _) = server.player("Kid");
    let (admin_number, admin) = server.listen(&server.root);
    let (kid_number, player) = server.listen(&kid);
    let id = server.file("Two.nes")["game"]["id"].as_str().expect("what it is").to_owned();
    let game = GameRef { system: "nes".into(), ids: vec![id.clone()] };
    let ask = |key: &str, number: &str, ask: &Ask| {
        server.post(key, &format!("/api/meta/ask?client={number}"), &json!([ask])).0
    };
    let edit = |title: &str| Ask::Edit {
        game: game.clone(),
        edit: frontend::meta::PlayerEdit { title: title.into(), ..Default::default() },
    };
    // A player's is refused, and they are told why.
    assert_eq!(ask(&kid, &kid_number, &edit("Mine")), 202);
    let said = next(&player, |t| matches!(t, Tell::Notice { .. }));
    assert!(matches!(said, Tell::Notice { text } if text.contains("admin")));
    // Nobody asks with another's number.
    assert_eq!(ask(&kid, &admin_number, &edit("Mine")), 409);
    // The admin's is kept, and both are told.
    assert_eq!(ask(&server.root, &admin_number, &edit("The Second")), 202);
    for told in [&admin, &player] {
        let Tell::Facts { game, facts, .. } = next(told, |t| matches!(t, Tell::Facts { .. })) else {
            unreachable!()
        };
        assert_eq!(game.ids, [id.clone()]);
        assert_eq!(facts.title.expect("a title").value, "The Second");
    }
    // A player sees what is known.
    assert_eq!(ask(&kid, &kid_number, &Ask::Cached { games: vec![game.clone()] }), 202);
    let Tell::Facts { facts, .. } = next(&player, |t| matches!(t, Tell::Facts { .. })) else {
        unreachable!()
    };
    assert_eq!(facts.title.expect("a title").value, "The Second");
    // A search for a game that the server does not have ends, too.
    let search = Ask::Search {
        game: GameRef { system: "nes".into(), ids: vec!["unknown".into()] },
        query: "x".into(),
        provider: frontend::meta::ProviderChoice::RegVault,
    };
    assert_eq!(ask(&server.root, &admin_number, &search), 202);
    next(&admin, |t| matches!(t, Tell::Search { result: Err(_), .. }));
}

/// Runs the app's screen, as its window does, until `done`.
fn run(front: &mut Front, mut done: impl FnMut(&mut Front) -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    let mut pixels = vec![0; 1280 * 720 * 4];
    loop {
        front.woken();
        front.draw(&mut pixels, (1280, 720));
        if done(front) {
            return;
        }
        assert!(Instant::now() < end, "the app did not get there: {:?}", front.home.said);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_app_shows_a_servers_library_and_its_own_again() {
    let server = Server::start();
    let data = tempfile::tempdir().expect("a folder");
    game(&data.path().join("games/nes/My own.nes"), 9, 4096);
    let settings = Settings::parse("online = off");
    let file = data.path().join("library.sqlite");
    let folders = frontend::places::folders(&settings, data.path());
    let library = Library::open(&file, &folders).expect("a library");
    let meta = Meta::open(data.path(), &file, false).expect("the metadata");
    let home = Home::new(library, Vec::new(), false, None).with_meta(meta);
    // As on a phone: the desktop would look online for cores.
    let mut front = Front::new(home, settings, data.path().into(), true);
    front.shown(Waker::none());
    let names = |front: &Front| {
        front.home.library.games.iter().map(|g| g.name()).collect::<Vec<_>>()
    };
    assert_eq!(names(&front), ["My own"]);

    // A key that is none, and one that the server does not know.
    front.pair("hello");
    assert!(!front.server_mode);
    front.pair(&format!("efk_0123456789ab_{}@{}", "0".repeat(48), server.url));
    run(&mut front, |f| {
        f.home.said.as_ref().is_some_and(|(said, _)| said.starts_with("Not paired"))
    });

    let body = json!({ "name": "desktop" });
    let (_, made) = server.post(&server.root, "/api/server/keys", &body);
    front.pair(made["pairing_string"].as_str().expect("a pairing key"));
    run(&mut front, |f| f.server_mode);
    assert_eq!(names(&front), ["Copy of one", "One", "Two"]);
    let kept = Settings::read(data.path());
    assert_eq!((kept.servers.len(), kept.active_server), (1, Some("srv-1".into())));

    // What an admin writes in a browser is in the app, without asking.
    let (number, _told) = server.listen(&server.root);
    let id = server.file("Two.nes")["game"]["id"].as_str().expect("what it is").to_owned();
    let nes = frontend::system("nes").expect("the NES");
    let edit = Ask::Edit {
        game: GameRef { system: "nes".into(), ids: vec![id.clone()] },
        edit: frontend::meta::PlayerEdit { year: "1991".into(), ..Default::default() },
    };
    let path = format!("/api/meta/ask?client={number}");
    let year = |front: &Front, id: &str| {
        let meta = front.home.meta()?;
        meta.facts(nes, id)?.year.as_ref().map(|year| year.value)
    };
    // The app's connection may be on its way still.
    run(&mut front, |f| {
        server.post(&server.root, &path, &json!([edit]));
        year(f, &id) == Some(1991)
    });

    // A new game on the server is in the app.
    game(&server.home.path().join("library/nes/Three.nes"), 3, 4096);
    server.post(&server.root, "/api/library/rescan", &json!({}));
    run(&mut front, |f| f.home.library.games.len() == 4);

    // The app's own library is as it was, and what it knows is its own.
    front.use_library(None);
    run(&mut front, |f| f.home.library.games.len() == 1);
    assert_eq!(names(&front), ["My own"]);
    assert!(!front.server_mode && year(&front, &id).is_none());

    // It connects by itself the next time.
    front.use_library(Some("srv-1".into()));
    run(&mut front, |f| f.home.library.games.len() == 4 && year(f, &id) == Some(1991));
}

#[test]
fn a_game_comes_into_the_apps_cache_once_and_whole() {
    let server = Server::start();
    let data = tempfile::tempdir().expect("a folder");
    let client = ServerClient::new(&server.url, &server.root);
    let games = client.list_games().expect("games");
    let one = games.iter().find(|g| g.file == "One (USA).nes").expect("a game");
    let mut calls = 0;
    let get = |told: &mut dyn FnMut(u64) -> bool| {
        server_sync::ensure_cached_rom(&client, data.path(), "srv-1", one, told)
    };
    // One that is stopped leaves nothing that is taken for the game.
    assert!(get(&mut |_| false).is_err());
    let here = get(&mut |_| {
        calls += 1;
        true
    })
    .expect("the game");
    assert!(calls > 1);
    assert_eq!(here.file_name().expect("a name"), "One (USA).nes");
    let there = server.home.path().join("library/nes/One (USA).nes");
    assert_eq!(std::fs::read(&here).expect("a file"), std::fs::read(there).expect("a file"));
    let again = get(&mut |_| panic!("it is here already")).expect("the game");
    assert_eq!(again, here);
}

#[test]
fn the_files_beside_a_game_are_read_in_parts_and_nothing_else_is() {
    let server = Server::start();
    let folder = server.home.path().join("library/nes");
    std::fs::write(folder.join("Track 01.bin"), b"a track of a disc").expect("a file");
    std::fs::write(server.home.path().join("library/secret.txt"), b"no").expect("a file");
    let client = ServerClient::new(&server.url, &server.root);
    let id = server.file("Two.nes")["id"].as_str().expect("an id").to_owned();
    assert_eq!(client.file_size(&id, "Track 01.bin"), Ok(Some(17)));
    assert_eq!(client.file_part(&id, "Track 01.bin", 2, 5).as_deref(), Ok(&b"track"[..]));
    assert_eq!(client.file_size(&id, "Two.nes"), Ok(Some(4100)));
    for name in ["none.bin", "../secret.txt", "%2e%2e/secret.txt", "/etc/passwd", "."] {
        assert_eq!(client.file_size(&id, name), Ok(None), "{name}");
    }
    assert!(ServerClient::new(&server.url, "efk_none").file_size(&id, "Two.nes").is_err());

    // Read as a disc's core reads it: through the path that the app's library has it by.
    let game = std::path::Path::new("/server").join(&id).join("Two.nes");
    let cache = tempfile::tempdir().expect("a folder");
    let files = frontend::server_files::GameFiles::open(client, id, &game, cache.path().into());
    let mut text = String::new();
    forge_disc::opened::open_source(&game.with_file_name("Track 01.bin"))
        .expect("a track")
        .read_to_string(&mut text)
        .expect("read");
    assert_eq!(text, "a track of a disc");
    assert!(forge_disc::opened::open_source(&game.with_file_name("Track 02.bin")).is_err());
    drop(files);
    assert!(!forge_disc::opened::has_source(&game));
}

#[test]
fn a_disc_of_several_files_is_read_from_the_server_as_from_a_folder() {
    let server = Server::start();
    let folder = server.home.path().join("library/ps1/A Disc (USA)");
    std::fs::create_dir_all(&folder).expect("a folder");
    let sheet = "FILE \"A Disc (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n\
                 FILE \"A Disc (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 00 00:00:00\n    \
                 INDEX 01 00:02:00\n";
    let track = |seed: u32, sectors: u32| -> Vec<u8> {
        (0..sectors * 2352).map(|at| (at.wrapping_mul(seed) >> 7) as u8).collect()
    };
    std::fs::write(folder.join("A Disc.cue"), sheet).expect("a file");
    std::fs::write(folder.join("A Disc (Track 1).bin"), track(40_503, 3000)).expect("a file");
    std::fs::write(folder.join("A Disc (Track 2).bin"), track(50_021, 700)).expect("a file");
    server.post(&server.root, "/api/library/rescan", &json!({}));
    // The list has the disc, and not its tracks.
    let discs: Vec<Value> =
        server.games(&server.root).into_iter().filter(|g| g["system"] == "psx").collect();
    assert_eq!(discs.len(), 1, "{discs:?}");
    let id = discs[0]["id"].as_str().expect("an id").to_owned();

    let client = ServerClient::new(&server.url, &server.root);
    let game = std::path::Path::new("/server").join(&id).join("A Disc.cue");
    let cache = tempfile::tempdir().expect("a folder");
    let files = frontend::server_files::GameFiles::open(client, id, &game, cache.path().into());
    frontend::server_files::warm(&game).expect("its tracks");
    let mut there = forge_disc::Disc::open(&game).expect("the server's");
    let mut here = forge_disc::Disc::open(&folder.join("A Disc.cue")).expect("the folder's");
    assert_eq!(there.tracks(), here.tracks());
    let (mut a, mut b) = ([0; forge_disc::SECTOR], [0; forge_disc::SECTOR]);
    for n in 0..here.sectors() {
        let sector = n * 7 % here.sectors();
        there.read(sector, &mut a).expect("a sector");
        here.read(sector, &mut b).expect("a sector");
        assert!(a == b, "{sector}");
    }
    drop((there, files));
    assert!(cache.path().join("A Disc (Track 1).bin").exists(), "it came whole, and is kept");
}

#[test]
fn a_new_game_is_told_of() {
    let server = Server::start();
    let (_, told) = server.listen(&server.root);
    game(&server.home.path().join("library/nes/Three.nes"), 3, 4096);
    let (status, answer) = server.post(&server.root, "/api/library/rescan", &json!({}));
    assert_eq!((status, &answer["games"]), (200, &json!(4)));
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let (name, _) = told.recv_timeout(left).expect("it was not told");
        if name == "library" && !server.file("Three.nes")["game"].is_null() {
            return;
        }
    }
}

#[test]
fn an_app_whose_server_is_not_there_can_go_to_another_library() {
    let data = tempfile::tempdir().expect("a folder");
    game(&data.path().join("games/nes/My own.nes"), 9, 4096);
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("a port").port();
    let server = format!("server = srv-1|Home|http://127.0.0.1:{port}|Admin|efr_x");
    let settings = Settings::parse(&format!("online = off\n{server}\nactive_server = srv-1"));
    let file = data.path().join("library.sqlite");
    let library = Library::open(&file, &frontend::places::folders(&settings, data.path())).expect("a library");
    let mut front = Front::new(Home::new(library, Vec::new(), false, None), settings, data.path().into(), true);
    front.shown(Waker::none());
    assert_eq!(front.home.source.as_ref().map(|s| (s.name.as_str(), &s.why)), Some(("Home", &None)));
    run(&mut front, |f| f.home.source.as_ref().is_some_and(|s| s.why.is_some()));
    assert!(front.home.library.games.is_empty(), "the own games are not the server's");
    assert!(front.next().is_some(), "it is asked again");

    front.press(Button::South);
    let mut seen = UiRecorder::default();
    front.inspect((1280, 720), &mut seen);
    assert!(format!("{seen:?}").contains("Pair Server"), "the settings of servers are open");
    front.use_library(None);
    run(&mut front, |f| f.home.library.games.len() == 1);
    assert_eq!(front.home.source, None);
}

#[test]
fn a_game_is_downloaded_to_the_own_library_and_asks_before_it_overwrites() {
    let server = Server::start();
    let disc = server.home.path().join("library/psx/A Disc (USA)");
    std::fs::create_dir_all(&disc).expect("a folder");
    std::fs::write(
        disc.join("A Disc (USA).cue"),
        "FILE \"T1.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\nFILE \"T2.bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n",
    )
    .expect("a cue sheet");
    std::fs::write(disc.join("T1.bin"), vec![1; 2352 * 300]).expect("a track");
    std::fs::write(disc.join("T2.bin"), vec![2; 9 << 20]).expect("a track");
    server.post(&server.root, "/api/library/rescan", &json!({}));

    // The player's own folder of games has one for the PlayStation, and none for the NES.
    let (data, roms) = (tempfile::tempdir().expect("a folder"), tempfile::tempdir().expect("a folder"));
    std::fs::create_dir(roms.path().join("PlayStation")).expect("a folder");
    let text = format!(
        "online = off\nserver = srv-1|Home|{}|Admin|{}\nactive_server = srv-1\n",
        server.url, server.root
    );
    let mut settings = Settings::parse(&text);
    settings.add_rom_root(frontend::settings::Place::Path(roms.path().into()));
    let file = data.path().join("library.sqlite");
    let library = Library::open(&file, &frontend::places::folders(&settings, data.path())).expect("a library");
    let mut front = Front::new(Home::new(library, Vec::new(), false, None), settings, data.path().into(), true);
    front.shown(Waker::none());
    run(&mut front, |f| f.home.library.games.len() == 4);
    let path = |front: &Front, name: &str| {
        front.home.library.games.iter().find(|g| g.name() == name).expect("a game").path.clone()
    };
    let said = |f: &mut Front, what: &str| f.home.said.as_ref().is_some_and(|(s, _)| s.contains(what));

    // All files of a disc, in a folder of its own, once all of them are there.
    front.home.wants_download = Some(path(&front, "A Disc"));
    run(&mut front, |f| said(f, "A Disc is in"));
    let here = roms.path().join("PlayStation/A Disc (USA)");
    for name in ["A Disc (USA).cue", "T1.bin", "T2.bin"] {
        assert_eq!(std::fs::read(here.join(name)).ok(), std::fs::read(disc.join(name)).ok(), "{name}");
    }
    assert_eq!(std::fs::read_dir(&here).expect("a folder").count(), 3, "nothing else is left");

    // It is there now: the player is asked, and keeps theirs.
    std::fs::write(here.join("T1.bin"), b"mine").expect("a track");
    front.home.said = None;
    front.home.wants_download = Some(path(&front, "A Disc"));
    run(&mut front, |f| f.home.asks());
    front.press(Button::East);
    run(&mut front, |f| !f.home.downloading && !f.home.asks());
    assert_eq!(std::fs::read(here.join("T1.bin")).expect("a track"), b"mine");
    // Or takes the server's.
    front.home.wants_download = Some(path(&front, "A Disc"));
    run(&mut front, |f| f.home.asks());
    front.press(Button::Right);
    front.press(Button::South);
    run(&mut front, |f| said(f, "A Disc is in"));
    assert_eq!(std::fs::read(here.join("T1.bin")).expect("a track").len(), 2352 * 300);

    // A system without a folder gets one, and the game is in the own library.
    front.home.wants_download = Some(path(&front, "Two"));
    run(&mut front, |f| said(f, "Two is in"));
    assert!(roms.path().join("nes/Two.nes").is_file());
    front.use_library(None);
    run(&mut front, |f| f.home.library.games.len() == 2);

    // One that is stopped leaves nothing.
    front.use_library(Some("srv-1".into()));
    run(&mut front, |f| f.server_mode && f.home.library.games.len() == 4);
    std::fs::remove_dir_all(&here).expect("the folder that the test made");
    front.home.wants_download = Some(path(&front, "A Disc"));
    run(&mut front, |f| f.home.downloading);
    front.home.wants_cancel = true;
    run(&mut front, |f| !f.home.downloading);
    let end = Instant::now() + Duration::from_secs(5);
    while (here.exists() || data.path().join("downloading.txt").exists()) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!here.exists(), "nothing is left of it");
}

#[test]
fn a_persons_small_files_are_their_own() {
    let server = Server::start();
    let (_, made) = server.post(&server.root, "/api/server/profiles", &json!({ "name": "Kid" }));
    let body = json!({ "name": "kid", "profile_id": made["id"] });
    let (_, key) = server.post(&server.root, "/api/server/keys", &body);
    let kid = key["key"].as_str().expect("a key").to_owned();
    let keep = |key: &str, files: Value| {
        ureq::put(format!("{}/api/files", server.url))
            .header("Authorization", &format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send(files.to_string())
            .expect("an answer")
            .status()
            .as_u16()
    };
    let files = |key: &str| ServerClient::new(&server.url, key).files().expect("the files");
    assert_eq!(keep(&server.root, json!({ "app/core_settings/nesemu.json": "{}", "app/a": "1" })), 200);
    assert_eq!(keep(&kid, json!({ "app/a": "2" })), 200);
    assert_eq!(keep(&server.root, json!({ "app/a": null })), 200);
    assert_eq!(files(&server.root).keys().collect::<Vec<_>>(), ["app/core_settings/nesemu.json"]);
    assert_eq!(files(&kid)["app/a"], "2");
    assert_eq!(keep(&kid, json!({ "app/b": "x".repeat(2 << 20) })), 413);
    assert_eq!(files(&kid).len(), 1);
    assert_eq!(keep("efk_no_one", json!({})), 401);
}
