//! **Wrong keys**: an address that sends [`TRIES`] of them within a minute is refused until the first
//! of them is a minute old (`EMUSERVER_LOCKOUT_SECONDS` changes the minute). Only keys that name nobody count: a device's key names its record, so
//! one that was revoked, and that its app goes on sending, locks nobody out.
//!
//! **Bans**: an address on the internet that sends [`GUESSES`] different keys that are none within an hour
//! gets no answer but a refusal for an hour (`EMUSERVER_BAN_SECONDS`, `0` for never), as fail2ban would
//! do it. One wrong key sent again and again, as by an app that was paired with another server, is one.
//!
//! This follows SealSkin's `application_keys` (MPL-2.0, the Selkies project).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Wrong keys that an address may send in that time.
pub const TRIES: usize = 5;
/// Different wrong keys that an address may send within [`GUESSED`] before it is banned.
pub const GUESSES: usize = 10;
const GUESSED: Duration = Duration::from_secs(3600);
/// Addresses that are kept at most.
const SOURCES: usize = 10_000;

pub struct Lockout {
    /// How long a wrong key counts: `EMUSERVER_LOCKOUT_SECONDS`, or a minute.
    window: Duration,
    wrong: Mutex<HashMap<String, Vec<Instant>>>,
    /// How long a ban is: `EMUSERVER_BAN_SECONDS`, or an hour. None where it is `0`.
    ban: Option<Duration>,
    guesses: Mutex<HashMap<String, Guesses>>,
}

/// The wrong keys of one address, by their fingerprints, and since when it is banned.
#[derive(Default)]
struct Guesses {
    keys: Vec<(Instant, String)>,
    banned: Option<Instant>,
}

impl Default for Lockout {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(60),
            wrong: Mutex::default(),
            ban: Some(Duration::from_secs(3600)),
            guesses: Mutex::default(),
        }
    }
}

impl Lockout {
    pub fn from_env() -> Self {
        let set = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let usual = Self::default();
        let window = set("EMUSERVER_LOCKOUT_SECONDS").filter(|s| (1..=86_400).contains(s));
        let ban = match set("EMUSERVER_BAN_SECONDS") {
            Some(0) => None,
            Some(seconds) => Some(Duration::from_secs(seconds.min(365 * 86_400))),
            None => usual.ban,
        };
        Self { window: window.map_or(usual.window, Duration::from_secs), ban, ..usual }
    }

    fn guesses(&self) -> MutexGuard<'_, HashMap<String, Guesses>> {
        self.guesses.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An address on the internet sent a key that is none. For how many seconds it is banned, where
    /// this was one too many.
    pub fn guess(&self, source: &str, key: &str) -> Option<u64> {
        let ban = self.ban?;
        let mut all = self.guesses();
        all.retain(|_, of| {
            of.keys.retain(|(at, _)| at.elapsed() < GUESSED);
            of.banned = of.banned.filter(|at| at.elapsed() < ban);
            of.banned.is_some() || !of.keys.is_empty()
        });
        if all.len() >= SOURCES && !all.contains_key(source) {
            return None;
        }
        let of = all.entry(source.to_owned()).or_default();
        let key = crate::auth::sha256_hex(key.as_bytes());
        if of.banned.is_some() || of.keys.iter().any(|(_, known)| *known == key) {
            return None;
        }
        of.keys.push((Instant::now(), key));
        if of.keys.len() < GUESSES {
            return None;
        }
        of.keys.clear();
        of.banned = Some(Instant::now());
        Some(ban.as_secs())
    }

    /// How many seconds an address is still banned, where it is.
    pub fn banned(&self, source: &str) -> Option<u64> {
        let left = self.ban?.checked_sub(self.guesses().get(source)?.banned?.elapsed())?;
        Some(left.as_secs() + 1)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<Instant>>> {
        self.wrong.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An address sent a wrong key.
    pub fn count(&self, source: &str) {
        let mut wrong = self.lock();
        wrong.retain(|_, at| {
            at.retain(|at| at.elapsed() < self.window);
            !at.is_empty()
        });
        if wrong.len() < SOURCES || wrong.contains_key(source) {
            wrong.entry(source.to_owned()).or_default().push(Instant::now());
        }
    }

    /// How many seconds an address is still refused, where it is.
    pub fn left(&self, source: &str) -> Option<u64> {
        let wrong = self.lock();
        let recent: Vec<Duration> =
            wrong.get(source)?.iter().map(Instant::elapsed).filter(|age| *age < self.window).collect();
        let last = recent.len().checked_sub(TRIES)?;
        Some((self.window - recent[last]).as_secs() + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_wrong_keys_lock_their_own_address_out_and_no_other() {
        let lockout = Lockout::default();
        for _ in 0..TRIES - 1 {
            lockout.count("a");
        }
        assert_eq!(lockout.left("a"), None);
        lockout.count("a");
        assert!(lockout.left("a").is_some_and(|s| (59..=61).contains(&s)));
        assert_eq!(lockout.left("b"), None);
    }

    #[test]
    fn ten_different_wrong_keys_ban_an_address_and_one_again_and_again_does_not() {
        let lockout = Lockout::default();
        for _ in 0..100 {
            assert_eq!(lockout.guess("app", "efk_old_key"), None);
        }
        assert_eq!(lockout.banned("app"), None);
        for i in 1..GUESSES {
            assert_eq!(lockout.guess("a", &format!("efr_{i}")), None);
        }
        assert_eq!(lockout.banned("a"), None);
        assert_eq!(lockout.guess("a", "efr_0"), Some(3600));
        assert!(lockout.banned("a").is_some_and(|s| (3599..=3601).contains(&s)));
        assert_eq!(lockout.banned("b"), None);

        // It ends, and what led to it is forgotten.
        let Some(before) = Instant::now().checked_sub(Duration::from_secs(3601)) else { return };
        lockout.guesses().get_mut("a").unwrap().banned = Some(before);
        assert_eq!(lockout.banned("a"), None);
        assert_eq!(lockout.guess("a", "efr_1"), None);

        let never = Lockout { ban: None, ..Lockout::default() };
        assert!((0..50).all(|i| never.guess("a", &format!("efr_{i}")).is_none()));
        assert_eq!(never.banned("a"), None);
    }

    #[test]
    fn a_minute_ends_it() {
        let lockout = Lockout::default();
        let Some(before) = Instant::now().checked_sub(lockout.window) else { return };
        lockout.lock().insert("a".into(), vec![before; TRIES]);
        assert_eq!(lockout.left("a"), None);
        lockout.count("b");
        assert!(!lockout.lock().contains_key("a"), "and it is forgotten");
    }
}
