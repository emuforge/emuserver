//! **Wrong keys**: an address that sends [`TRIES`] of them within a minute is refused until the first
//! of them is a minute old (`EMUSERVER_LOCKOUT_SECONDS` changes the minute). Only keys that name nobody count: a device's key names its record, so
//! one that was revoked, and that its app goes on sending, locks nobody out.
//!
//! This follows SealSkin's `application_keys` (MPL-2.0, the Selkies project).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Wrong keys that an address may send in that time.
pub const TRIES: usize = 5;
/// Addresses that are kept at most.
const SOURCES: usize = 10_000;

pub struct Lockout {
    /// How long a wrong key counts: `EMUSERVER_LOCKOUT_SECONDS`, or a minute.
    window: Duration,
    wrong: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Default for Lockout {
    fn default() -> Self {
        Self { window: Duration::from_secs(60), wrong: Mutex::default() }
    }
}

impl Lockout {
    pub fn from_env() -> Self {
        let set = std::env::var("EMUSERVER_LOCKOUT_SECONDS").ok().and_then(|v| v.trim().parse().ok());
        let window = set.filter(|s| (1..=86_400).contains(s)).map_or(Self::default().window, Duration::from_secs);
        Self { window, ..Self::default() }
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
    fn a_minute_ends_it() {
        let lockout = Lockout::default();
        let Some(before) = Instant::now().checked_sub(lockout.window) else { return };
        lockout.lock().insert("a".into(), vec![before; TRIES]);
        assert_eq!(lockout.left("a"), None);
        lockout.count("b");
        assert!(!lockout.lock().contains_key("a"), "and it is forgotten");
    }
}
