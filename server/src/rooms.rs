//! **Rooms**: the people around a game that the server runs, and the game as each of them may
//! drive it.
//!
//! Every game that streams from the server is in a room (`forge_stream::room`). A room has a
//! host, whose profile started it and whose saves the game uses, and two links: one that lets
//! someone in to play, and one that lets them in to watch and chat. A listed room is also open to
//! every profile of the server, from the list of live rooms, as a player.
//!
//! Each person has a room socket (who is there, the seats, the chat, the game), and, with the
//! ticket that it gave them, the stream's socket and the game's. The game's is not passed through
//! as it comes: here each message is held to what its sender may do. A viewer drives nothing; a
//! player's controllers drive the seats they hold, in order (`RoomState::port_of`), and only
//! those; the menu's calls, the stream's size and the end of the game are the host's. The game
//! does not know the people: it hears four controllers, plugged in where a seat is held.
//!
//! The room outlives its games. The host changes the game: the new one is started, the seats and
//! the people stay, everyone opens the new game (its `generation`), and the last one is ended,
//! with its saves kept as when it is quit.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as AxumMsg, WebSocket};
use forge_stream::game::{FromGame, PLAYERS, ToGame};
use forge_stream::room::{
    FromRoom, Game, Knock, Line, Links, MAX_LINE, Member, Role, RoomState, ToRoom,
    decode_client_frame, prefix_sender,
};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::auth::{constant_time_eq, random_hex};
use crate::streams::{StreamSummary, Streams};

/// How many lines of chat a room keeps for those who come later.
const CHAT_KEPT: usize = 100;

/// What starts a game for a room: the game's id and the room's host, giving the new stream.
pub type Launcher = Arc<
    dyn Fn(String, Host) -> std::pin::Pin<Box<dyn Future<Output = Result<StreamSummary, String>> + Send>>
        + Send
        + Sync,
>;

/// The host of a room, as a game is started for them.
#[derive(Clone, Debug)]
pub struct Host {
    /// Their profile.
    pub profile_id: String,
    /// Their profile's name.
    pub name: String,
    /// The stream settings that they started the room with.
    pub stream_settings: serde_json::Map<String, serde_json::Value>,
}

impl Host {
    /// The encoder their stream settings start a game's stream in.
    #[must_use]
    pub fn encoder(&self) -> &'static str {
        forge_stream::caps::encoder_named(self.stream_settings.get("stream_encoder").and_then(|v| v.as_str()).unwrap_or(""))
    }
}

/// A room as the list of live rooms has it.
#[derive(Clone, Debug, Serialize)]
pub struct Listed {
    /// The room.
    pub id: String,
    /// Its game.
    pub title: String,
    /// The game's system.
    pub system: String,
    /// Its host's name.
    pub host: String,
    /// How many seats are held.
    pub players: usize,
    /// How many people are in it.
    pub people: usize,
    /// Whether every profile of the server sees it.
    pub listed: bool,
    /// Whether signed-in profiles may enter without host approval.
    pub open: bool,
}

/// Messages queued for one room socket: reliable JSON text, or bounded drop-on-behind media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Text(String),
    Binary(Vec<u8>),
}

/// How long a socket is silent before it is pinged: a proxy ends one that nothing goes over, many of
/// them after a minute.
pub const KEEP_OPEN: Duration = Duration::from_secs(25);

/// Maximum number of binary media frames buffered per recipient before dropping new frames.
const MEDIA_QUEUE: usize = 64;

struct OutQueue {
    items: Mutex<(VecDeque<Out>, usize)>,
    notify: Notify,
}

#[derive(Clone)]
struct Outbox(Arc<OutQueue>);

struct Inbox(Arc<OutQueue>);

fn outbox() -> (Outbox, Inbox) {
    let q = Arc::new(OutQueue { items: Mutex::new((VecDeque::new(), 0)), notify: Notify::new() });
    (Outbox(Arc::clone(&q)), Inbox(q))
}

impl Outbox {
    fn send_text(&self, text: String) {
        let mut g = self.0.items.lock().unwrap_or_else(PoisonError::into_inner);
        g.0.push_back(Out::Text(text));
        drop(g);
        self.0.notify.notify_one();
    }

    fn send_binary(&self, bytes: Vec<u8>) -> bool {
        let mut g = self.0.items.lock().unwrap_or_else(PoisonError::into_inner);
        if g.1 >= MEDIA_QUEUE {
            return false;
        }
        g.0.push_back(Out::Binary(bytes));
        g.1 += 1;
        drop(g);
        self.0.notify.notify_one();
        true
    }
}

impl Inbox {
    async fn next(&self) -> Out {
        loop {
            let notified = self.0.notify.notified();
            if let Some(item) = self.try_next() {
                return item;
            }
            notified.await;
        }
    }

    fn try_next(&self) -> Option<Out> {
        let mut g = self.0.items.lock().unwrap_or_else(PoisonError::into_inner);
        let item = g.0.pop_front()?;
        if matches!(item, Out::Binary(_)) {
            g.1 = g.1.saturating_sub(1);
        }
        Some(item)
    }
}

struct Person {
    member: Member,
    ticket: String,
    out: Outbox,
}

struct PendingKnock {
    knock: Knock,
    profile_id: String,
    reply: oneshot::Sender<Result<Role, String>>,
}

/// How long a denied profile waits before knocking on the same room again.
const DENY_COOLDOWN: Duration = Duration::from_secs(15);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

struct Inner {
    state: RoomState,
    stream: StreamSummary,
    people: Vec<Person>,
    knocks: Vec<PendingKnock>,
    denied_until: HashMap<String, Instant>,
    chat: VecDeque<Line>,
    next_id: u32,
    next_knock: u64,
    next_line: u64,
    listed: bool,
    open: bool,
    ended: bool,
}

/// One room.
pub struct Room {
    /// Its id.
    pub id: String,
    /// Who started it.
    pub host: Host,
    play: String,
    watch: String,
    inner: Mutex<Inner>,
}

/// Who someone is as they come in.
pub enum Coming {
    /// The host's profile.
    Host,
    /// By the link to play, or as a profile of the server to a listed room.
    Player,
    /// By the link to watch.
    Viewer,
}

impl Room {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who an invitation lets in.
    #[must_use]
    pub fn invited(&self, token: &str) -> Option<Coming> {
        if constant_time_eq(token.as_bytes(), self.play.as_bytes()) {
            Some(Coming::Player)
        } else if constant_time_eq(token.as_bytes(), self.watch.as_bytes()) {
            Some(Coming::Viewer)
        } else {
            None
        }
    }

    /// Its links' tokens, for its host.
    #[must_use]
    pub fn links(&self) -> Links {
        Links { play: self.play.clone(), watch: self.watch.clone() }
    }

    /// Whether every profile of the server may come in, as a player.
    #[allow(dead_code)]
    #[must_use]
    pub fn listed(&self) -> bool {
        self.lock().listed
    }

    /// Whether signed-in profiles enter immediately without waiting for host approval.
    #[must_use]
    pub fn open(&self) -> bool {
        self.lock().open
    }

    /// Someone in it, by the ticket that it gave them.
    #[must_use]
    pub fn ticketed(&self, ticket: &str) -> Option<Member> {
        let inner = self.lock();
        let person = inner.people.iter().find(|p| constant_time_eq(p.ticket.as_bytes(), ticket.as_bytes()))?;
        Some(person.member.clone())
    }

    /// The socket of the game that it plays now.
    #[must_use]
    pub fn socket(&self, streams: &Streams) -> Option<PathBuf> {
        streams.socket_of(&self.lock().stream.id)
    }

    /// The stream that it plays now.
    #[must_use]
    pub fn stream(&self) -> StreamSummary {
        self.lock().stream.clone()
    }

    fn summary(&self) -> Listed {
        let inner = self.lock();
        Listed {
            id: self.id.clone(),
            title: inner.state.game.title.clone(),
            system: inner.state.game.system.clone(),
            host: self.host.name.clone(),
            players: inner.state.seats.iter().filter(|s| s.is_some()).count(),
            people: inner.people.len(),
            listed: inner.listed,
            open: inner.open,
        }
    }

    fn knocks_message(inner: &Inner) -> FromRoom {
        FromRoom::Knocks { knocks: inner.knocks.iter().map(|k| k.knock.clone()).collect() }
    }

    fn send_knocks(inner: &Inner) {
        let text = Self::knocks_message(inner).to_text();
        for person in &inner.people {
            if person.member.role == Role::Host {
                person.out.send_text(text.clone());
            }
        }
    }

    fn broadcast(inner: &Inner, message: &FromRoom) {
        let text = message.to_text();
        for person in &inner.people {
            person.out.send_text(text.clone());
        }
    }

    /// Relays a validated client binary media frame to all other room members, prefixing the
    /// server-assigned sender member id. Slow clients drop new binary frames instead of stalling
    /// the room. Host, Player, and Viewer are all allowed to send mic/cam within the size cap.
    pub fn relay_media(&self, sender: u32, frame: &[u8]) -> bool {
        if decode_client_frame(frame).is_none() {
            return false;
        }
        let inner = self.lock();
        if !inner.people.iter().any(|p| p.member.id == sender) {
            return false;
        }
        let packet = prefix_sender(sender, frame);
        for person in &inner.people {
            if person.member.id != sender {
                let _ = person.out.send_binary(packet.clone());
            }
        }
        true
    }

    fn changed(inner: &mut Inner) {
        inner.state.members = inner.people.iter().map(|p| p.member.clone()).collect();
        let room = inner.state.clone();
        Self::broadcast(inner, &FromRoom::State { room });
    }

    /// The host changed the stream's encoder: everyone sees who cannot decode it.
    pub fn set_encoder(&self, encoder: &str) {
        let mut inner = self.lock();
        if inner.state.encoder.as_deref() != Some(encoder) {
            inner.state.encoder = Some(encoder.to_owned());
            Self::changed(&mut inner);
        }
    }

    fn notice(inner: &Inner, text: impl Into<String>) {
        Self::broadcast(inner, &FromRoom::Notice { text: text.into() });
    }

    /// Lets someone in: their member, their ticket, and what the room says to them, beginning
    /// with its welcome.
    ///
    /// # Errors
    /// The room ended, or no ticket could be made.
    pub fn join(
        &self,
        name: &str,
        coming: Coming,
        client: &str,
    ) -> Result<(u32, Inbox), String> {
        let ticket = random_hex(16)?;
        let mut inner = self.lock();
        if inner.ended {
            return Err("the room ended".into());
        }
        let id = inner.next_id;
        inner.next_id += 1;
        let role = match coming {
            Coming::Host => Role::Host,
            Coming::Player => Role::Player,
            Coming::Viewer => Role::Viewer,
        };
        let mut name: String = name.trim().chars().take(32).collect();
        if name.is_empty() {
            name = format!("Guest {id}");
        }
        let member = Member {
            id,
            name,
            role,
            client: client.chars().take(8).collect(),
            plays: None,
            camera: false,
            mic: false,
        };
        let (out, rx) = outbox();
        let host_seated = inner.state.seats.iter().flatten().any(|held| {
            inner.people.iter().any(|p| p.member.id == *held && p.member.role == Role::Host)
        });
        let seat = match role {
            Role::Host if !host_seated => inner.state.free_seat(),
            Role::Player => inner.state.free_seat(),
            Role::Host | Role::Viewer => None,
        };
        if let Some(seat) = seat {
            inner.state.seats[seat] = Some(id);
        }
        let joined = format!("{} has joined the room.", member.name);
        inner.people.push(Person { member, ticket: ticket.clone(), out: out.clone() });
        inner.state.members = inner.people.iter().map(|p| p.member.clone()).collect();
        let links = (role == Role::Host)
            .then(|| Links { play: self.play.clone(), watch: self.watch.clone() });
        let welcome = FromRoom::Welcome {
            you: id,
            ticket,
            room: inner.state.clone(),
            links,
            chat: inner.chat.iter().cloned().collect(),
        };
        out.send_text(welcome.to_text());
        if role == Role::Host {
            out.send_text(Self::knocks_message(&inner).to_text());
        }
        Self::changed(&mut inner);
        Self::notice(&inner, joined);
        Ok((id, rx))
    }

    /// Requests admission for a signed-in profile. Returns the knock id and a channel that
    /// resolves to the approved role or a denial reason.
    pub fn knock(
        &self,
        profile_id: &str,
        name: &str,
        wants: Role,
    ) -> Result<(String, oneshot::Receiver<Result<Role, String>>), String> {
        let mut inner = self.lock();
        if inner.ended {
            return Err("The room ended".into());
        }
        let now = Instant::now();
        inner.denied_until.retain(|_, until| *until > now);
        if inner.denied_until.contains_key(profile_id) {
            return Err("Your request was denied. Try again shortly.".into());
        }
        if inner.knocks.iter().any(|k| k.profile_id == profile_id) {
            return Err("You already have a pending request for this room.".into());
        }
        let id = format!("k{}", inner.next_knock);
        inner.next_knock += 1;
        let clean_name: String = name.trim().chars().take(32).collect();
        let display_name = if clean_name.is_empty() { format!("User {}", inner.next_knock) } else { clean_name };
        let wants = match wants {
            Role::Player => Role::Player,
            Role::Host | Role::Viewer => Role::Viewer,
        };
        let (tx, rx) = oneshot::channel();
        inner.knocks.push(PendingKnock {
            knock: Knock { id: id.clone(), name: display_name, wants, since: now_ms() },
            profile_id: profile_id.to_owned(),
            reply: tx,
        });
        Self::send_knocks(&inner);
        Ok((id, rx))
    }

    /// Removes a pending knock if the knocker disconnected before the host answered.
    pub fn cancel_knock(&self, knock_id: &str) {
        let mut inner = self.lock();
        if let Some(at) = inner.knocks.iter().position(|k| k.knock.id == knock_id) {
            inner.knocks.remove(at);
            Self::send_knocks(&inner);
        }
    }

    /// Whether its host is in it.
    pub fn host_here(&self) -> bool {
        self.lock().people.iter().any(|p| p.member.role == Role::Host)
    }

    /// Someone left: their seats are free again.
    pub fn leave(&self, id: u32) {
        let mut inner = self.lock();
        let Some(at) = inner.people.iter().position(|p| p.member.id == id) else { return };
        let person = inner.people.remove(at);
        let freed = inner.state.seats_of(id);
        for seat in &mut inner.state.seats {
            if *seat == Some(id) {
                *seat = None;
            }
        }
        if inner.state.speaker == Some(id) {
            inner.state.speaker = None;
        }
        Self::changed(&mut inner);
        Self::notice(&inner, format!("{} has left the room.", person.member.name));
        if !freed.is_empty() {
            let name = &person.member.name;
            Self::notice(&inner, format!("{name} disconnected and was unassigned from {}.", gamepads(&freed)));
        }
    }

    /// What someone asks of the room. A game to change to is given back, for the caller to start.
    pub fn hear(&self, id: u32, ask: ToRoom) -> Option<String> {
        let mut inner = self.lock();
        let Some(me) = inner.people.iter().find(|p| p.member.id == id).map(|p| p.member.clone()) else {
            return None;
        };
        if ask.host_only() && me.role != Role::Host {
            return None;
        }
        match ask {
            ToRoom::Chat { text, reply_to } => {
                let text: String = text.trim().chars().take(MAX_LINE).collect();
                if text.is_empty() {
                    return None;
                }
                let reply_to = reply_to.filter(|r| inner.chat.iter().any(|l| l.id == *r));
                let at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                let line = Line { id: inner.next_line, at, from: id, name: me.name, text, reply_to };
                inner.next_line += 1;
                inner.chat.push_back(line.clone());
                while inner.chat.len() > CHAT_KEPT {
                    inner.chat.pop_front();
                }
                Self::broadcast(&inner, &FromRoom::Chat(line));
            }
            ToRoom::Name { name } => {
                let name: String = name.trim().chars().take(32).collect();
                if let (false, Some(person)) =
                    (name.is_empty(), inner.people.iter_mut().find(|p| p.member.id == id))
                {
                    let old = std::mem::replace(&mut person.member.name, name.clone());
                    Self::changed(&mut inner);
                    if old != name {
                        Self::notice(&inner, format!("{old} is now known as {name}."));
                    }
                }
            }
            ToRoom::Sit { seat } => {
                if me.role == Role::Viewer {
                    return None;
                }
                if let Some(seat) = seat.filter(|&s| s < PLAYERS) {
                    if inner.state.seats[seat].is_some() {
                        return None;
                    }
                    inner.state.seats[seat] = Some(id);
                } else {
                    for held in &mut inner.state.seats {
                        if *held == Some(id) {
                            *held = None;
                        }
                    }
                }
                Self::changed(&mut inner);
            }
            ToRoom::Seat { member, seat } => {
                let Some(target) = inner.people.iter().find(|p| p.member.id == member) else {
                    return None;
                };
                if target.member.role == Role::Viewer && seat.is_some() {
                    return None;
                }
                let name = target.member.name.clone();
                match seat.filter(|&s| s < PLAYERS) {
                    Some(seat) => {
                        if inner.state.seats[seat] == Some(member) {
                            return None;
                        }
                        inner.state.seats[seat] = Some(member);
                        Self::changed(&mut inner);
                        Self::notice(&inner, format!("Gamepad {} was assigned to {name}.", seat + 1));
                    }
                    None => {
                        let freed = inner.state.seats_of(member);
                        for held in &mut inner.state.seats {
                            if *held == Some(member) {
                                *held = None;
                            }
                        }
                        Self::changed(&mut inner);
                        if !freed.is_empty() {
                            Self::notice(&inner, format!("{name} was unassigned from {}.", gamepads(&freed)));
                        }
                    }
                }
            }
            ToRoom::Decodes { plays } => {
                let plays: Vec<String> =
                    plays.iter().take(8).map(|p| forge_stream::caps::encoder_named(p).to_owned()).collect();
                if let Some(person) = inner.people.iter_mut().find(|p| p.member.id == id)
                    && person.member.plays.as_ref() != Some(&plays)
                {
                    person.member.plays = Some(plays);
                    Self::changed(&mut inner);
                }
            }
            ToRoom::Theme { lines } => {
                let lines: String = lines.chars().take(4096).collect();
                if inner.state.theme.as_deref() != Some(lines.as_str()) {
                    inner.state.theme = Some(lines);
                    Self::changed(&mut inner);
                }
            }
            ToRoom::Release { seat } => {
                let Some(holder) = inner.state.seats.get(seat).copied().flatten() else { return None };
                inner.state.seats[seat] = None;
                let name = inner.people.iter().find(|p| p.member.id == holder).map(|p| p.member.name.clone());
                Self::changed(&mut inner);
                if let Some(name) = name {
                    Self::notice(&inner, format!("{name} was unassigned from Gamepad {}.", seat + 1));
                }
            }
            ToRoom::Speaker { member } => {
                if member.is_some_and(|m| inner.state.member(m).is_none()) || inner.state.speaker == member {
                    return None;
                }
                inner.state.speaker = member;
                Self::changed(&mut inner);
            }
            ToRoom::Kick { member } => {
                if member == id {
                    return None;
                }
                drop(inner);
                self.leave(member);
            }
            ToRoom::ChangeGame { game_id } => {
                if inner.state.changing.is_some() {
                    return None;
                }
                inner.state.changing = Some(game_id.clone());
                Self::changed(&mut inner);
                return Some(game_id);
            }
            ToRoom::Admit { knock, role } => {
                let Some(at) = inner.knocks.iter().position(|k| k.knock.id == knock) else {
                    return None;
                };
                let pending = inner.knocks.remove(at);
                match role {
                    Some(r) => {
                        let admitted = match r {
                            Role::Host | Role::Player => Role::Player,
                            Role::Viewer => Role::Viewer,
                        };
                        let _ = pending.reply.send(Ok(admitted));
                    }
                    None => {
                        inner.denied_until.insert(pending.profile_id, Instant::now() + DENY_COOLDOWN);
                        let _ = pending.reply.send(Err("The host denied your request to join.".into()));
                    }
                }
                Self::send_knocks(&inner);
            }
            ToRoom::Media { camera, mic } => {
                if let Some(person) = inner.people.iter_mut().find(|p| p.member.id == id)
                    && (person.member.camera != camera || person.member.mic != mic)
                {
                    person.member.camera = camera;
                    person.member.mic = mic;
                    Self::changed(&mut inner);
                }
            }
            ToRoom::End => {
                inner.ended = true;
                Self::broadcast(&inner, &FromRoom::Ended { reason: format!("{} ended the room", me.name) });
            }
        }
        None
    }

    /// Which controller ports have someone in them now.
    fn plugged(&self) -> [bool; PLAYERS] {
        self.lock().state.plugged()
    }
}

/// How long a room waits for its host to come back before it ends.
const HOST_GRACE: std::time::Duration = std::time::Duration::from_secs(20);

/// Seats in words: "Gamepad 2", "Gamepads 1, 2 and 3".
fn gamepads(seats: &[usize]) -> String {
    let numbers: Vec<String> = seats.iter().map(|s| (s + 1).to_string()).collect();
    match numbers.as_slice() {
        [one] => format!("Gamepad {one}"),
        [rest @ .., last] => format!("Gamepads {} and {last}", rest.join(", ")),
        [] => String::new(),
    }
}

/// Every room of the server.
pub struct Rooms {
    rooms: Mutex<HashMap<String, Arc<Room>>>,
    streams: Arc<Streams>,
    launcher: Launcher,
}

impl Rooms {
    /// No rooms yet.
    #[must_use]
    pub fn new(streams: Arc<Streams>, launcher: Launcher) -> Arc<Self> {
        Arc::new(Self { rooms: Mutex::new(HashMap::new()), streams, launcher })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Room>>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A room, by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<Room>> {
        self.lock().get(id).cloned()
    }

    /// Opens a room around a stream that was started for its host.
    ///
    /// # Errors
    /// Its links could not be made.
    pub fn open(
        &self,
        stream: StreamSummary,
        host: Host,
        listed: bool,
        open: bool,
        game_id: &str,
    ) -> Result<Arc<Room>, String> {
        let id = random_hex(8)?;
        let state = RoomState {
            id: id.clone(),
            game: Game {
                id: game_id.to_owned(),
                title: stream.title.clone(),
                system: stream.system.clone(),
                generation: 1,
            },
            listed,
            encoder: Some(host.encoder().to_owned()),
            speaker: None,
            ..RoomState::default()
        };
        let room = Arc::new(Room {
            id: id.clone(),
            host,
            play: random_hex(16)?,
            watch: random_hex(16)?,
            inner: Mutex::new(Inner {
                state,
                stream,
                people: Vec::new(),
                knocks: Vec::new(),
                denied_until: HashMap::new(),
                chat: VecDeque::new(),
                next_id: 1,
                next_knock: 1,
                next_line: 1,
                listed,
                open,
                ended: false,
            }),
        });
        self.lock().insert(id, Arc::clone(&room));
        Ok(room)
    }

    /// Whether an active room is playing this stream right now.
    #[cfg(test)]
    #[must_use]
    pub fn owns_stream(&self, stream_id: &str) -> bool {
        self.lock().values().any(|r| r.lock().stream.id == stream_id)
    }

    /// All active rooms visible to signed-in profiles so users can join open rooms or knock on
    /// others for host approval. No invite tokens are included.
    #[must_use]
    pub fn listed_for(&self, _profile_id: &str) -> Vec<Listed> {
        self.lock().values().map(|r| r.summary()).collect()
    }

    /// What someone asks of a room, with the game changes that it starts.
    pub fn hear(self: &Arc<Self>, room: &Arc<Room>, id: u32, ask: ToRoom) {
        let ending = matches!(ask, ToRoom::End);
        let seats = matches!(ask, ToRoom::Sit { .. } | ToRoom::Seat { .. } | ToRoom::Release { .. } | ToRoom::Kick { .. });
        if let Some(game_id) = room.hear(id, ask) {
            self.change_game(room, game_id);
        }
        if seats {
            self.plug(room);
        }
        if ending {
            self.end(room);
        }
    }

    /// Someone left a room.
    pub fn leave(self: &Arc<Self>, room: &Arc<Room>, id: u32) {
        room.leave(id);
        self.plug(room);
        if room.host_here() {
            return;
        }
        // The host's page closed or lost its connection: a reload comes back in time, and a room
        // whose host is gone for good ends, with its game, rather than running on with nobody to
        // end it.
        let (rooms, room) = (Arc::clone(self), Arc::clone(room));
        tokio::spawn(async move {
            tokio::time::sleep(HOST_GRACE).await;
            if !room.host_here() && !room.lock().ended {
                rooms.end_because(&room, "The host left the room");
            }
        });
    }

    /// Tells the game which controllers are plugged in: where a seat is held.
    pub fn plug(&self, room: &Arc<Room>) {
        let Some(socket) = room.socket(&self.streams) else { return };
        let players = room.plugged();
        tokio::spawn(async move {
            let Ok(unix) = tokio::net::UnixStream::connect(&socket).await else { return };
            let Ok((mut ws, _)) = tokio_tungstenite::client_async("ws://localhost/api/game", unix).await else {
                return;
            };
            let _ = ws.send(TungMsg::Text(ToGame::Plug { players }.to_text().into())).await;
            let _ = ws.close(None).await;
        });
    }

    fn change_game(self: &Arc<Self>, room: &Arc<Room>, game_id: String) {
        let this = Arc::clone(self);
        let room = Arc::clone(room);
        tokio::spawn(async move {
            let started = (this.launcher)(game_id.clone(), room.host.clone()).await;
            let old = {
                let mut inner = room.lock();
                inner.state.changing = None;
                match started {
                    Ok(stream) => {
                        inner.state.game = Game {
                            id: game_id,
                            title: stream.title.clone(),
                            system: stream.system.clone(),
                            generation: inner.state.game.generation + 1,
                        };
                        // The new game's stream starts with the host's settings again.
                        inner.state.encoder = Some(room.host.encoder().to_owned());
                        let old = std::mem::replace(&mut inner.stream, stream);
                        Room::changed(&mut inner);
                        Some(old)
                    }
                    Err(why) => {
                        Room::changed(&mut inner);
                        Room::notice(&inner, format!("The game did not start: {why}"));
                        None
                    }
                }
            };
            if let Some(old) = old {
                let _ = this.streams.stop(&old.id, &old.host_profile_id, true);
                this.plug(&room);
            }
        });
    }

    /// Ends a room and its game.
    pub fn end(&self, room: &Arc<Room>) {
        self.end_because(room, "The host ended the room");
    }

    /// Ends a room and its game, telling everyone in it why.
    pub fn end_because(&self, room: &Arc<Room>, reason: &str) {
        eprintln!("room {} ends: {reason}", room.id);
        let stream = {
            let mut inner = room.lock();
            if !inner.ended {
                inner.ended = true;
                Room::broadcast(&inner, &FromRoom::Ended { reason: reason.into() });
            }
            inner.people.clear();
            for pending in inner.knocks.drain(..) {
                let _ = pending.reply.send(Err(reason.to_owned()));
            }
            inner.stream.clone()
        };
        let _ = self.streams.stop(&stream.id, &stream.host_profile_id, true);
        self.lock().remove(&room.id);
    }

    /// Ends the rooms that a profile hosts.
    pub fn end_of(&self, profile_id: &str, reason: &str) {
        let theirs: Vec<Arc<Room>> =
            self.lock().values().filter(|r| r.host.profile_id == profile_id).cloned().collect();
        for room in theirs {
            self.end_because(&room, reason);
        }
    }

    /// Ends the rooms whose game ended by itself (it was quit, or it stopped), unless another
    /// game is being started in their place.
    pub fn sweep(&self) {
        let gone: Vec<Arc<Room>> = self
            .lock()
            .values()
            .filter(|r| {
                let inner = r.lock();
                inner.state.changing.is_none() && self.streams.socket_of(&inner.stream.id).is_none()
            })
            .cloned()
            .collect();
        for room in gone {
            {
                let mut inner = room.lock();
                inner.ended = true;
                Room::broadcast(&inner, &FromRoom::Ended { reason: "The game ended".into() });
                inner.people.clear();
                for pending in inner.knocks.drain(..) {
                    let _ = pending.reply.send(Err("The game ended".into()));
                }
            }
            self.lock().remove(&room.id);
        }
    }
}

/// Holds a signed-in user's socket in the waiting state until the host approves or denies their
/// knock, or until the user disconnects. Approval seamlessly hands the socket off to
/// [`room_socket`].
pub async fn knock_socket(
    rooms: Arc<Rooms>,
    room: Arc<Room>,
    mut socket: WebSocket,
    profile_id: String,
    name: String,
    wants: Role,
    client: String,
) {
    let (knock_id, mut rx) = match room.knock(&profile_id, &name, wants) {
        Ok(k) => k,
        Err(reason) => {
            let ended = FromRoom::Ended { reason };
            let _ = socket.send(AxumMsg::Text(ended.to_text().into())).await;
            let _ = socket.close().await;
            return;
        }
    };
    let knocking = Knocking { room: Arc::clone(&room), id: knock_id };
    let waiting = FromRoom::Waiting { text: "Waiting for the host to approve your request...".into() };
    if socket.send(AxumMsg::Text(waiting.to_text().into())).await.is_err() {
        return;
    }
    let (mut sink, mut stream) = socket.split();
    let decision = loop {
        tokio::select! {
            () = tokio::time::sleep(KEEP_OPEN) => {
                if sink.send(AxumMsg::Ping(Vec::new().into())).await.is_err() {
                    break None;
                }
            }
            res = &mut rx => break Some(res),
            msg = stream.next() => match msg {
                Some(Ok(AxumMsg::Close(_))) | Some(Err(_)) | None => break None,
                Some(Ok(_)) => {}
            }
        }
    };
    drop(knocking);
    match decision {
        Some(Ok(Ok(role))) => {
            let coming = match role {
                Role::Host | Role::Player => Coming::Player,
                Role::Viewer => Coming::Viewer,
            };
            if let Ok(reunited) = sink.reunite(stream) {
                room_socket(rooms, room, reunited, name, coming, client).await;
            }
        }
        Some(Ok(Err(reason))) => {
            let ended = FromRoom::Ended { reason };
            let _ = sink.send(AxumMsg::Text(ended.to_text().into())).await;
            let _ = sink.close().await;
        }
        Some(Err(_)) => {
            let ended = FromRoom::Ended { reason: "The room ended".into() };
            let _ = sink.send(AxumMsg::Text(ended.to_text().into())).await;
            let _ = sink.close().await;
        }
        None => {}
    }
}

/// Runs someone's room socket: what the room says goes out, and what they ask comes in.
pub async fn room_socket(rooms: Arc<Rooms>, room: Arc<Room>, socket: WebSocket, name: String, coming: Coming, client: String) {
    let Ok((id, rx)) = room.join(&name, coming, &client) else { return };
    rooms.plug(&room);
    let (mut sink, mut stream) = socket.split();
    let mut here = Here { rooms, room, id, writer: None };
    here.writer = Some(tokio::spawn(async move {
        loop {
            let sent = match tokio::time::timeout(KEEP_OPEN, rx.next()).await {
                Ok(Out::Text(text)) => sink.send(AxumMsg::Text(text.into())).await,
                Ok(Out::Binary(bytes)) => sink.send(AxumMsg::Binary(bytes.into())).await,
                Err(_) => sink.send(AxumMsg::Ping(Vec::new().into())).await,
            };
            if sent.is_err() {
                break;
            }
        }
    }));
    let (rooms, room) = (&here.rooms, &here.room);
    while let Some(Ok(message)) = stream.next().await {
        match message {
            AxumMsg::Text(text) => {
                if let Some(ask) = ToRoom::parse(text.as_str()) {
                    rooms.hear(room, id, ask);
                }
            }
            AxumMsg::Binary(bytes) => {
                let _ = room.relay_media(id, &bytes);
            }
            AxumMsg::Close(_) => break,
            _ => {}
        }
        if room.lock().people.iter().all(|p| p.member.id != id) {
            break;
        }
    }
}

/// Someone whose room socket is open. They leave the room with it, however it ends.
struct Here {
    rooms: Arc<Rooms>,
    room: Arc<Room>,
    id: u32,
    writer: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Here {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer {
            writer.abort();
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            self.rooms.leave(&self.room, self.id);
        }
    }
}

/// A knock that waits for its answer. It is taken back with its socket.
struct Knocking {
    room: Arc<Room>,
    id: String,
}

impl Drop for Knocking {
    fn drop(&mut self) {
        self.room.cancel_knock(&self.id);
    }
}

/// What a message to the game becomes from someone: it is held to what they may do, and a
/// controller is moved to the seat that it drives.
fn admit(state: &RoomState, member: &Member, message: ToGame) -> Option<ToGame> {
    let host = member.role == Role::Host;
    match message {
        ToGame::Input { player, buttons, axes, pressure } => {
            let port = state.port_of(member.id, player)?;
            Some(ToGame::Input { player: port, buttons, axes, pressure })
        }
        ToGame::Pointer { .. } | ToGame::Keys { .. } => {
            (host || !state.seats_of(member.id).is_empty()).then_some(message)
        }
        ToGame::Plug { .. } => None,
        ToGame::Stats { .. } | ToGame::Ping { .. } => Some(message),
        ToGame::Control { .. }
        | ToGame::Scale { .. }
        | ToGame::View { .. }
        | ToGame::Bitrate { .. }
        | ToGame::Stream { .. }
        | ToGame::Quit => {
            host.then_some(message)
        }
    }
}

/// What the game says, as someone hears it: rumble is for the controller that drives the seat.
fn told(state: &RoomState, member: &Member, message: FromGame) -> Option<FromGame> {
    match message {
        FromGame::Rumble { player, low, high } => {
            let local = state.seats_of(member.id).iter().position(|&seat| seat == player)?;
            Some(FromGame::Rumble { player: local, low, high })
        }
        other => Some(other),
    }
}

/// Runs someone's game socket for a room: each message both ways is held to what they may do
/// ([`admit`], [`told`]).
pub async fn game_socket(room: Arc<Room>, member: Member, client: WebSocket, socket: PathBuf) {
    let Ok(unix) = tokio::net::UnixStream::connect(&socket).await else { return };
    let Ok((upstream, _)) = tokio_tungstenite::client_async("ws://localhost/api/game", unix).await else {
        return;
    };
    let (mut c_sink, mut c_stream) = client.split();
    let (mut u_sink, mut u_stream) = upstream.split();
    let state = || room.lock().state.clone();
    let up = async {
        while let Some(Ok(message)) = c_stream.next().await {
            let AxumMsg::Text(text) = message else {
                if matches!(message, AxumMsg::Close(_)) {
                    break;
                }
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<ToGame>(text.as_str()) else { continue };
            if member.role == Role::Host
                && let ToGame::Stream { id, value } = &parsed
                && id == "stream_encoder"
            {
                room.set_encoder(forge_stream::caps::encoder_named(value));
            }
            if let Some(allowed) = admit(&state(), &member, parsed)
                && u_sink.send(TungMsg::Text(allowed.to_text().into())).await.is_err()
            {
                break;
            }
        }
    };
    let down = async {
        loop {
            let message = match tokio::time::timeout(KEEP_OPEN, u_stream.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(_) => break,
                Err(_) => {
                    if c_sink.send(AxumMsg::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
            let TungMsg::Text(text) = message else {
                if matches!(message, TungMsg::Close(_)) {
                    break;
                }
                continue;
            };
            let out = match FromGame::parse(text.as_str()) {
                Some(parsed) => match told(&state(), &member, parsed) {
                    Some(said) => said.to_text(),
                    None => continue,
                },
                None => text.to_string(),
            };
            if c_sink.send(AxumMsg::Text(out.into())).await.is_err() {
                break;
            }
        }
        let _ = c_sink.close().await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: u32, role: Role) -> Member {
        Member {
            id,
            name: format!("m{id}"),
            role,
            client: "web".into(),
            plays: None,
            camera: false,
            mic: false,
        }
    }

    fn state() -> RoomState {
        RoomState {
            seats: [Some(1), Some(2), Some(1), None],
            members: vec![member(1, Role::Host), member(2, Role::Player), member(3, Role::Viewer)],
            ..RoomState::default()
        }
    }

    fn input(player: usize) -> ToGame {
        ToGame::Input { player, buttons: 1, axes: [0; 4], pressure: Vec::new() }
    }

    #[test]
    fn a_players_controller_drives_their_seat_and_no_other() {
        let state = state();
        let guest = member(2, Role::Player);
        assert!(matches!(admit(&state, &guest, input(0)), Some(ToGame::Input { player: 1, .. })));
        assert_eq!(admit(&state, &guest, input(1)), None, "a second pad has no seat");
        let host = member(1, Role::Host);
        assert!(matches!(admit(&state, &host, input(1)), Some(ToGame::Input { player: 2, .. })));
    }

    #[test]
    fn a_viewer_drives_nothing_and_only_the_host_runs_the_game() {
        let state = state();
        let viewer = member(3, Role::Viewer);
        assert_eq!(admit(&state, &viewer, input(0)), None);
        let pointer = ToGame::Pointer { x: 1, y: 1, left: true, right: false, on_screen: true };
        assert_eq!(admit(&state, &viewer, pointer.clone()), None);
        let guest = member(2, Role::Player);
        assert!(admit(&state, &guest, pointer).is_some());
        assert_eq!(admit(&state, &guest, ToGame::Quit), None);
        let view = ToGame::View { width: 10, height: 10, pixel_ratio: 1.0 };
        assert_eq!(admit(&state, &guest, view.clone()), None, "the stream is sized for the host");
        assert!(admit(&state, &member(1, Role::Host), view).is_some());
        let plug = ToGame::Plug { players: [true; 4] };
        assert_eq!(admit(&state, &member(1, Role::Host), plug), None, "the room plugs them");
    }

    #[test]
    fn rumble_reaches_the_controller_of_its_seat() {
        let state = state();
        let rumble = |player| FromGame::Rumble { player, low: 1.0, high: 0.0 };
        let host = member(1, Role::Host);
        assert_eq!(told(&state, &host, rumble(2)), Some(rumble(1)));
        assert_eq!(told(&state, &member(2, Role::Player), rumble(2)), None);
    }

    #[test]
    fn owns_stream_tracks_open_and_ended_rooms() {
        let dir = tempfile::tempdir().expect("tempdir");
        let streams = Streams::new(
            dir.path().to_path_buf(),
            Arc::new(|_, _, _, _, _| {}),
            Arc::new(|| {}),
        );
        let rooms = Rooms::new(streams, Arc::new(|_, _| Box::pin(async { Err("unused".into()) })));
        let stream = StreamSummary {
            id: "s1".into(),
            game_id: "g1".into(),
            title: "Game".into(),
            system: "nes".into(),
            emulator_id: "e1".into(),
            host_profile_id: "host".into(),
            host_profile_name: "Host".into(),
            multiplayer: true,
            use_cpu: true,
            started_at: 0,
            width: 640,
            height: 480,
            encoder: "x264".into(),
            hardware: false,
            zero_copy: false,
        };
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let room = rooms.open(stream, host, true, false, "g1").expect("open room");
        assert!(rooms.owns_stream("s1"));
        assert!(!rooms.owns_stream("other"));
        rooms.end(&room);
        assert!(!rooms.owns_stream("s1"));
    }

    fn test_rooms() -> (Arc<Rooms>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let streams = Streams::new(dir.path().to_path_buf(), Arc::new(|_, _, _, _, _| {}), Arc::new(|| {}));
        let rooms = Rooms::new(streams, Arc::new(|_, _| Box::pin(async { Err("unused".into()) })));
        (rooms, dir)
    }

    fn test_stream(id: &str) -> StreamSummary {
        StreamSummary {
            id: id.into(),
            game_id: "g1".into(),
            title: "Game".into(),
            system: "nes".into(),
            emulator_id: "e1".into(),
            host_profile_id: "host".into(),
            host_profile_name: "Host".into(),
            multiplayer: false,
            use_cpu: true,
            started_at: 0,
            width: 640,
            height: 480,
            encoder: "x264".into(),
            hardware: false,
            zero_copy: false,
        }
    }

    #[test]
    fn knock_admit_player_and_viewer() {
        let (rooms, _dir) = test_rooms();
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let room = rooms.open(test_stream("s1"), host, false, false, "g1").expect("open room");
        let (host_id, host_rx) = room.join("Host", Coming::Host, "web").expect("host join");
        // Drain host welcome + initial empty knocks.
        let _ = host_rx.try_next().expect("welcome");
        let Some(Out::Text(initial)) = host_rx.try_next() else { panic!("expected initial knocks") };
        assert!(matches!(FromRoom::parse(&initial), Some(FromRoom::Knocks { knocks }) if knocks.is_empty()));
        while host_rx.try_next().is_some() {}

        // A second user knocks to play.
        let (k1, mut k1_rx) = room.knock("p1", "Alice", Role::Player).expect("knock");
        assert!(room.knock("p1", "Alice", Role::Viewer).is_err(), "one pending knock per profile");
        let Some(Out::Text(sent)) = host_rx.try_next() else { panic!("expected knocks update") };
        assert!(matches!(FromRoom::parse(&sent), Some(FromRoom::Knocks { knocks }) if knocks.len() == 1 && knocks[0].wants == Role::Player));

        // Host admits Alice as Player.
        room.hear(host_id, ToRoom::Admit { knock: k1, role: Some(Role::Player) });
        assert_eq!(k1_rx.try_recv().expect("admitted"), Ok(Role::Player));

        // A third user knocks to play, host admits as Viewer.
        let (k2, mut k2_rx) = room.knock("p2", "Bob", Role::Player).expect("knock 2");
        room.hear(host_id, ToRoom::Admit { knock: k2, role: Some(Role::Viewer) });
        assert_eq!(k2_rx.try_recv().expect("admitted viewer"), Ok(Role::Viewer));
    }

    #[test]
    fn knock_deny_starts_cooldown_and_non_host_cannot_admit() {
        let (rooms, _dir) = test_rooms();
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let room = rooms.open(test_stream("s1"), host, false, false, "g1").expect("open room");
        let (host_id, _) = room.join("Host", Coming::Host, "web").expect("host join");
        let (player_id, _) = room.join("Other", Coming::Player, "web").expect("player join");

        let (k1, mut k1_rx) = room.knock("p1", "Alice", Role::Viewer).expect("knock");
        // Non-host admit is ignored.
        room.hear(player_id, ToRoom::Admit { knock: k1.clone(), role: Some(Role::Player) });
        assert!(k1_rx.try_recv().is_err(), "non-host must not admit");

        // Host denies Alice -> Err and cooldown blocks immediate re-knock.
        room.hear(host_id, ToRoom::Admit { knock: k1, role: None });
        assert!(k1_rx.try_recv().expect("denied").is_err());
        assert!(room.knock("p1", "Alice", Role::Viewer).is_err(), "deny cooldown active");
    }

    #[test]
    fn cancel_knock_clears_pending_and_notifies_host() {
        let (rooms, _dir) = test_rooms();
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let room = rooms.open(test_stream("s1"), host, false, false, "g1").expect("open room");
        let (_, host_rx) = room.join("Host", Coming::Host, "web").expect("host join");
        while host_rx.try_next().is_some() {}

        let (k1, _) = room.knock("p1", "Alice", Role::Player).expect("knock");
        assert!(host_rx.try_next().is_some());
        room.cancel_knock(&k1);
        let Some(Out::Text(cleared)) = host_rx.try_next() else { panic!("expected cleared knocks") };
        assert!(matches!(FromRoom::parse(&cleared), Some(FromRoom::Knocks { knocks }) if knocks.is_empty()));
        // After disconnect, the user may knock again immediately.
        assert!(room.knock("p1", "Alice", Role::Viewer).is_ok());
    }

    #[test]
    fn media_flags_broadcast_and_binary_frames_relay_with_sender_prefix() {
        let (rooms, _dir) = test_rooms();
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let room = rooms.open(test_stream("s1"), host, false, false, "g1").expect("open room");
        let (h_id, h_rx) = room.join("Host", Coming::Host, "web").expect("host");
        let (v_id, v_rx) = room.join("Viewer", Coming::Viewer, "web").expect("viewer");
        while h_rx.try_next().is_some() {}
        while v_rx.try_next().is_some() {}

        // Media state broadcast.
        room.hear(h_id, ToRoom::Media { camera: true, mic: true });
        let Some(Out::Text(state_msg)) = v_rx.try_next() else { panic!("expected state") };
        let Some(FromRoom::State { room: state }) = FromRoom::parse(&state_msg) else {
            panic!("expected RoomState");
        };
        let host_m = state.member(h_id).expect("host member");
        assert!(host_m.camera && host_m.mic);
        while h_rx.try_next().is_some() {}

        // Valid binary frame relays to others prefixed with server-assigned sender id, never to sender.
        let frame = forge_stream::room::encode_client_frame(
            forge_stream::room::MEDIA_AUDIO_OPUS,
            0,
            &[9, 8, 7],
        )
        .expect("frame");
        assert!(room.relay_media(v_id, &frame));
        assert!(v_rx.try_next().is_none(), "sender must not receive own frame");
        let Some(Out::Binary(got)) = h_rx.try_next() else { panic!("expected binary") };
        assert_eq!(
            forge_stream::room::decode_server_frame(&got),
            Some((v_id, forge_stream::room::MEDIA_AUDIO_OPUS, 0, &[9, 8, 7][..]))
        );

        // Malformed / oversized frames are rejected.
        assert!(!room.relay_media(v_id, &[0x99, 0, 1]));
        let oversized = vec![0u8; forge_stream::room::MEDIA_FRAME_MAX + 1];
        assert!(!room.relay_media(v_id, &oversized));
    }

    #[test]
    fn listed_for_shows_all_active_rooms_with_open_flag() {
        let (rooms, _dir) = test_rooms();
        let host = Host { profile_id: "host".into(), name: "Host".into(), stream_settings: Default::default() };
        let _r1 = rooms.open(test_stream("s1"), host.clone(), false, false, "g1").expect("open 1");
        let _r2 = rooms.open(test_stream("s2"), host, true, true, "g1").expect("open 2");
        let list = rooms.listed_for("stranger");
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|r| !r.open));
        assert!(list.iter().any(|r| r.open));
    }
}
