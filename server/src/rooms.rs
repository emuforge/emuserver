//! **Rooms**: the people around a game that the server runs, and the game as each of them may
//! drive it.
//!
//! Every game that streams from the server is in a room (`forge_stream::room`). A room has a
//! host, whose profile started it and whose saves the game uses, and two links: one that lets
//! someone in to play, and one that lets them in to watch and chat. Every profile of the server
//! sees a listed room among the live ones and asks its host to be let in, to play or to watch; a
//! room that is not listed is nobody's but its host's and its links'.
//!
//! Each person has a room socket (who is there, the seats, the chat, the game), and, with the
//! ticket that it gave them, the stream's socket and the game's. The game's is not passed through
//! as it comes: here each message is held to what its sender may do. A viewer drives nothing; a
//! player's controllers drive the seats they hold, in order (`RoomState::port_of`), and only
//! those; the menu's calls, the stream's size and the end of the game are the host's. The game
//! does not know the people: it hears four controllers, plugged in where a seat is held.
//!
//! Someone's sockets live as long as they are in the room: when they are sent away, or the room
//! ends, the stream's and the game's close with the room's.
//!
//! The room outlives its games. The host changes the game: the new one is started, the seats and
//! the people stay, everyone opens the new game (its `generation`), and the last one is ended,
//! with its saves kept as when it is quit.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as AxumMsg, WebSocket, close_code};
use forge_stream::game::{FromGame, PLAYERS, ToGame};
use forge_stream::room::{
    FromRoom, Game, Knock, Line, Links, MAX_LINE, MEDIA_VIDEO, Member, Role, RoomState, ToRoom,
    decode_client_frame, decode_server_frame, prefix_sender,
};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{Notify, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::auth::{AuthIdentity, constant_time_eq, random_hex};
use crate::streams::{RateLimiter, StreamSummary, Streams};

/// How many lines of chat a room keeps for those who come later.
const CHAT_KEPT: usize = 100;
/// How many people a room holds. Its host always gets in.
const PEOPLE_MAX: usize = 32;
/// How many people wait at a room's door at once.
const KNOCKS_MAX: usize = 16;
/// The most characters of a name.
const NAME_MAX: usize = 32;
/// The largest message that a room's socket takes: a media frame, and a little.
pub const MESSAGE_MAX: usize = forge_stream::room::MEDIA_FRAME_MAX + 4096;

/// How long a room waits for what.
#[derive(Clone, Copy, Debug)]
pub struct Times {
    /// For its host to answer someone who asks to come in.
    pub knock: Duration,
    /// Until someone who was denied may ask again.
    pub denied: Duration,
    /// Until someone whom the host sent away may ask again.
    pub kicked: Duration,
    /// For its host to come (back) while others are in it, before it ends.
    pub host: Duration,
    /// Between two signs of life that it asks of a socket.
    pub ping: Duration,
    /// For a sign of life, before a socket counts as gone.
    pub silent: Duration,
    /// For its host to come back to a paused game, when nobody else is in it.
    pub alone: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            knock: Duration::from_secs(120),
            denied: Duration::from_secs(60),
            kicked: Duration::from_secs(600),
            host: Duration::from_secs(60),
            ping: Duration::from_secs(10),
            silent: Duration::from_secs(25),
            alone: Duration::from_secs(300),
        }
    }
}

impl Times {
    /// The times, with those of `EMUSERVER_ROOM_TIMES` in place of their first ones: seconds, in
    /// the order above, apart by commas. Tests wait less with it.
    #[must_use]
    pub fn from_env() -> Self {
        let mut times = Self::default();
        let set = std::env::var("EMUSERVER_ROOM_TIMES").unwrap_or_default();
        let all = [
            &mut times.knock,
            &mut times.denied,
            &mut times.kicked,
            &mut times.host,
            &mut times.ping,
            &mut times.silent,
            &mut times.alone,
        ];
        for (time, text) in all.into_iter().zip(set.split(',')) {
            if let Some(chosen) = text
                .trim()
                .parse()
                .ok()
                .and_then(|s| Duration::try_from_secs_f32(s).ok())
                && !chosen.is_zero()
            {
                *time = chosen;
            }
        }
        times
    }
}

/// A time in words: "20 seconds", "a minute", "9 minutes".
fn in_words(time: Duration) -> String {
    match time.as_secs().max(1) {
        1 => "a second".into(),
        s @ 2..=55 => format!("{s} seconds"),
        56..=60 => "a minute".into(),
        s => format!("{} minutes", s.div_ceil(60)),
    }
}

/// Text from outside as a room shows it: without what draws nothing or turns the line around.
fn clean(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let text: String = text
        .chars()
        .map(|c| if hidden(c) { ' ' } else { c })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A name as a room shows it; empty when there is nothing to show.
fn clean_name(name: &str) -> String {
    clean(name)
        .chars()
        .take(NAME_MAX)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// What starts a game for a room: the game's id and the room's host, giving the new stream.
pub type Launcher = Arc<
    dyn Fn(
            String,
            Host,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<StreamSummary, String>> + Send>>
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
    /// Whether this host's session may stage/persist server-side saves (`allow_save_sync`).
    pub persist_saves: bool,
}

impl Host {
    /// The encoder their stream settings start a game's stream in.
    #[must_use]
    pub fn encoder(&self) -> &'static str {
        forge_stream::caps::encoder_named(
            self.stream_settings
                .get("stream_encoder")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        )
    }
}

/// A room as the list of live rooms has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    /// The room.
    pub id: String,
    /// Its game's id on the server.
    pub game_id: String,
    /// Its game.
    pub title: String,
    /// The game's system.
    pub system: String,
    /// Its host's name.
    pub host: String,
    /// How many seats are held.
    pub players: usize,
    /// How many seats there are.
    pub seats: usize,
    /// How many people are in it.
    pub people: usize,
    /// How many of them hold no seat.
    pub viewers: usize,
    /// Whether it holds no more people.
    pub full: bool,
    /// What the caller already is in it, and comes back to without asking: `host`, `player` or
    /// `viewer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yours: Option<Role>,
    /// For how many seconds it has been running.
    pub running_for: u64,
    /// Whether every profile of the server sees it.
    pub listed: bool,
    /// Whether signed-in profiles may enter without host approval.
    pub open: bool,
    /// Whether its game waits for its host, whose connection was lost.
    pub paused: bool,
}

/// Messages queued for one room socket: reliable JSON text, or bounded drop-on-behind media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Text(String),
    Binary(Arc<[u8]>),
}

/// How long a game's or a stream's socket is silent before it is pinged: a proxy ends one that
/// nothing goes over, many of them after a minute.
pub const KEEP_OPEN: Duration = Duration::from_secs(25);

/// The most media frames, and bytes of them, that wait for someone before new ones are dropped.
const MEDIA_QUEUE: usize = 64;
const MEDIA_QUEUE_BYTES: usize = 2 * 1024 * 1024;
/// Of those, the most when a camera's is added: the voices have the rest.
const VIDEO_QUEUE: usize = 32;
/// The most messages that wait for someone. Whoever is further behind is cut off.
const TEXT_QUEUE: usize = 512;

#[derive(Default)]
struct Queued {
    items: VecDeque<Out>,
    media: usize,
    media_bytes: usize,
    /// Whose camera left a frame out here: the ones after it need it, up to the next key frame.
    broken: HashSet<u32>,
    /// Nothing more comes: what waits is sent, and the socket closes.
    closed: bool,
}

struct OutQueue {
    items: Mutex<Queued>,
    notify: Notify,
}

impl OutQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queued> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone)]
struct Outbox(Arc<OutQueue>);

struct Inbox(Arc<OutQueue>);

fn outbox() -> (Outbox, Inbox) {
    let q = Arc::new(OutQueue {
        items: Mutex::default(),
        notify: Notify::new(),
    });
    (Outbox(Arc::clone(&q)), Inbox(q))
}

impl Outbox {
    fn send_text(&self, text: String) {
        let mut g = self.0.lock();
        if g.closed {
            return;
        }
        if g.items.len() - g.media >= TEXT_QUEUE {
            *g = Queued {
                closed: true,
                ..Queued::default()
            };
        } else {
            g.items.push_back(Out::Text(text));
        }
        drop(g);
        self.0.notify.notify_one();
    }

    fn send_binary(&self, bytes: Arc<[u8]>) -> bool {
        let mut g = self.0.lock();
        let camera = decode_server_frame(&bytes)
            .filter(|f| f.1 == MEDIA_VIDEO)
            .map(|f| (f.0, f.2 & 1 == 1));
        let most = if camera.is_some() {
            VIDEO_QUEUE
        } else {
            MEDIA_QUEUE
        };
        let full = g.media >= most || g.media_bytes + bytes.len() > MEDIA_QUEUE_BYTES;
        if let Some((sender, key)) = camera {
            if full {
                g.broken.insert(sender);
            } else if key {
                g.broken.remove(&sender);
            }
            if g.broken.contains(&sender) {
                return false;
            }
        }
        if g.closed || full {
            return false;
        }
        g.media += 1;
        g.media_bytes += bytes.len();
        g.items.push_back(Out::Binary(bytes));
        drop(g);
        self.0.notify.notify_one();
        true
    }

    fn close(&self) {
        self.0.lock().closed = true;
        self.0.notify.notify_one();
    }
}

impl Inbox {
    /// The next message, or `None` once there will be none.
    async fn next(&self) -> Option<Out> {
        loop {
            let notified = self.0.notify.notified();
            if let Some(item) = self.try_next() {
                return Some(item);
            }
            if self.0.lock().closed {
                return None;
            }
            notified.await;
        }
    }

    fn try_next(&self) -> Option<Out> {
        let mut g = self.0.lock();
        let item = g.items.pop_front()?;
        if let Out::Binary(bytes) = &item {
            g.media -= 1;
            g.media_bytes -= bytes.len();
        }
        Some(item)
    }
}

/// How much someone sends in a while; what is over it is not passed on.
struct Meter {
    since: Instant,
    messages: u32,
    bytes: usize,
    window: Duration,
    most: (u32, usize),
}

impl Meter {
    fn new(window: Duration, messages: u32, bytes: usize) -> Self {
        Self {
            since: Instant::now(),
            messages: 0,
            bytes: 0,
            window,
            most: (messages, bytes),
        }
    }

    fn takes(&mut self, bytes: usize) -> bool {
        if self.since.elapsed() >= self.window {
            (self.since, self.messages, self.bytes) = (Instant::now(), 0, 0);
        }
        self.messages += 1;
        self.bytes += bytes;
        self.messages <= self.most.0 && self.bytes <= self.most.1
    }
}

/// Someone in the room. Once dropped, all of their sockets close.
struct Person {
    member: Member,
    ticket: String,
    out: Outbox,
    /// Their profile; someone who came by a link may have none.
    profile: Option<String>,
    /// Whether one of the links let them in.
    by_link: bool,
    chat: Meter,
    here: watch::Sender<()>,
}

impl Drop for Person {
    fn drop(&mut self) {
        self.out.close();
    }
}

/// Resolves once someone is no longer in the room.
pub async fn gone(mut here: watch::Receiver<()>) {
    while here.changed().await.is_ok() {}
}

struct PendingKnock {
    knock: Knock,
    profile_id: String,
    reply: oneshot::Sender<Result<Role, String>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Why someone may not come in, and until when.
struct Refused {
    until: Instant,
    why: &'static str,
    /// The host sent them away, rather than not letting them in.
    removed: bool,
}

struct Inner {
    state: RoomState,
    stream: StreamSummary,
    people: Vec<Person>,
    knocks: Vec<PendingKnock>,
    /// The profiles that may not come in for a while.
    refused: HashMap<String, Refused>,
    /// The profiles that were let in: they come back without asking.
    admitted: HashMap<String, Role>,
    /// Since when no host is in it.
    host_gone: Option<Instant>,
    /// The stream whose game waits for the host, who was alone and lost their connection.
    paused: Option<String>,
    chat: VecDeque<Line>,
    next_id: u32,
    next_knock: u64,
    next_line: u64,
    links: Links,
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
    /// When `true`, the host lacks `allow_multiplayer`: no invites or guest joins are accepted.
    pub solo_only: bool,
    since: Instant,
    times: Times,
    inner: Mutex<Inner>,
    /// Held while the game is paused for a host who is gone, or goes on for one who is back.
    pausing: tokio::sync::Mutex<()>,
    /// Told when somebody comes or goes, and when the game is another one.
    turns: watch::Sender<()>,
    /// Rung when the list of live rooms may be another one.
    bell: Arc<Notify>,
}

/// Someone at the door of a room.
#[derive(Clone, Debug, Default)]
pub struct Comer {
    /// Their profile, when they are signed in.
    pub profile: Option<String>,
    /// Their name.
    pub name: String,
    /// What they come with: `app` or `web`.
    pub client: String,
    /// Whether one of the links let them in.
    pub by_link: bool,
}

/// How a room receives someone who is signed in and comes without a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Door {
    /// They come in as they want.
    Open,
    /// They ask the host.
    Knock,
    /// They cannot ask now, and why.
    Shut(String),
    /// There is no such room for them.
    Unseen,
}

/// Who someone is as they come in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        if self.solo_only {
            return None;
        }
        let links = self.links();
        if constant_time_eq(token.as_bytes(), links.play.as_bytes()) {
            Some(Coming::Player)
        } else if constant_time_eq(token.as_bytes(), links.watch.as_bytes()) {
            Some(Coming::Viewer)
        } else {
            None
        }
    }

    /// Its links' tokens, for its host.
    #[must_use]
    pub fn links(&self) -> Links {
        self.lock().links.clone()
    }

    /// How it receives a profile that is not its host's and brings no link.
    #[must_use]
    pub fn door(&self, profile: &str, wants: Role) -> Door {
        if self.solo_only {
            return Door::Unseen;
        }
        let mut inner = self.lock();
        if let Some(why) = inner.refusal(profile) {
            return Door::Shut(why);
        }
        match inner.admitted.get(profile) {
            Some(Role::Viewer) if wants != Role::Viewer => {}
            Some(_) => return Door::Open,
            None => {}
        }
        if !inner.listed && !inner.admitted.contains_key(profile) {
            return Door::Unseen;
        }
        if inner.open { Door::Open } else { Door::Knock }
    }

    /// What a profile was when it was let in the last time.
    #[must_use]
    pub fn let_in_as(&self, profile: &str) -> Option<Role> {
        self.lock().admitted.get(profile).copied()
    }

    /// Why a profile may not come in now, even by a link: the host removed them. Who was only denied
    /// comes in by a link that the host gives them.
    #[must_use]
    pub fn refusal(&self, profile: &str) -> Option<String> {
        let mut inner = self.lock();
        let why = inner.refusal(profile);
        why.filter(|_| inner.refused[profile].removed)
    }

    /// Someone in it, by the ticket that it gave them, and what says when they no longer are.
    #[must_use]
    pub fn ticketed(&self, ticket: &str) -> Option<(Member, watch::Receiver<()>)> {
        let inner = self.lock();
        let person = inner
            .people
            .iter()
            .find(|p| constant_time_eq(p.ticket.as_bytes(), ticket.as_bytes()))?;
        Some((person.member.clone(), person.here.subscribe()))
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

    /// The room as `profile` sees it in the list of live rooms, if it does: a listed one, or
    /// their own.
    fn listed_for(&self, profile: &str, multiplayer: bool) -> Option<Listed> {
        let inner = self.lock();
        let yours = if self.host.profile_id == profile {
            Some(Role::Host)
        } else {
            inner.admitted.get(profile).copied()
        };
        // One whose host is away, with nobody in it, is only theirs to come back to.
        let shown =
            inner.listed && multiplayer && !(inner.paused.is_some() && inner.people.is_empty());
        if inner.ended || !(yours == Some(Role::Host) || shown) {
            return None;
        }
        let seated = |id: u32| inner.state.seats.contains(&Some(id));
        Some(Listed {
            id: self.id.clone(),
            game_id: inner.state.game.id.clone(),
            title: inner.state.game.title.clone(),
            system: inner.state.game.system.clone(),
            host: self.host.name.clone(),
            players: inner.state.seats.iter().filter(|s| s.is_some()).count(),
            seats: PLAYERS,
            people: inner.people.len(),
            viewers: inner.people.iter().filter(|p| !seated(p.member.id)).count(),
            full: inner.people.len() >= PEOPLE_MAX,
            yours,
            running_for: self.since.elapsed().as_secs(),
            listed: inner.listed,
            open: inner.open,
            paused: inner.paused.is_some(),
        })
    }

    fn knocks_message(inner: &Inner) -> FromRoom {
        FromRoom::Knocks {
            knocks: inner.knocks.iter().map(|k| k.knock.clone()).collect(),
        }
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
        let packet: Arc<[u8]> = prefix_sender(sender, frame).into();
        for person in &inner.people {
            if person.member.id != sender {
                let _ = person.out.send_binary(Arc::clone(&packet));
            }
        }
        true
    }

    fn changed(&self, inner: &mut Inner) {
        inner.state.members = inner.people.iter().map(|p| p.member.clone()).collect();
        let room = inner.state.clone();
        Self::broadcast(inner, &FromRoom::State { room });
        self.bell.notify_one();
        self.turns.send_replace(());
    }

    /// The host changed the stream's encoder: everyone sees who cannot decode it.
    pub fn set_encoder(&self, encoder: &str) {
        let mut inner = self.lock();
        if inner.state.encoder.as_deref() != Some(encoder) {
            inner.state.encoder = Some(encoder.to_owned());
            self.changed(&mut inner);
        }
    }

    fn notice(inner: &Inner, text: impl Into<String>) {
        Self::broadcast(inner, &FromRoom::Notice { text: text.into() });
    }

    /// Whether someone in it is its host.
    fn hosted_by(&self, id: u32) -> bool {
        self.lock()
            .people
            .iter()
            .any(|p| p.member.id == id && p.member.role == Role::Host)
    }

    /// Tells one person something in words.
    fn tell(inner: &Inner, id: u32, text: impl Into<String>) {
        if let Some(person) = inner.people.iter().find(|p| p.member.id == id) {
            person
                .out
                .send_text(FromRoom::Notice { text: text.into() }.to_text());
        }
    }

    /// Lets someone in: their member, their ticket, and what the room says to them, beginning
    /// with its welcome.
    ///
    /// # Errors
    /// The room ended, it is full, or no ticket could be made.
    fn join(&self, who: Comer, coming: Coming) -> Result<(u32, Inbox), String> {
        let ticket = random_hex(16)?;
        let mut inner = self.lock();
        if inner.ended {
            return Err("The room ended".into());
        }
        if coming != Coming::Host && inner.people.len() >= PEOPLE_MAX {
            return Err("The room is full".into());
        }
        let id = inner.next_id;
        inner.next_id += 1;
        let role = match coming {
            Coming::Host => Role::Host,
            Coming::Player => Role::Player,
            Coming::Viewer => Role::Viewer,
        };
        let mut name = clean_name(&who.name);
        if name.is_empty() {
            name = format!("Guest {id}");
        }
        let member = Member {
            id,
            name,
            role,
            client: who
                .client
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .collect(),
            plays: None,
            stuck: None,
            camera: false,
            mic: false,
            transport: None,
        };
        let (out, rx) = outbox();
        let host_seated = inner.state.seats.iter().flatten().any(|held| {
            inner
                .people
                .iter()
                .any(|p| p.member.id == *held && p.member.role == Role::Host)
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
        if let (Some(profile), Role::Player | Role::Viewer) = (&who.profile, role) {
            inner.admitted.insert(profile.clone(), role);
            // The link that they came in by overrules a no from before.
            inner.refused.remove(profile);
        }
        if role == Role::Host {
            inner.host_gone = None;
            inner.paused = None;
        }
        inner.people.push(Person {
            member,
            ticket: ticket.clone(),
            out: out.clone(),
            profile: who.profile,
            by_link: who.by_link,
            chat: Meter::new(Duration::from_secs(10), 12, usize::MAX),
            here: watch::channel(()).0,
        });
        inner.state.members = inner.people.iter().map(|p| p.member.clone()).collect();
        let links = (role == Role::Host).then(|| inner.links.clone());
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
        self.changed(&mut inner);
        Self::notice(&inner, joined);
        if role == Role::Player && seat.is_none() {
            Self::tell(
                &inner,
                id,
                "Every seat is taken: you watch until one is free.",
            );
        }
        if inner.paused.is_some() {
            Self::tell(
                &inner,
                id,
                "The host is away. The game goes on when they are back.",
            );
        }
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
        if let Some(why) = inner.refusal(profile_id) {
            return Err(why);
        }
        // Someone who asks again, from another device or after their connection was lost, asks once.
        if let Some(at) = inner.knocks.iter().position(|k| k.profile_id == profile_id) {
            let old = inner.knocks.remove(at);
            let _ = old.reply.send(Err("You asked again".into()));
        }
        if inner.knocks.len() >= KNOCKS_MAX {
            return Err("Many people are asking to come in. Try again in a minute.".into());
        }
        let id = format!("k{}", inner.next_knock);
        inner.next_knock += 1;
        let clean_name = clean_name(name);
        let display_name = if clean_name.is_empty() {
            format!("User {}", inner.next_knock)
        } else {
            clean_name
        };
        let wants = match wants {
            Role::Player => Role::Player,
            Role::Host | Role::Viewer => Role::Viewer,
        };
        let (tx, rx) = oneshot::channel();
        inner.knocks.push(PendingKnock {
            knock: Knock {
                id: id.clone(),
                name: display_name,
                wants,
                since: now_ms(),
            },
            profile_id: profile_id.to_owned(),
            reply: tx,
        });
        Self::send_knocks(&inner);
        Ok((id, rx))
    }

    /// Removes a pending knock: whoever knocked went away, or waited long enough.
    pub fn cancel_knock(&self, knock_id: &str) {
        let mut inner = self.lock();
        if let Some(at) = inner.knocks.iter().position(|k| k.knock.id == knock_id) {
            inner.knocks.remove(at);
            Self::send_knocks(&inner);
        }
    }

    /// Someone left: their seats are free again. Whether they were its host, and no other is in it.
    pub fn leave(&self, id: u32) -> bool {
        let mut inner = self.lock();
        let Some(at) = inner.people.iter().position(|p| p.member.id == id) else {
            return false;
        };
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
        if person.member.role == Role::Host
            && !inner.people.iter().any(|p| p.member.role == Role::Host)
        {
            inner.host_gone = Some(Instant::now());
        }
        self.changed(&mut inner);
        Self::notice(&inner, format!("{} has left the room.", person.member.name));
        if !freed.is_empty() {
            let name = &person.member.name;
            Self::notice(
                &inner,
                format!(
                    "{name} disconnected and was unassigned from {}.",
                    gamepads(&freed)
                ),
            );
        }
        person.member.role == Role::Host && inner.host_gone.is_some()
    }

    /// What someone asks of the room. A game to change to is given back, for the caller to start.
    pub fn hear(&self, id: u32, ask: ToRoom) -> Option<String> {
        let mut inner = self.lock();
        let Some(me) = inner
            .people
            .iter()
            .find(|p| p.member.id == id)
            .map(|p| p.member.clone())
        else {
            return None;
        };
        if ask.host_only() && me.role != Role::Host {
            return None;
        }
        match ask {
            ToRoom::Chat { text, reply_to } => {
                let mut text = clean(&text);
                text.truncate(text.floor_char_boundary(MAX_LINE));
                if text.is_empty() {
                    return None;
                }
                if !inner
                    .people
                    .iter_mut()
                    .find(|p| p.member.id == id)
                    .is_some_and(|p| p.chat.takes(0))
                {
                    Self::tell(&inner, id, "That was a lot of lines: wait a few seconds.");
                    return None;
                }
                let reply_to = reply_to.filter(|r| inner.chat.iter().any(|l| l.id == *r));
                let line = Line {
                    id: inner.next_line,
                    at: now_ms(),
                    from: id,
                    name: me.name,
                    text,
                    reply_to,
                };
                inner.next_line += 1;
                inner.chat.push_back(line.clone());
                while inner.chat.len() > CHAT_KEPT {
                    inner.chat.pop_front();
                }
                Self::broadcast(&inner, &FromRoom::Chat(line));
            }
            ToRoom::Name { name } => {
                let name = clean_name(&name);
                if let (false, Some(person)) = (
                    name.is_empty(),
                    inner.people.iter_mut().find(|p| p.member.id == id),
                ) {
                    let old = std::mem::replace(&mut person.member.name, name.clone());
                    self.changed(&mut inner);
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
                self.changed(&mut inner);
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
                        self.changed(&mut inner);
                        Self::notice(
                            &inner,
                            format!("Gamepad {} was assigned to {name}.", seat + 1),
                        );
                    }
                    None => {
                        let freed = inner.state.seats_of(member);
                        for held in &mut inner.state.seats {
                            if *held == Some(member) {
                                *held = None;
                            }
                        }
                        self.changed(&mut inner);
                        if !freed.is_empty() {
                            Self::notice(
                                &inner,
                                format!("{name} was unassigned from {}.", gamepads(&freed)),
                            );
                        }
                    }
                }
            }
            ToRoom::Decodes { plays, stuck } => {
                use forge_stream::caps::{format_named, format_of};
                let plays: Vec<String> = plays
                    .iter()
                    .take(8)
                    .map(|p| forge_stream::caps::encoder_named(p).to_owned())
                    .collect();
                let stuck = stuck.map(|format| {
                    let (encoder, full_color) = format_of(&format);
                    format_named(encoder, full_color)
                });
                if let Some(person) = inner.people.iter_mut().find(|p| p.member.id == id)
                    && (person.member.plays.as_ref() != Some(&plays)
                        || person.member.stuck != stuck)
                {
                    (person.member.plays, person.member.stuck) = (Some(plays), stuck);
                    self.changed(&mut inner);
                }
            }
            ToRoom::Transport { transport } => {
                let normalized = match transport.as_str() {
                    "webtransport" => Some("webtransport".to_owned()),
                    "websockets" => Some("websockets".to_owned()),
                    _ => None,
                };
                if let Some(person) = inner.people.iter_mut().find(|p| p.member.id == id)
                    && person.member.transport != normalized
                {
                    person.member.transport = normalized;
                    self.changed(&mut inner);
                }
            }
            ToRoom::Theme { lines } => {
                let lines: String = lines.chars().take(4096).collect();
                if inner.state.theme.as_deref() != Some(lines.as_str()) {
                    inner.state.theme = Some(lines);
                    self.changed(&mut inner);
                }
            }
            ToRoom::Release { seat } => {
                let Some(holder) = inner.state.seats.get(seat).copied().flatten() else {
                    return None;
                };
                inner.state.seats[seat] = None;
                let name = inner
                    .people
                    .iter()
                    .find(|p| p.member.id == holder)
                    .map(|p| p.member.name.clone());
                self.changed(&mut inner);
                if let Some(name) = name {
                    Self::notice(
                        &inner,
                        format!("{name} was unassigned from Gamepad {}.", seat + 1),
                    );
                }
            }
            ToRoom::Speaker { member } => {
                if member.is_some_and(|m| inner.state.member(m).is_none())
                    || inner.state.speaker == member
                {
                    return None;
                }
                inner.state.speaker = member;
                self.changed(&mut inner);
            }
            ToRoom::Kick { member } => {
                if member == id {
                    return None;
                }
                let Some(person) = inner.people.iter().find(|p| p.member.id == member) else {
                    return None;
                };
                let reason = "The host removed you from the room".to_owned();
                person.out.send_text(FromRoom::Ended { reason }.to_text());
                let (profile, by_link) = (person.profile.clone(), person.by_link);
                if let Some(profile) = profile.filter(|p| *p != self.host.profile_id) {
                    inner.admitted.remove(&profile);
                    let until = Instant::now() + self.times.kicked;
                    let why = "The host removed you from this room.";
                    inner.refused.insert(
                        profile,
                        Refused {
                            until,
                            why,
                            removed: true,
                        },
                    );
                }
                // The link that let them in is still theirs: the room gets others.
                if by_link && let (Ok(play), Ok(watch)) = (random_hex(16), random_hex(16)) {
                    inner.links = Links { play, watch };
                    let text = FromRoom::Links {
                        links: inner.links.clone(),
                    }
                    .to_text();
                    for host in inner.people.iter().filter(|p| p.member.role == Role::Host) {
                        host.out.send_text(text.clone());
                    }
                    Self::tell(
                        &inner,
                        id,
                        "The room has new links; the old ones let no one in.",
                    );
                }
                drop(inner);
                self.leave(member);
            }
            ToRoom::ChangeGame { game_id } => {
                if inner.state.changing.is_some() {
                    return None;
                }
                inner.state.changing = Some(game_id.clone());
                self.changed(&mut inner);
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
                        inner.admitted.insert(pending.profile_id, admitted);
                        let _ = pending.reply.send(Ok(admitted));
                    }
                    None => {
                        let until = Instant::now() + self.times.denied;
                        let why = "The host said no this time.";
                        inner.refused.insert(
                            pending.profile_id,
                            Refused {
                                until,
                                why,
                                removed: false,
                            },
                        );
                        let _ = pending.reply.send(Err(why.into()));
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
                    self.changed(&mut inner);
                }
            }
            ToRoom::End => {
                inner.ended = true;
                Self::broadcast(
                    &inner,
                    &FromRoom::Ended {
                        reason: format!("{} ended the room", me.name),
                    },
                );
            }
        }
        None
    }

    /// Which controller ports have someone in them now.
    fn plugged(&self) -> [bool; PLAYERS] {
        self.lock().state.plugged()
    }
}

impl Inner {
    /// Why a profile may not ask to come in now.
    fn refusal(&mut self, profile: &str) -> Option<String> {
        let now = Instant::now();
        self.refused.retain(|_, refused| refused.until > now);
        let Refused { until, why, .. } = self.refused.get(profile)?;
        Some(format!(
            "{why} You can ask again in {}.",
            in_words(*until - now)
        ))
    }
}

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
    times: Times,
    asked: RateLimiter,
    bell: Arc<Notify>,
    webtransport: AtomicBool,
}

impl Rooms {
    /// No rooms yet.
    #[must_use]
    pub fn new(streams: Arc<Streams>, launcher: Launcher, times: Times) -> Arc<Self> {
        Arc::new(Self {
            rooms: Mutex::new(HashMap::new()),
            streams,
            launcher,
            times,
            asked: RateLimiter::default(),
            bell: Arc::default(),
            webtransport: AtomicBool::new(false),
        })
    }

    /// Marks whether this server currently offers WebTransport (UDP) streaming.
    pub fn set_webtransport(&self, enabled: bool) {
        self.webtransport.store(enabled, Ordering::Relaxed);
    }

    /// Whether `invite` matches an active room's play or watch invite token.
    #[must_use]
    pub fn has_invite(&self, invite: &str) -> bool {
        if invite.is_empty() {
            return false;
        }
        let rooms: Vec<Arc<Room>> = self.lock().values().cloned().collect();
        rooms.into_iter().any(|r| r.invited(invite).is_some())
    }

    /// Waits until the list of live rooms may be another one.
    pub async fn changed(&self) {
        self.bell.notified().await;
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
        self: &Arc<Self>,
        stream: StreamSummary,
        host: Host,
        listed: bool,
        open: bool,
        game_id: &str,
        solo_only: bool,
    ) -> Result<Arc<Room>, String> {
        let room = self.make(
            stream,
            host,
            listed && !solo_only,
            open && !solo_only,
            game_id,
            solo_only,
        )?;
        self.lock().insert(room.id.clone(), Arc::clone(&room));
        self.bell.notify_one();
        // Its host is to come in, and its game may have ended before there was a room to end.
        self.expect_host(&room);
        self.sweep();
        Ok(room)
    }

    fn make(
        &self,
        stream: StreamSummary,
        host: Host,
        listed: bool,
        open: bool,
        game_id: &str,
        solo_only: bool,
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
            webtransport: self.webtransport.load(Ordering::Relaxed),
            ..RoomState::default()
        };
        Ok(Arc::new(Room {
            id,
            host,
            solo_only,
            since: Instant::now(),
            times: self.times,
            bell: Arc::clone(&self.bell),
            pausing: tokio::sync::Mutex::new(()),
            turns: watch::channel(()).0,
            inner: Mutex::new(Inner {
                state,
                stream,
                people: Vec::new(),
                knocks: Vec::new(),
                refused: HashMap::new(),
                admitted: HashMap::new(),
                host_gone: Some(Instant::now()),
                paused: None,
                chat: VecDeque::new(),
                next_id: 1,
                next_knock: 1,
                next_line: 1,
                links: Links {
                    play: random_hex(16)?,
                    watch: random_hex(16)?,
                },
                listed,
                open,
                ended: false,
            }),
        }))
    }

    /// Ends a new room unless its host comes in time.
    fn expect_host(self: &Arc<Self>, room: &Arc<Room>) {
        let Some(since) = room.lock().host_gone else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (rooms, room) = (Arc::clone(self), Arc::clone(room));
        runtime.spawn(async move {
            tokio::time::sleep(rooms.times.host).await;
            let still = {
                let inner = room.lock();
                inner.host_gone == Some(since) && !inner.ended
            };
            if still {
                rooms.end_because(&room, "The host left the room");
            }
        });
    }

    /// The live rooms that a profile sees, the newest first: its own, and the listed ones where it
    /// may play with others. No invitation is in it.
    #[must_use]
    pub fn listed_for(&self, profile_id: &str, multiplayer: bool) -> Vec<Listed> {
        let mut list: Vec<Listed> = self
            .lock()
            .values()
            .filter_map(|r| r.listed_for(profile_id, multiplayer))
            .collect();
        list.sort_by(|a, b| {
            a.running_for
                .cmp(&b.running_for)
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// The live rooms that someone signed in sees.
    #[must_use]
    pub fn seen_by(&self, who: &AuthIdentity) -> Vec<Listed> {
        self.listed_for(&who.profile_id, who.capabilities.allow_multiplayer)
    }

    /// Whether a profile may ask again already, whatever the answers were.
    pub fn may_ask(&self, profile_id: &str) -> bool {
        self.asked.allow(profile_id, 10, Duration::from_secs(60))
    }

    /// A profile is gone, or its login is: its rooms end with `reason`, and it is in no other.
    pub fn end_of(self: &Arc<Self>, profile_id: &str, reason: &str) {
        let rooms: Vec<Arc<Room>> = self.lock().values().cloned().collect();
        for room in rooms {
            if room.host.profile_id == profile_id {
                self.end_because(&room, reason);
                continue;
            }
            let theirs: Vec<u32> = {
                let mut inner = room.lock();
                inner.admitted.remove(profile_id);
                inner.knocks.retain(|k| k.profile_id != profile_id);
                Room::send_knocks(&inner);
                let theirs = |p: &&Person| p.profile.as_deref() == Some(profile_id);
                inner
                    .people
                    .iter()
                    .filter(theirs)
                    .map(|p| p.member.id)
                    .collect()
            };
            for id in theirs {
                self.leave(&room, id);
            }
        }
    }

    /// What someone asks of a room, with the game changes that it starts.
    pub fn hear(self: &Arc<Self>, room: &Arc<Room>, id: u32, ask: ToRoom) {
        if ask.host_only() && !room.hosted_by(id) {
            return;
        }
        let ending = matches!(ask, ToRoom::End);
        let seats = matches!(
            ask,
            ToRoom::Sit { .. } | ToRoom::Seat { .. } | ToRoom::Release { .. } | ToRoom::Kick { .. }
        );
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

    /// Someone left a room. Whether its host is gone with them.
    fn leave(&self, room: &Arc<Room>, id: u32) -> bool {
        let last = room.leave(id);
        self.plug(room);
        last
    }

    /// **Waits for a host whose connection was lost.** While others are in the room, its game goes
    /// on, and the room ends after [`Times::host`]. When nobody is, the game is paused, and they have
    /// [`Times::alone`].
    async fn keep(&self, room: &Arc<Room>) {
        let mut turns = room.turns.subscribe();
        let Some(since) = room.lock().host_gone else {
            return;
        };
        let away = |inner: &Inner| inner.host_gone == Some(since) && !inner.ended;
        loop {
            let (stream, paused, alone) = {
                let inner = room.lock();
                if !away(&inner) {
                    return;
                }
                (
                    inner.stream.id.clone(),
                    inner.paused.clone(),
                    inner.people.is_empty(),
                )
            };
            if (alone || paused.is_some()) && paused.as_ref() != Some(&stream) {
                let _pausing = room.pausing.lock().await;
                {
                    let mut inner = room.lock();
                    if !away(&inner) {
                        return;
                    }
                    inner.paused = Some(stream);
                    room.changed(&mut inner);
                }
                if !self.control(room, "pause").await {
                    // It runs on: it is asked again.
                    {
                        let mut inner = room.lock();
                        if away(&inner) {
                            inner.paused = None;
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                continue;
            }
            let until = since
                + if paused.is_some() {
                    self.times.alone
                } else {
                    self.times.host
                };
            tokio::select! {
                () = tokio::time::sleep_until(until.into()) => {
                    if away(&room.lock()) {
                        self.end_because(room, "The host left the room");
                    }
                    return;
                }
                _ = turns.changed() => {}
            }
        }
    }

    /// Calls the control interface of the room's game, and waits for its answer, for a moment.
    /// Whether one came.
    async fn control(&self, room: &Arc<Room>, call: &str) -> bool {
        let Some(socket) = room.socket(&self.streams) else {
            return false;
        };
        let asked = ToGame::Control {
            id: json!("room"),
            call: json!({ "call": call }),
        };
        let answered = async {
            let unix = tokio::net::UnixStream::connect(&socket).await.ok()?;
            let (mut ws, _) = tokio_tungstenite::client_async("ws://localhost/api/game", unix)
                .await
                .ok()?;
            ws.send(TungMsg::Text(asked.to_text().into())).await.ok()?;
            while let Some(Ok(message)) = ws.next().await {
                if let TungMsg::Text(text) = message
                    && matches!(
                        FromGame::parse(text.as_str()),
                        Some(FromGame::ControlReply { .. })
                    )
                {
                    let _ = ws.close(None).await;
                    return Some(());
                }
            }
            None
        };
        let answered = tokio::time::timeout(Duration::from_secs(5), answered)
            .await
            .ok()
            .flatten()
            .is_some();
        if !answered {
            log::warn!("room {}: its game did not answer to {call}", room.id);
        }
        answered
    }

    /// Tells the game which controllers are plugged in: where a seat is held.
    pub fn plug(&self, room: &Arc<Room>) {
        let Some(socket) = room.socket(&self.streams) else {
            return;
        };
        let players = room.plugged();
        tokio::spawn(async move {
            let Ok(unix) = tokio::net::UnixStream::connect(&socket).await else {
                return;
            };
            let Ok((mut ws, _)) =
                tokio_tungstenite::client_async("ws://localhost/api/game", unix).await
            else {
                return;
            };
            let _ = ws
                .send(TungMsg::Text(ToGame::Plug { players }.to_text().into()))
                .await;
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
                    // The room ended while its next game was started.
                    Ok(stream) if inner.ended => Some(stream),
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
                        room.changed(&mut inner);
                        Some(old)
                    }
                    Err(why) => {
                        room.changed(&mut inner);
                        Room::notice(&inner, format!("The game did not start: {why}"));
                        None
                    }
                }
            };
            if let Some(old) = old {
                let _ = this.streams.stop(&old.id, &old.host_profile_id, true);
                this.plug(&room);
            }
            // Either game may have ended meanwhile.
            this.sweep();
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
                Room::broadcast(
                    &inner,
                    &FromRoom::Ended {
                        reason: reason.into(),
                    },
                );
            }
            inner.people.clear();
            for pending in inner.knocks.drain(..) {
                let _ = pending.reply.send(Err(reason.to_owned()));
            }
            inner.stream.clone()
        };
        let _ = self.streams.stop(&stream.id, &stream.host_profile_id, true);
        self.lock().remove(&room.id);
        self.bell.notify_one();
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
                Room::broadcast(
                    &inner,
                    &FromRoom::Ended {
                        reason: "The game ended".into(),
                    },
                );
                inner.people.clear();
                for pending in inner.knocks.drain(..) {
                    let _ = pending.reply.send(Err("The game ended".into()));
                }
            }
            self.lock().remove(&room.id);
            self.bell.notify_one();
        }
    }
}

/// Says why someone does not get in, and closes their socket.
async fn turn_away(mut socket: WebSocket, reason: String) {
    let _ = socket
        .send(AxumMsg::Text(FromRoom::Ended { reason }.to_text().into()))
        .await;
    let _ = socket.send(AxumMsg::Close(None)).await;
}

/// Tells someone at the door why it is shut.
pub async fn shut_socket(socket: WebSocket, reason: String) {
    turn_away(socket, reason).await;
}

/// **Someone waits at the door**: the host is asked, and lets them in or not. They go on to
/// [`room_socket`] on the same socket, or hear why not: the host said no or did not answer, or
/// the room ended. The host's card goes when they stop waiting.
pub async fn knock_socket(
    rooms: Arc<Rooms>,
    room: Arc<Room>,
    mut socket: WebSocket,
    who: Comer,
    wants: Role,
) {
    let profile = who.profile.clone().unwrap_or_default();
    let (knock_id, mut answer) = match room.knock(&profile, &who.name, wants) {
        Ok(k) => k,
        Err(reason) => return turn_away(socket, reason).await,
    };
    let knocking = Knocking {
        room: Arc::clone(&room),
        id: knock_id,
    };
    let times = rooms.times;
    let text = format!("Waiting for {} to let you in", room.host.name);
    if socket
        .send(AxumMsg::Text(FromRoom::Waiting { text }.to_text().into()))
        .await
        .is_err()
    {
        return;
    }
    let mut patience = pin!(tokio::time::sleep(times.knock));
    let mut ping = tokio::time::interval(times.ping);
    let mut heard = Instant::now();
    let decision = loop {
        tokio::select! {
            said = &mut answer => break said.unwrap_or_else(|_| Err("The room ended".into())),
            () = &mut patience => {
                room.cancel_knock(&knocking.id);
                // The host may have answered just now.
                break answer.try_recv().unwrap_or_else(|_| Err(format!("{} did not answer", room.host.name)));
            }
            _ = ping.tick() => {
                if heard.elapsed() > times.silent || socket.send(AxumMsg::Ping(Default::default())).await.is_err() {
                    return;
                }
            }
            message = socket.recv() => match message {
                Some(Ok(AxumMsg::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => heard = Instant::now(),
            }
        }
    };
    drop(knocking);
    match decision {
        Ok(Role::Viewer) => room_socket(rooms, room, socket, who, Coming::Viewer).await,
        Ok(_) => room_socket(rooms, room, socket, who, Coming::Player).await,
        Err(reason) => turn_away(socket, reason).await,
    }
}

/// Runs someone's room socket: what the room says goes out, and what they ask comes in, until
/// they leave, are sent away, or show no sign of life.
pub async fn room_socket(
    rooms: Arc<Rooms>,
    room: Arc<Room>,
    socket: WebSocket,
    who: Comer,
    coming: Coming,
) {
    let hosts = coming == Coming::Host;
    let joined = {
        // Its game is not paused while its host comes in.
        let _pausing = if hosts {
            Some(room.pausing.lock().await)
        } else {
            None
        };
        if hosts && room.lock().paused.is_some() {
            rooms.control(&room, "resume").await;
        }
        room.join(who, coming)
    };
    let (id, rx) = match joined {
        Ok(joined) => joined,
        Err(reason) => return turn_away(socket, reason).await,
    };
    rooms.plug(&room);
    let times = rooms.times;
    let (mut sink, mut stream) = socket.split();
    let mut writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(times.ping);
        loop {
            let message = tokio::select! {
                out = rx.next() => match out {
                    Some(Out::Text(text)) => AxumMsg::Text(text.into()),
                    Some(Out::Binary(bytes)) => AxumMsg::Binary(bytes.to_vec().into()),
                    None => break,
                },
                _ = ping.tick() => AxumMsg::Ping(Default::default()),
            };
            if sink.send(message).await.is_err() {
                return;
            }
        }
        let _ = sink.send(AxumMsg::Close(None)).await;
    });
    let mut here = Here {
        rooms,
        room,
        id,
        writer: writer.abort_handle(),
        lost: false,
    };
    let (rooms, room) = (&here.rooms, &here.room);
    let mut asks = Meter::new(Duration::from_secs(10), 120, 256 * 1024);
    let mut media = Meter::new(Duration::from_secs(1), 240, 2 * 1024 * 1024);
    let lost = loop {
        let message = tokio::select! {
            _ = &mut writer => break true,
            message = tokio::time::timeout(times.silent, stream.next()) => message,
        };
        match message {
            Ok(Some(Ok(AxumMsg::Text(text)))) => {
                if asks.takes(text.len())
                    && let Some(ask) = ToRoom::parse(text.as_str())
                {
                    rooms.hear(room, id, ask);
                }
            }
            Ok(Some(Ok(AxumMsg::Binary(bytes)))) => {
                if media.takes(bytes.len()) {
                    let _ = room.relay_media(id, &bytes);
                }
            }
            // A client that is done closes with no code. A page that is closed or loaded again, and
            // a proxy that stops, give another one.
            Ok(Some(Ok(AxumMsg::Close(frame)))) => {
                break frame.is_some_and(|f| f.code != close_code::NORMAL);
            }
            Ok(Some(Err(_)) | None) | Err(_) => break true,
            Ok(Some(Ok(_))) => {}
        }
    };
    here.lost = lost;
    let (rooms, room) = (Arc::clone(rooms), Arc::clone(room));
    drop((here, stream));
    if hosts && lost {
        let keeping = Keeping {
            rooms: &rooms,
            room: &room,
        };
        rooms.keep(&room).await;
        std::mem::forget(keeping);
    }
}

/// Someone whose room socket is open. They leave the room with it, however it ends. A room that its
/// host leaves ends, unless only their connection was lost.
struct Here {
    rooms: Arc<Rooms>,
    room: Arc<Room>,
    id: u32,
    writer: tokio::task::AbortHandle,
    lost: bool,
}

/// A room that waits for its host. It ends when the waiting does before its time, as when the way
/// in that they came by is taken away.
struct Keeping<'a> {
    rooms: &'a Arc<Rooms>,
    room: &'a Arc<Room>,
}

impl Drop for Keeping<'_> {
    fn drop(&mut self) {
        let gone = self.room.lock().host_gone.is_some();
        if gone && tokio::runtime::Handle::try_current().is_ok() {
            self.rooms.end_because(self.room, "The host left the room");
        }
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        if tokio::runtime::Handle::try_current().is_ok() {
            // What the room said last, as why it ended, still goes out.
            let writer = self.writer.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                writer.abort();
            });
            let last = self.rooms.leave(&self.room, self.id);
            if last && !self.lost {
                self.rooms.end_because(&self.room, "The host left the room");
            }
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
        ToGame::Input {
            player,
            buttons,
            axes,
            pressure,
            triggers,
        } => {
            let port = state.port_of(member.id, player)?;
            Some(ToGame::Input {
                player: port,
                buttons,
                axes,
                pressure,
                triggers,
            })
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
        | ToGame::Quit => host.then_some(message),
    }
}

/// What the game says, as someone hears it: rumble is for the controller that drives the seat.
fn told(state: &RoomState, member: &Member, message: FromGame) -> Option<FromGame> {
    match message {
        FromGame::Rumble { player, low, high } => {
            let local = state
                .seats_of(member.id)
                .iter()
                .position(|&seat| seat == player)?;
            Some(FromGame::Rumble {
                player: local,
                low,
                high,
            })
        }
        other => Some(other),
    }
}

/// Runs someone's game socket for a room: each message both ways is held to what they may do
/// ([`admit`], [`told`]).
pub async fn game_socket(
    room: Arc<Room>,
    member: Member,
    here: watch::Receiver<()>,
    client: WebSocket,
    socket: PathBuf,
) {
    let Ok(unix) = tokio::net::UnixStream::connect(&socket).await else {
        return;
    };
    let Ok((upstream, _)) = tokio_tungstenite::client_async("ws://localhost/api/game", unix).await
    else {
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
            let Ok(parsed) = serde_json::from_str::<ToGame>(text.as_str()) else {
                continue;
            };
            if member.role == Role::Host
                && let ToGame::Stream { id, value } = &parsed
                && id == "stream_encoder"
            {
                room.set_encoder(forge_stream::caps::encoder_named(value));
            }
            if let Some(allowed) = admit(&state(), &member, parsed)
                && u_sink
                    .send(TungMsg::Text(allowed.to_text().into()))
                    .await
                    .is_err()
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
        () = gone(here) => {}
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
            stuck: None,
            camera: false,
            mic: false,
            transport: None,
        }
    }

    fn state() -> RoomState {
        RoomState {
            seats: [Some(1), Some(2), Some(1), None],
            members: vec![
                member(1, Role::Host),
                member(2, Role::Player),
                member(3, Role::Viewer),
            ],
            ..RoomState::default()
        }
    }

    fn input(player: usize) -> ToGame {
        let (pressure, triggers) = (vec![7], Some([8, 9]));
        ToGame::Input {
            player,
            buttons: 1,
            axes: [0; 4],
            pressure,
            triggers,
        }
    }

    #[test]
    fn a_players_controller_drives_their_seat_and_no_other() {
        let state = state();
        let guest = member(2, Role::Player);
        assert_eq!(
            admit(&state, &guest, input(0)),
            Some(input(1)),
            "with all that it holds"
        );
        assert_eq!(
            admit(&state, &guest, input(1)),
            None,
            "a second pad has no seat"
        );
        let host = member(1, Role::Host);
        assert!(matches!(
            admit(&state, &host, input(1)),
            Some(ToGame::Input { player: 2, .. })
        ));
    }

    #[test]
    fn a_viewer_drives_nothing_and_only_the_host_runs_the_game() {
        let state = state();
        let viewer = member(3, Role::Viewer);
        assert_eq!(admit(&state, &viewer, input(0)), None);
        let pointer = ToGame::Pointer {
            x: 1,
            y: 1,
            left: true,
            right: false,
            on_screen: true,
        };
        assert_eq!(admit(&state, &viewer, pointer.clone()), None);
        let guest = member(2, Role::Player);
        assert!(admit(&state, &guest, pointer).is_some());
        assert_eq!(admit(&state, &guest, ToGame::Quit), None);
        let view = ToGame::View {
            width: 10,
            height: 10,
            pixel_ratio: 1.0,
        };
        assert_eq!(
            admit(&state, &guest, view.clone()),
            None,
            "the stream is sized for the host"
        );
        assert!(admit(&state, &member(1, Role::Host), view).is_some());
        let plug = ToGame::Plug { players: [true; 4] };
        assert_eq!(
            admit(&state, &member(1, Role::Host), plug),
            None,
            "the room plugs them"
        );
    }

    #[test]
    fn rumble_reaches_the_controller_of_its_seat() {
        let state = state();
        let rumble = |player| FromGame::Rumble {
            player,
            low: 1.0,
            high: 0.0,
        };
        let host = member(1, Role::Host);
        assert_eq!(told(&state, &host, rumble(2)), Some(rumble(1)));
        assert_eq!(told(&state, &member(2, Role::Player), rumble(2)), None);
    }

    fn test_rooms() -> (Arc<Rooms>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let streams = Streams::new(
            dir.path().to_path_buf(),
            Arc::new(|_, _, _, _, _, _| {}),
            Arc::new(|| {}),
        );
        let launcher: Launcher = Arc::new(|_, _| Box::pin(async { Err("unused".into()) }));
        (Rooms::new(streams, launcher, Times::default()), dir)
    }

    /// A room as [`Rooms::open`] makes it, without a game that runs.
    fn open(rooms: &Arc<Rooms>, listed: bool) -> Arc<Room> {
        let host = Host {
            profile_id: "host".into(),
            name: "Host".into(),
            stream_settings: Default::default(),
            persist_saves: true,
        };
        let stream = StreamSummary {
            id: "s1".into(),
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
        };
        let room = rooms
            .make(stream, host, listed, false, "g1", false)
            .expect("a room");
        rooms.lock().insert(room.id.clone(), Arc::clone(&room));
        room
    }

    /// Someone who came by a link.
    fn guest(name: &str) -> Comer {
        Comer {
            profile: None,
            name: name.into(),
            client: "web".into(),
            by_link: true,
        }
    }

    fn profile(id: &str) -> Comer {
        Comer {
            profile: Some(id.into()),
            name: id.into(),
            client: "app".into(),
            by_link: false,
        }
    }

    fn heard(rx: &Inbox) -> Vec<FromRoom> {
        std::iter::from_fn(|| rx.try_next())
            .filter_map(|out| match out {
                Out::Text(text) => FromRoom::parse(&text),
                Out::Binary(_) => None,
            })
            .collect()
    }

    fn knocking(said: &[FromRoom]) -> Option<Vec<Knock>> {
        said.iter().rev().find_map(|m| match m {
            FromRoom::Knocks { knocks } => Some(knocks.clone()),
            _ => None,
        })
    }

    #[test]
    fn the_host_lets_people_in_to_play_or_to_watch() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let (host, rx) = room.join(profile("host"), Coming::Host).expect("the host");
        assert_eq!(knocking(&heard(&rx)), Some(Vec::new()), "no one waits yet");

        let (k1, mut a1) = room.knock("p1", "Alice", Role::Player).expect("a knock");
        let waiting = knocking(&heard(&rx)).expect("the host is asked");
        assert_eq!((waiting.len(), waiting[0].wants), (1, Role::Player));
        room.hear(
            host,
            ToRoom::Admit {
                knock: k1,
                role: Some(Role::Player),
            },
        );
        assert_eq!(a1.try_recv().expect("an answer"), Ok(Role::Player));

        // One who asked to play may be let in to watch, and asks again to play.
        let (k2, mut a2) = room.knock("p2", "Bob", Role::Player).expect("a knock");
        room.hear(
            host,
            ToRoom::Admit {
                knock: k2,
                role: Some(Role::Viewer),
            },
        );
        assert_eq!(a2.try_recv().expect("an answer"), Ok(Role::Viewer));
        assert_eq!(
            room.door("p1", Role::Player),
            Door::Open,
            "who was let in comes back"
        );
        assert_eq!(room.door("p2", Role::Viewer), Door::Open);
        assert_eq!(room.door("p2", Role::Player), Door::Knock);
        assert_eq!(room.door("p3", Role::Player), Door::Knock);
    }

    #[test]
    fn someone_who_was_denied_waits_before_they_ask_again() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let (host, _host_rx) = room.join(profile("host"), Coming::Host).expect("the host");
        let (player, _player_rx) = room.join(guest("Other"), Coming::Player).expect("a player");
        let (knock, mut answer) = room.knock("p1", "Alice", Role::Viewer).expect("a knock");
        room.hear(
            player,
            ToRoom::Admit {
                knock: knock.clone(),
                role: Some(Role::Player),
            },
        );
        assert!(answer.try_recv().is_err(), "only the host answers");
        room.hear(host, ToRoom::Admit { knock, role: None });
        assert!(answer.try_recv().expect("an answer").is_err());
        let Err(why) = room.knock("p1", "Alice", Role::Viewer) else {
            panic!("asked again at once")
        };
        assert!(why.contains("a minute"), "{why}");
        assert!(matches!(room.door("p1", Role::Player), Door::Shut(_)));
        assert_eq!(room.door("p2", Role::Player), Door::Knock, "others may ask");
        assert_eq!(
            room.refusal("p1"),
            None,
            "the host may still give them a link"
        );
        let (alice, _alice_rx) = room
            .join(profile("p1"), Coming::Player)
            .expect("by the link");
        room.leave(alice);
        assert_eq!(
            room.door("p1", Role::Player),
            Door::Open,
            "and then they come back as others do"
        );
    }

    #[test]
    fn who_asks_twice_is_one_card_and_who_goes_away_is_none() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let (_, rx) = room.join(profile("host"), Coming::Host).expect("the host");
        let (_, mut first) = room.knock("p1", "Alice", Role::Player).expect("a knock");
        let (again, _answer) = room.knock("p1", "Alice", Role::Viewer).expect("another");
        assert!(first.try_recv().expect("the first is over").is_err());
        let waiting = knocking(&heard(&rx)).expect("cards");
        assert_eq!((waiting.len(), waiting[0].wants), (1, Role::Viewer));
        room.cancel_knock(&again);
        assert_eq!(knocking(&heard(&rx)), Some(Vec::new()));
        // The door holds so many and no more.
        let _all: Vec<_> = (0..KNOCKS_MAX)
            .map(|n| {
                room.knock(&format!("q{n}"), "Q", Role::Player)
                    .expect("room")
            })
            .collect();
        assert!(room.knock("one more", "Q", Role::Player).is_err());
    }

    #[test]
    fn who_is_sent_away_is_out_with_every_socket_and_stays_out() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let (host, host_rx) = room.join(profile("host"), Coming::Host).expect("the host");
        let (kicked, rx) = room.join(profile("p1"), Coming::Player).expect("a player");
        let ticket = room.lock().people[1].ticket.clone();
        let (_, mut here) = room.ticketed(&ticket).expect("their ticket");
        assert!(!here.has_changed().expect("they are here"));
        let before = room.links();
        rooms.hear(&room, host, ToRoom::Kick { member: kicked });
        assert!(room.ticketed(&ticket).is_none());
        assert!(here.has_changed().is_err(), "their other sockets end");
        here.mark_unchanged();
        assert!(
            matches!(heard(&rx).last(), Some(FromRoom::Ended { .. })),
            "they hear why, last"
        );
        assert!(rx.0.lock().closed);
        assert!(matches!(room.door("p1", Role::Player), Door::Shut(_)));
        assert!(room.refusal("p1").is_some(), "a link does not help");
        assert_eq!(room.links(), before, "no link let them in");

        // A guest is known only by their link, so that one goes.
        let (guest, _guest_rx) = room.join(guest("Guest"), Coming::Player).expect("a guest");
        rooms.hear(&room, host, ToRoom::Kick { member: guest });
        assert!(room.invited(&before.play).is_none() && room.invited(&before.watch).is_none());
        assert!(
            heard(&host_rx)
                .iter()
                .any(|m| matches!(m, FromRoom::Links { links } if *links == room.links()))
        );
    }

    #[test]
    fn a_room_is_seen_when_it_is_listed_or_ones_own() {
        let (rooms, _dir) = test_rooms();
        let solo = open(&rooms, false);
        let shared = open(&rooms, true);
        let ids = |list: Vec<Listed>| {
            list.into_iter()
                .map(|r| (r.id, r.yours))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(rooms.listed_for("other", true)),
            [(shared.id.clone(), None)]
        );
        assert_eq!(
            ids(rooms.listed_for("other", false)),
            [],
            "a profile that plays alone"
        );
        let own = rooms.listed_for("host", true);
        assert_eq!(own.len(), 2);
        assert!(own.iter().all(|r| r.yours == Some(Role::Host)));
        assert_eq!(solo.door("other", Role::Player), Door::Unseen);

        let (_, _host_rx) = shared
            .join(profile("host"), Coming::Host)
            .expect("the host");
        let (_, _rx) = shared
            .join(profile("other"), Coming::Viewer)
            .expect("a viewer");
        let seen = rooms.listed_for("other", true).remove(0);
        assert_eq!(
            (seen.players, seen.people, seen.viewers, seen.seats),
            (1, 2, 1, PLAYERS)
        );
        assert_eq!(seen.yours, Some(Role::Viewer));
    }

    #[test]
    fn a_full_room_takes_its_host_only_and_a_player_without_a_seat_watches() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let mut inside = vec![room.join(profile("host"), Coming::Host).expect("the host")];
        while inside.len() < PEOPLE_MAX {
            inside.push(room.join(guest(""), Coming::Player).expect("a player"));
        }
        assert_eq!(
            room.lock().state.seats,
            [Some(1), Some(2), Some(3), Some(4)]
        );
        let told = heard(&inside[PLAYERS].1);
        assert!(
            told.iter()
                .any(|m| matches!(m, FromRoom::Notice { text } if text.contains("Every seat")))
        );
        assert!(room.join(guest("late"), Coming::Viewer).is_err());
        assert!(room.join(profile("host"), Coming::Host).is_ok());
    }

    #[test]
    fn names_and_lines_are_held_to_their_size() {
        assert_eq!(clean_name("  A\nB\u{202e}C  "), "A B C");
        assert_eq!(clean_name(&"é".repeat(90)).chars().count(), NAME_MAX);
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, true);
        let (id, rx) = room.join(guest("A"), Coming::Viewer).expect("someone");
        for _ in 0..30 {
            room.hear(
                id,
                ToRoom::Chat {
                    text: "é".repeat(MAX_LINE),
                    reply_to: None,
                },
            );
        }
        let lines: Vec<Line> = heard(&rx)
            .into_iter()
            .filter_map(|m| {
                if let FromRoom::Chat(line) = m {
                    Some(line)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(lines.len(), 12, "so many in ten seconds");
        assert!(lines.iter().all(|l| l.text.len() <= MAX_LINE));
    }

    #[test]
    fn someone_who_reads_nothing_is_cut_off() {
        let (tx, rx) = outbox();
        for _ in 0..=TEXT_QUEUE {
            tx.send_text("x".into());
        }
        assert!(rx.0.lock().closed && rx.try_next().is_none());
        let (tx, rx) = outbox();
        let frame: Arc<[u8]> = vec![0; 200 * 1024].into();
        assert_eq!(
            (0..100)
                .filter(|_| tx.send_binary(Arc::clone(&frame)))
                .count(),
            10
        );
        assert!(rx.try_next().is_some());
        assert!(tx.send_binary(frame), "there is room again");
    }

    #[test]
    fn a_camera_that_lost_a_frame_goes_on_at_its_next_key_frame() {
        let (tx, rx) = outbox();
        let camera = |sender: u32, key: u8| {
            let frame =
                forge_stream::room::encode_client_frame(MEDIA_VIDEO, key, &[1, 2, 3]).unwrap();
            tx.send_binary(prefix_sender(sender, &frame).into())
        };
        let voice =
            forge_stream::room::encode_client_frame(forge_stream::room::MEDIA_AUDIO_OPUS, 0, &[1])
                .unwrap();
        assert!(camera(1, 1));
        assert_eq!((0..100).filter(|_| camera(1, 0)).count(), VIDEO_QUEUE - 1);
        assert!(
            tx.send_binary(prefix_sender(1, &voice).into()),
            "a voice still has room"
        );
        while rx.try_next().is_some() {}
        assert!(!camera(1, 0), "this one needs the one that was left out");
        assert!(camera(2, 0), "another camera is whole");
        assert!(camera(1, 1) && camera(1, 0));
    }

    #[test]
    fn times_read_as_words() {
        assert_eq!(in_words(Duration::from_secs(59)), "a minute");
        assert_eq!(in_words(Duration::from_secs(20)), "20 seconds");
        assert_eq!(in_words(Duration::from_secs(599)), "10 minutes");
    }

    #[test]
    fn media_flags_broadcast_and_binary_frames_relay_with_sender_prefix() {
        let (rooms, _dir) = test_rooms();
        let room = open(&rooms, false);
        let (h_id, h_rx) = room.join(guest("Host"), Coming::Host).expect("host");
        let (v_id, v_rx) = room.join(guest("Viewer"), Coming::Viewer).expect("viewer");
        while h_rx.try_next().is_some() {}
        while v_rx.try_next().is_some() {}

        // Media state broadcast.
        room.hear(
            h_id,
            ToRoom::Media {
                camera: true,
                mic: true,
            },
        );
        let Some(Out::Text(state_msg)) = v_rx.try_next() else {
            panic!("expected state")
        };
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
        assert!(
            v_rx.try_next().is_none(),
            "sender must not receive own frame"
        );
        let Some(Out::Binary(got)) = h_rx.try_next() else {
            panic!("expected binary")
        };
        assert_eq!(
            forge_stream::room::decode_server_frame(&got),
            Some((
                v_id,
                forge_stream::room::MEDIA_AUDIO_OPUS,
                0,
                &[9, 8, 7][..]
            ))
        );

        // Malformed / oversized frames are rejected.
        assert!(!room.relay_media(v_id, &[0x99, 0, 1]));
        let oversized = vec![0u8; forge_stream::room::MEDIA_FRAME_MAX + 1];
        assert!(!room.relay_media(v_id, &oversized));
    }
}
