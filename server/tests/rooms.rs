//! Rooms, against the real program with real WebSocket clients: who sees a room, who gets in and
//! as what, and what reaches the game. The game is a made-up one: this test's own program, run
//! again as the server runs `emuserver-session` ([`the_game`]), which writes down all that it is told.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use forge_stream::game::ToGame;
use forge_stream::room::{FromRoom, Knock, Role, RoomState, ToRoom};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

/// The game's process: it answers as `emuserver-session` does, and is run by the server only.
#[test]
#[ignore = "the server runs it"]
fn the_game() {
    use axum::Router;
    use axum::extract::ws::{Message as Said, WebSocketUpgrade};
    use axum::routing::{get, post};

    let Ok(socket) = std::env::var("FAKE_SOCKET") else { return };
    let log = std::env::var("FAKE_LOG").expect("where it writes");
    let note = move |what: String| {
        let mut file = std::fs::OpenOptions::new().append(true).create(true).open(&log).expect("the log");
        // In one piece, as it hears several sockets at once.
        file.write_all(format!("{what}\n").as_bytes()).expect("a line");
    };
    if std::env::var("FAKE_GAME").is_ok_and(|game| game.contains("Slow")) {
        std::thread::sleep(Duration::from_millis(700));
    }
    let hears = move |name: &'static str| {
        let note = note.clone();
        get(move |ws: WebSocketUpgrade| async move {
            ws.on_upgrade(move |mut ws| async move {
                let hello = json!({ "type": "stats_of_the_test" }).to_string();
                let _ = ws.send(Said::Text(hello.into())).await;
                while let Some(Ok(said)) = ws.recv().await {
                    match said {
                        Said::Text(text) => {
                            note(format!("{name} {}", text.as_str()));
                            if let Ok(ToGame::Control { id, .. }) = serde_json::from_str(text.as_str()) {
                                let reply = json!({ "type": "control_reply", "id": id, "reply": {} });
                                let _ = ws.send(Said::Text(reply.to_string().into())).await;
                            }
                        }
                        Said::Binary(bytes) => note(format!("{name} {} bytes", bytes.len())),
                        _ => {}
                    }
                }
            })
        })
    };
    let health = || async { axum::Json(json!({ "ok": true, "info": {}, "width": 256, "height": 240 })) };
    let app = Router::new()
        .route("/api/health", get(health))
        .route("/internal/save", post(|| async { "" }))
        .route("/api/game", hears("game"))
        .route("/api/websockets", hears("stream"));
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let listener = tokio::net::UnixListener::bind(&socket).expect("its socket");
        axum::serve(listener, app).await.expect("it serves");
    });
}

struct Server {
    home: tempfile::TempDir,
    child: Child,
    at: String,
    root: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Someone with a profile of the server.
struct Person {
    id: String,
    key: String,
    key_id: String,
}

impl Server {
    /// The server, whose rooms wait as long as `times` says (`EMUSERVER_ROOM_TIMES`).
    fn start(times: &str) -> Self {
        let home = tempfile::tempdir().expect("a folder");
        let at = |name: &str| home.path().join(name);
        for folder in ["library/nes", "web", "cores", "native", "data"] {
            std::fs::create_dir_all(at(folder)).expect("a folder");
        }
        for (n, name) in ["One.nes", "Two Slow.nes"].iter().enumerate() {
            let mut bytes = b"NES\x1a".to_vec();
            bytes.extend((0..4096).map(|at| (at as u8).wrapping_mul(31) ^ n as u8));
            std::fs::write(at("library/nes").join(name), bytes).expect("a game");
        }
        std::fs::write(at("native").join(format!("libnesemu_core.{}", std::env::consts::DLL_EXTENSION)), b"")
            .expect("a core");
        let me = std::env::current_exe().expect("this program");
        let script = format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --unix) export FAKE_SOCKET=\"$2\";;\n    \
             --game) export FAKE_GAME=\"$2\";;\n  esac\n  shift\ndone\nexec '{}' --exact the_game --ignored\n",
            me.display()
        );
        std::fs::write(at("session"), script).expect("the session");
        std::fs::set_permissions(at("session"), std::fs::Permissions::from_mode(0o755)).expect("it runs");
        // Another program may take the port meanwhile: then the server stops, and takes another one.
        let server = loop {
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|l| l.local_addr())
                .expect("a port")
                .port();
            let mut child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
                .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
                .env("EMUSERVER_CORE_DOWNLOADS", "off")
                .env("EMUSERVER_DATA_DIR", at("data"))
                .env("EMUSERVER_ROMS_DIR", at("library"))
                .env("EMUSERVER_CORES_DIR", at("cores"))
                .env("EMUSERVER_WEB_DIR", at("web"))
                .env("EMUSERVER_SESSION_BIN", at("session"))
                .env("EMUSERVER_NATIVE_CORES_DIR", at("native"))
                .env("EMUSERVER_ROOM_TIMES", times)
                .env("FAKE_LOG", at("game.log"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("the server");
            let (mut stopped, mut root) = (false, String::new());
            wait("the server", || {
                stopped = child.try_wait().expect("its state").is_some();
                root = std::fs::read_to_string(at("data/root_key")).unwrap_or_default();
                stopped || (!root.is_empty() && TcpStream::connect(("127.0.0.1", port)).is_ok())
            });
            if !stopped {
                break Self { child, at: format!("127.0.0.1:{port}"), root: root.trim().into(), home };
            }
        };
        wait("its games", || {
            let games = server.ask(&server.root, "GET", "/api/games", &Value::Null).1;
            games.as_array().is_some_and(|g| g.len() == 2 && g.iter().all(|g| !g["game"].is_null()))
        });
        server
    }

    fn ask(&self, key: &str, method: &str, path: &str, body: &Value) -> (u16, Value) {
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.at))
            .header("Authorization", format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .body(if body.is_null() { Vec::new() } else { body.to_string().into_bytes() })
            .expect("a request");
        let mut answer = agent.run(request).expect("an answer");
        let status = answer.status().as_u16();
        let bytes = answer.body_mut().read_to_vec().expect("a body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn person(&self, name: &str) -> Person {
        let made = self.ask(&self.root, "POST", "/api/server/profiles", &json!({ "name": name })).1;
        let id = made["id"].as_str().expect("a profile").to_owned();
        let made = self.ask(&self.root, "POST", "/api/server/keys", &json!({ "name": "it", "profile_id": id })).1;
        let of = |what: &str| made[what].as_str().expect("a key").to_owned();
        Person { id, key: of("key"), key_id: made["info"]["id"].as_str().expect("its id").to_owned() }
    }

    fn game(&self, file: &str) -> String {
        let games = self.ask(&self.root, "GET", "/api/games", &Value::Null).1;
        let game = games.as_array().expect("games").iter().find(|g| g["file"] == file).expect("the game");
        game["id"].as_str().expect("an id").to_owned()
    }

    /// Starts a game in a room: its id, and its host in it.
    fn host(&self, who: &Person, listed: bool) -> (String, In) {
        let body = json!({ "game_id": self.game("One.nes"), "listed": listed });
        let (status, opened) = self.ask(&who.key, "POST", "/api/rooms", &body);
        assert_eq!(status, 201, "{opened}");
        let room = opened["room"].as_str().expect("a room").to_owned();
        let host = self.enter(&room, Some(who), "").expect("its host");
        (room, host)
    }

    fn rooms(&self, who: &Person) -> Vec<Value> {
        self.ask(&who.key, "GET", "/api/rooms", &Value::Null).1.as_array().expect("a list").clone()
    }

    fn socket(&self, path: &str, who: Option<&Person>) -> Result<Socket, String> {
        let mut request = format!("ws://{}{path}", self.at).into_client_request().expect("a request");
        if let Some(who) = who {
            let value = format!("Bearer {}", who.key).parse().expect("a header");
            request.headers_mut().insert("Authorization", value);
        }
        let tcp = TcpStream::connect(&self.at).expect("the server");
        tcp.set_read_timeout(Some(Duration::from_millis(50))).expect("a timeout");
        // A slow answer is waited for: only the reads after it are to end soon.
        let mut made = tungstenite::client(request, tcp);
        loop {
            match made {
                Ok((ws, _)) => return Ok(Socket(ws)),
                Err(tungstenite::HandshakeError::Interrupted(mid)) => made = mid.handshake(),
                Err(tungstenite::HandshakeError::Failure(e)) => return Err(e.to_string()),
            }
        }
    }

    /// A room's socket, before it said anything.
    fn at_door(&self, room: &str, who: Option<&Person>, how: &str) -> Result<Socket, String> {
        self.socket(&format!("/api/rooms/{room}/ws?client=app{how}"), who)
    }

    /// Someone comes in, and is let in at once.
    fn enter(&self, room: &str, who: Option<&Person>, how: &str) -> Result<In, String> {
        Ok(self.at_door(room, who, how)?.welcomed())
    }

    /// Whether the room is not there for them.
    fn enter_fails(&self, room: &str, who: &Person) -> bool {
        self.at_door(room, Some(who), "").is_err()
    }

    /// What the game was told so far on one of its sockets.
    fn heard(&self, by: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.home.path().join("game.log")).unwrap_or_default();
        log.lines().filter_map(|l| l.strip_prefix(by)?.strip_prefix(' ').map(str::to_owned)).collect()
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Socket(WebSocket<TcpStream>);

impl Socket {
    /// The next message in text, or `None` when the socket closed.
    fn next(&mut self) -> Option<String> {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            match self.0.read() {
                Ok(Message::Text(text)) => return Some(text.as_str().to_owned()),
                Ok(Message::Close(_)) => return None,
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    assert!(Instant::now() < end, "the server said nothing");
                }
                Err(_) => return None,
            }
        }
    }

    /// What the room says, up to and with the first that `wanted` takes something from.
    fn until<T>(&mut self, mut wanted: impl FnMut(FromRoom) -> Option<T>) -> T {
        loop {
            let text = self.next().expect("the socket is open");
            if let Some(found) = FromRoom::parse(&text).and_then(&mut wanted) {
                return found;
            }
        }
    }

    fn waits(&mut self) {
        self.until(|m| matches!(m, FromRoom::Waiting { .. }).then_some(()));
    }

    fn ends(&mut self) -> String {
        let why = self.until(|m| if let FromRoom::Ended { reason } = m { Some(reason) } else { None });
        assert_eq!(self.next(), None, "it closes");
        why
    }

    fn welcomed(mut self) -> In {
        let (you, ticket, room, links) = self.until(|m| match m {
            FromRoom::Welcome { you, ticket, room, links, .. } => Some((you, ticket, room, links)),
            _ => None,
        });
        In { you, ticket, room, play: links.map(|l| l.play), socket: self }
    }

    fn say(&mut self, text: String) {
        self.0.send(Message::text(text)).expect("it is sent");
    }

    fn closes(&mut self) {
        while self.next().is_some() {}
    }
}

/// Someone in a room.
struct In {
    you: u32,
    ticket: String,
    room: RoomState,
    play: Option<String>,
    socket: Socket,
}

impl In {
    fn ask(&mut self, ask: &ToRoom) {
        self.socket.say(ask.to_text());
    }

    fn role(&self) -> Role {
        self.room.member(self.you).expect("they are in it").role
    }

    fn knock(&mut self) -> Knock {
        self.socket.until(|m| if let FromRoom::Knocks { knocks } = m { knocks.into_iter().next() } else { None })
    }

    fn answer(&mut self, role: Option<Role>) -> Knock {
        let knock = self.knock();
        self.ask(&ToRoom::Admit { knock: knock.id.clone(), role });
        knock
    }

    fn also(&self, server: &Server, which: &str) -> Socket {
        let path = format!("/api/rooms/{}/{which}?ticket={}", self.room.id, self.ticket);
        server.socket(&path, None).expect("it opens")
    }
}

fn input(buttons: u32) -> String {
    ToGame::Input { player: 0, buttons, axes: [0; 4], pressure: Vec::new() }.to_text()
}

/// The controllers that pressed `buttons`, as the game heard them.
fn pressed(server: &Server, buttons: u32) -> Vec<usize> {
    let heard = server.heard("game");
    let inputs = heard.iter().filter_map(|text| serde_json::from_str::<ToGame>(text).ok());
    inputs
        .filter_map(|m| match m {
            ToGame::Input { player, buttons: held, .. } if held == buttons => Some(player),
            _ => None,
        })
        .collect()
}

#[test]
fn a_room_from_its_start_to_its_end() {
    let server = Server::start("");
    let [ann, bob, cat, dan] = ["Ann", "Bob", "Cat", "Dan"].map(|name| server.person(name));
    // Bob's front end is told of rooms as they open, change and end.
    let mut events = TcpStream::connect(&server.at).expect("the server");
    write!(events, "GET /api/events HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\n\r\n", bob.key).expect("asked");
    events.set_read_timeout(Some(Duration::from_secs(15))).expect("a timeout");
    let mut events = BufReader::new(events).lines().map(|l| l.expect("a line"));
    let mut told = || -> Vec<Value> {
        assert!(events.any(|line| line == "event: rooms"));
        let data = events.next().expect("its data");
        serde_json::from_str(data.trim_start_matches("data:")).expect("a list")
    };
    assert!(told().is_empty(), "the list comes with the connection");

    let (room, mut host) = server.host(&ann, true);
    assert_eq!((host.role(), host.room.seats[0]), (Role::Host, Some(host.you)));
    let mut list = told();
    while list.is_empty() || list[0]["people"] == 0 {
        list = told();
    }
    assert_eq!((&list[0]["host"], &list[0]["players"], &list[0]["seats"]), (&json!("Ann"), &json!(1), &json!(4)));
    assert!(list[0].get("yours").is_none());
    assert!(!list[0].to_string().contains(host.play.as_deref().expect("a link")), "no invitation in it");
    assert_eq!(server.rooms(&ann)[0]["yours"], "host");

    // Bob asks to play, and gets the second controller.
    let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
    door.waits();
    let knock = host.answer(Some(Role::Player));
    assert_eq!((knock.name.as_str(), knock.wants), ("Bob", Role::Player));
    let player = door.welcomed();
    assert_eq!((player.role(), player.room.seats[1]), (Role::Player, Some(player.you)));
    assert!(player.play.is_none(), "the links are the host's");

    // Cat asks to watch.
    let mut door = server.at_door(&room, Some(&cat), "&wants=viewer").expect("the door");
    door.waits();
    assert_eq!(host.answer(Some(Role::Viewer)).wants, Role::Viewer);
    let mut viewer = door.welcomed();
    assert_eq!(viewer.role(), Role::Viewer);
    assert!(!viewer.room.seats.contains(&Some(viewer.you)));
    assert_eq!(server.rooms(&bob)[0]["viewers"], 1);

    // Dan is not let in, and does not ask again at once.
    let mut door = server.at_door(&room, Some(&dan), "&wants=player").expect("the door");
    door.waits();
    host.answer(None);
    assert_eq!(door.ends(), "The host said no this time.");
    let mut door = server.at_door(&room, Some(&dan), "&wants=viewer").expect("the door");
    assert!(door.ends().contains("You can ask again in"));

    // Each drives their own controller; a viewer drives none, on neither socket, whatever they say.
    let mut hosts_game = host.also(&server, "game");
    let mut players_game = player.also(&server, "game");
    let mut viewers_game = viewer.also(&server, "game");
    let mut viewers_stream = viewer.also(&server, "media");
    viewers_game.say(input(4));
    viewers_game.say(ToGame::Pointer { x: 1, y: 1, left: true, right: false, on_screen: true }.to_text());
    viewers_game.say(ToGame::Quit.to_text());
    viewers_game.say(ToGame::Ping { at: 7.0 }.to_text());
    viewers_stream.say("SETTINGS,{\"encoder\":\"x\"}".into());
    viewers_stream.say("kd,65".into());
    viewers_stream.say("START_VIDEO".into());
    viewer.ask(&ToRoom::Sit { seat: Some(2) });
    viewer.ask(&ToRoom::Kick { member: host.you });
    viewer.ask(&ToRoom::End);
    players_game.say(ToGame::Quit.to_text());
    players_game.say(input(2));
    hosts_game.say(input(1));
    wait("the viewer's ping", || server.heard("game").iter().any(|m| m.contains("\"ping\"")));
    wait("the stream", || server.heard("stream") == ["START_VIDEO"]);
    wait("the players", || pressed(&server, 1) == [0] && pressed(&server, 2) == [1]);
    assert!(pressed(&server, 4).is_empty(), "a viewer's input is refused");
    let heard = server.heard("game");
    assert!(!heard.iter().any(|m| m.contains("\"pointer\"") || m.contains("\"quit\"")), "{heard:?}");

    // The stream is not to be had around the room.
    let whole = server.ask(&ann.key, "GET", &format!("/api/rooms/{room}"), &Value::Null);
    assert_eq!(whole.0, 200, "{whole:?}");
    let stream = whole.1["stream"]["id"].clone();
    let around = format!("/api/streams/{}/game", stream.as_str().expect("an id"));
    assert!(server.socket(&around, Some(&bob)).is_err());

    // Bob's connection is lost: his seat is free, and he comes back without asking.
    drop((player, players_game));
    wait("his seat", || server.rooms(&cat)[0]["players"] == 1);
    assert_eq!(server.rooms(&bob)[0]["yours"], "player");
    let mut player = server.enter(&room, Some(&bob), "").expect("he is back");
    assert_eq!((player.role(), player.room.seats[1]), (Role::Player, Some(player.you)));

    // The host ends it.
    host.ask(&ToRoom::End);
    for socket in [&mut host.socket, &mut player.socket, &mut viewer.socket] {
        assert_eq!(socket.ends(), "Ann ended the room");
    }
    viewers_game.closes();
    viewers_stream.closes();
    while !told().is_empty() {}
    assert!(server.rooms(&ann).is_empty());
    wait("the game's end", || {
        server.ask(&ann.key, "GET", "/api/streams", &Value::Null).1.as_array().is_some_and(Vec::is_empty)
    });
}

#[test]
fn a_solo_room_is_only_its_hosts_and_its_links() {
    let server = Server::start("");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (room, mut host) = server.host(&ann, false);
    assert!(server.rooms(&bob).is_empty());
    assert_eq!(server.rooms(&ann).len(), 1, "its host can go back to it");
    assert!(server.at_door(&room, Some(&bob), "&wants=player").is_err(), "a room that no one told him of");
    assert!(server.at_door(&room, None, "").is_err());
    assert!(server.at_door(&room, None, "&invite=wrong").is_err());
    // A guest needs no profile.
    let link = host.play.clone().expect("a link");
    let mut guest = server.enter(&room, None, &format!("&invite={link}&name=Eve%0A")).expect("a guest");
    assert_eq!(guest.room.member(guest.you).map(|m| m.name.as_str()), Some("Eve"));
    let mut game = guest.also(&server, "game");

    // Sent away, they are out on every socket, and their link opens nothing.
    host.ask(&ToRoom::Kick { member: guest.you });
    assert_eq!(guest.socket.ends(), "The host removed you from the room");
    game.closes();
    let path = format!("/api/rooms/{room}/game?ticket={}", guest.ticket);
    assert!(server.socket(&path, None).is_err());
    assert!(server.at_door(&room, None, &format!("&invite={link}")).is_err());
    let new = host.socket.until(|m| if let FromRoom::Links { links } = m { Some(links.play) } else { None });
    // The new one lets Bob in; sent away, he stays out for a while with it.
    let mut player = server.enter(&room, Some(&bob), &format!("&invite={new}")).expect("Bob");
    host.ask(&ToRoom::Kick { member: player.you });
    player.socket.ends();
    let newer = host.socket.until(|m| if let FromRoom::Links { links } = m { Some(links.play) } else { None });
    let mut door = server.at_door(&room, Some(&bob), &format!("&invite={newer}")).expect("the door");
    assert!(door.ends().contains("removed you from this room"));
}

#[test]
fn a_host_who_does_not_answer_or_goes_away() {
    // A host has 5 seconds to answer, and 6 to come back, whether others are in it or not.
    let server = Server::start("5,0.3,0.3,6,10,25,6");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (room, mut host) = server.host(&ann, true);
    let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
    door.waits();
    assert_eq!(door.ends(), "Ann did not answer");
    host.knock();
    host.socket.until(|m| matches!(m, FromRoom::Knocks { knocks } if knocks.is_empty()).then_some(()));

    // A reload in time keeps the room, however often: each time away counts by itself.
    drop(host);
    std::thread::sleep(Duration::from_secs(4));
    let host = server.enter(&room, Some(&ann), "").expect("she is back");
    drop(host);
    std::thread::sleep(Duration::from_secs(4));
    let host = server.enter(&room, Some(&ann), "").expect("she is back again");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(server.rooms(&bob).len(), 1);

    // She goes for good while someone waits.
    drop(host);
    std::thread::sleep(Duration::from_millis(2500));
    let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
    door.waits();
    assert_eq!(door.ends(), "The host left the room");
    assert!(server.rooms(&ann).is_empty());

    // And one who never came to her own room does not leave it behind.
    let body = json!({ "game_id": server.game("One.nes"), "listed": true });
    assert_eq!(server.ask(&ann.key, "POST", "/api/rooms", &body).0, 201);
    assert_eq!(server.rooms(&bob).len(), 1);
    wait("the empty room's end", || server.rooms(&bob).is_empty());
}

/// What the game was asked by the room: to pause and to go on, in their order.
fn paused_and_resumed(server: &Server) -> Vec<String> {
    let calls = server.heard("game").into_iter().filter_map(|said| match serde_json::from_str(&said).ok()? {
        ToGame::Control { call, .. } => call["call"].as_str().map(str::to_owned),
        _ => None,
    });
    calls.collect()
}

fn hears(server: &Server, calls: &[&str]) {
    let end = Instant::now() + Duration::from_secs(20);
    while paused_and_resumed(server) != calls {
        assert!(Instant::now() < end, "not {calls:?}, but {:#?}", server.heard("game"));
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn streams(server: &Server, who: &Person) -> Vec<Value> {
    server.ask(&who.key, "GET", "/api/streams", &Value::Null).1.as_array().expect("a list").clone()
}

#[test]
fn a_host_who_was_alone_comes_back_to_the_game_where_it_was() {
    // Others would wait for her for a second, and her own game waits for a minute.
    let server = Server::start("60,60,60,1,10,25,60");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (room, host) = server.host(&ann, true);
    let stream = streams(&server, &ann)[0]["id"].clone();
    drop(host);
    hears(&server, &["pause"]);
    assert!(server.rooms(&bob).is_empty(), "nobody is in it");
    let hers = &server.rooms(&ann)[0];
    assert_eq!((&hers["yours"], &hers["paused"]), (&json!("host"), &json!(true)));
    std::thread::sleep(Duration::from_secs(2));

    let host = server.enter(&room, Some(&ann), "").expect("she is back");
    assert_eq!(paused_and_resumed(&server), ["pause", "resume"], "before she is in it");
    assert_eq!(streams(&server, &ann)[0]["id"], stream, "it is the same game");
    let seen = &server.rooms(&bob)[0];
    assert_eq!((&seen["id"], &seen["paused"]), (&json!(room), &json!(false)));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(server.rooms(&bob).len(), 1, "the time that she was away is over");

    // Once more, and this time her key is taken away meanwhile.
    drop(host);
    hears(&server, &["pause", "resume", "pause"]);
    let revoked = server.ask(&server.root, "DELETE", &format!("/api/server/keys/{}", ann.key_id), &Value::Null);
    assert_eq!(revoked.0, 200);
    let all = || server.ask(&server.root, "GET", "/api/streams", &Value::Null).1.as_array().map_or(0, Vec::len);
    wait("the end of her game", || all() == 0);
}

#[test]
fn a_paused_game_ends_when_its_host_does_not_come_back() {
    let server = Server::start("60,60,60,60,10,25,2");
    let ann = server.person("Ann");
    let (room, host) = server.host(&ann, true);
    drop(host);
    hears(&server, &["pause"]);
    wait("its end", || server.rooms(&ann).is_empty() && streams(&server, &ann).is_empty());
    assert!(server.enter_fails(&room, &ann), "the room is gone");
}

#[test]
fn a_host_who_leaves_ends_the_room_at_once() {
    let server = Server::start("60,60,60,60,10,25,60");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (_, mut host) = server.host(&ann, true);
    host.socket.0.close(None).expect("closed");
    wait("its end", || server.rooms(&ann).is_empty() && streams(&server, &ann).is_empty());

    // Also with others in it.
    let (room, mut host) = server.host(&ann, true);
    let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
    door.waits();
    host.answer(Some(Role::Player));
    let mut player = door.welcomed();
    host.socket.0.close(None).expect("closed");
    assert_eq!(player.socket.ends(), "The host left the room");
    assert!(paused_and_resumed(&server).is_empty());
}

#[test]
fn a_game_with_others_in_it_goes_on_for_a_while_without_its_host() {
    let server = Server::start("60,60,60,4,10,25,60");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let play_with_bob = || {
        let (room, mut host) = server.host(&ann, true);
        let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
        door.waits();
        host.answer(Some(Role::Player));
        (room, host, door.welcomed())
    };
    let (_, host, mut player) = play_with_bob();
    drop(host);
    assert_eq!(player.socket.ends(), "The host left the room");
    assert!(paused_and_resumed(&server).is_empty(), "he played on until then");

    // When he leaves too, nobody plays, and it waits for her.
    let (room, host, player) = play_with_bob();
    drop(host);
    drop(player);
    hears(&server, &["pause"]);
    std::thread::sleep(Duration::from_secs(5));
    server.enter(&room, Some(&ann), "").expect("she is back");
}

#[test]
fn a_room_that_ends_while_its_next_game_starts_leaves_no_game() {
    let server = Server::start("");
    let ann = server.person("Ann");
    let (_, mut host) = server.host(&ann, true);
    host.ask(&ToRoom::ChangeGame { game_id: server.game("Two Slow.nes") });
    host.socket.until(|m| matches!(m, FromRoom::State { room } if room.changing.is_some()).then_some(()));
    host.ask(&ToRoom::End);
    host.socket.ends();
    let streams = || server.ask(&ann.key, "GET", "/api/streams", &Value::Null).1.as_array().map_or(0, Vec::len);
    wait("the first game's end", || streams() == 0);
    // The next one was still starting.
    std::thread::sleep(Duration::from_millis(1500));
    wait("the next game's end", || streams() == 0);

    // In a room that goes on, the next game takes the last one's place.
    let (room, mut host) = server.host(&ann, true);
    host.ask(&ToRoom::ChangeGame { game_id: server.game("Two Slow.nes") });
    host.socket.until(|m| matches!(m, FromRoom::State { room } if room.game.generation == 2).then_some(()));
    wait("the last game's end", || streams() == 1);
    assert_eq!(server.rooms(&ann)[0]["id"], room.as_str());
    assert!(server.rooms(&ann)[0]["title"].as_str().is_some_and(|t| t.contains("Two")));
}

#[test]
fn someone_whose_profile_goes_is_in_no_room() {
    let server = Server::start("");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (room, mut host) = server.host(&ann, true);
    let mut door = server.at_door(&room, Some(&bob), "&wants=player").expect("the door");
    door.waits();
    host.answer(Some(Role::Player));
    let mut player = door.welcomed();
    let gone = |who: &Person| server.ask(&server.root, "DELETE", &format!("/api/server/profiles/{}", who.id), &Value::Null);
    gone(&bob);
    player.socket.closes();
    assert_eq!(server.rooms(&ann)[0]["people"], 1);
    gone(&ann);
    host.socket.ends();
}

#[test]
fn a_socket_that_shows_no_life_is_let_go() {
    // A sign of life is asked for every half a second, and missed after three.
    let server = Server::start("60,60,60,60,0.5,3");
    let [ann, bob] = ["Ann", "Bob"].map(|name| server.person(name));
    let (room, mut host) = server.host(&ann, true);
    let path = format!("/api/rooms/{room}/ws?wants=player");
    // Bob's device asks, and then hears and says nothing more, as when its network is gone.
    let mut dead = TcpStream::connect(&server.at).expect("the server");
    write!(
        dead,
        "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        bob.key
    )
    .expect("asked");
    let _ = dead.read(&mut [0; 64]).expect("an answer");
    host.answer(Some(Role::Player));
    let people = |n: usize| move |m| matches!(m, FromRoom::State { room } if room.members.len() == n).then_some(());
    host.socket.until(people(2));
    host.socket.until(people(1));
}
