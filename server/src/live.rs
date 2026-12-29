//! **What each front end is told as it happens** (`GET /api/events`, server-sent events), and what
//! it asks of the metadata worker (`POST /api/meta/ask`).

use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::response::sse::Event;
use frontend::meta::link::{Audience, Desk, Tell};
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::auth::AuthIdentity;
use crate::rooms::Listed;

/// The most that a front end may be behind. One that is further is cut off: it connects again,
/// and asks for what it shows.
const BEHIND: usize = 4096;

struct Client {
    to: Sender<Event>,
    who: AuthIdentity,
    /// The live rooms as they were told last, apart from how long each has been running.
    rooms: Option<Vec<Listed>>,
}

/// Everybody who is connected.
#[derive(Default)]
pub struct Live {
    clients: Mutex<HashMap<u64, Client>>,
    last: AtomicU64,
    lists: AtomicU64,
    kids: AtomicU64,
    /// Counts up whenever a way in may be gone, for the sockets that are open ([`Live::gone`]).
    cuts: tokio::sync::watch::Sender<u64>,
}

impl Live {
    fn clients(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Client>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A front end connects. The first thing that it is told is its number, which it asks with.
    pub fn connect(self: &Arc<Self>, who: AuthIdentity, desk: Arc<Desk>) -> Events {
        let number = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (to, events) = channel(BEHIND);
        let _ = to.try_send(Event::default().event("hello").data(number.to_string()));
        self.clients().insert(number, Client { to, who, rooms: None });
        desk.enter(number);
        Events { number, events, live: self.clone(), desk }
    }

    /// Who asks with a number, if it is theirs.
    pub fn is_theirs(&self, number: u64, who: &AuthIdentity) -> bool {
        self.clients().get(&number).is_some_and(|c| {
            c.who.profile_id == who.profile_id
                && c.who.key_id == who.key_id
                && c.who.session_token == who.session_token
        })
    }

    /// Tells what the metadata worker said to those whom it is for.
    pub fn tell(&self, to: Audience, tell: &Tell) {
        let Ok(text) = serde_json::to_string(tell) else { return };
        let event = Event::default().event("meta").data(text);
        match to {
            Audience::One(number) => self.send(event, |n, _| n == number),
            Audience::All => self.send(event, |_, _| true),
        }
    }

    /// Tells everybody that the list of games is a new one. An event without data is none to a
    /// browser, so this one counts them.
    pub fn library_changed(&self) {
        let count = self.lists.fetch_add(1, Ordering::Relaxed) + 1;
        self.send(Event::default().event("library").data(count.to_string()), |_, _| true);
    }

    /// Tells connected front ends that the kids catalog or passkey settings changed.
    pub fn kids_changed(&self) {
        let count = self.kids.fetch_add(1, Ordering::Relaxed) + 1;
        self.send(Event::default().event("kids").data(count.to_string()), |_, _| true);
    }

    /// Broadcasts live server rescan status (`scanning`, `complete`, or `error`) to connected clients.
    pub fn rescan_status(&self, payload: &serde_json::Value) {
        let Ok(text) = serde_json::to_string(payload) else { return };
        self.send(Event::default().event("rescan").data(text), |_, _| true);
    }

    /// Tells each person's front ends the live rooms that they see (`list`), where those are
    /// others than they were told last.
    pub fn rooms_changed(&self, list: impl Fn(&AuthIdentity) -> Vec<Listed>) {
        self.clients().retain(|_, client| {
            let rooms = list(&client.who);
            let at_rest: Vec<Listed> =
                rooms.iter().cloned().map(|room| Listed { running_for: 0, ..room }).collect();
            if client.rooms.as_ref() == Some(&at_rest) {
                return true;
            }
            client.rooms = Some(at_rest);
            let Ok(text) = serde_json::to_string(&rooms) else { return true };
            client.to.try_send(Event::default().event("rooms").data(text)).is_ok()
        });
    }

    /// Tells a person's connected front ends that their saves or savestates changed.
    pub fn saves_changed(&self, profile_id: &str, game_key: &str) {
        self.send(
            Event::default().event("saves").data(game_key.to_owned()),
            |_, client| client.who.profile_id == profile_id,
        );
    }

    /// Cuts off those whose way in is gone, and has the sockets that are open look at theirs.
    pub fn cut(&self, gone: impl Fn(&AuthIdentity) -> bool) {
        self.clients().retain(|_, client| !gone(&client.who));
        self.cuts.send_modify(|count| *count += 1);
    }

    /// What changes whenever a way in may be gone.
    pub fn gone(&self) -> tokio::sync::watch::Receiver<u64> {
        self.cuts.subscribe()
    }

    fn send(&self, event: Event, to: impl Fn(u64, &Client) -> bool) {
        self.clients()
            .retain(|&n, client| !to(n, client) || client.to.try_send(event.clone()).is_ok());
    }
}

/// The events of one front end. It leaves when they are dropped.
pub struct Events {
    number: u64,
    events: Receiver<Event>,
    live: Arc<Live>,
    desk: Arc<Desk>,
}

impl futures_core::Stream for Events {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events.poll_recv(cx).map(|event| event.map(Ok))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.live.clients().remove(&self.number);
        self.desk.leave(self.number);
    }
}
