//! Fine-grained access control for `emuserver`: key roles (`admin`, `user`, `kids`, `kiosk`),
//! per-system restrictions, kiosk tiers, and passkey-protected kids catalog management.

use std::collections::HashSet;

use frontend::SYSTEMS;
use frontend::library::Entry;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::auth::{Capabilities, constant_time_eq, random_hex, sha256_hex};
use crate::shelf;

/// Storage key in `kv` for the salted SHA-256 kids passkey hash.
const KIDS_PASSKEY_KV: &str = "kids_passkey_hash";

/// Shared scope for the household kids catalog (visible to all `kids` keys in addition to any
/// profile-specific additions).
pub const SHARED_KIDS_SCOPE: &str = "*";

/// Effective role assigned to a session or API key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    #[default]
    User,
    Kids,
    Kiosk,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
            Self::Kids => "kids",
            Self::Kiosk => "kiosk",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "admin" => Some(Self::Admin),
            "user" => Some(Self::User),
            "kids" => Some(Self::Kids),
            "kiosk" => Some(Self::Kiosk),
            _ => None,
        }
    }
}

/// Configurable launch tier for a `kiosk`-scoped key or account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KioskTier {
    /// Only the single pinned title (`allowed_games[0]`) is visible and launchable.
    SingleGame,
    /// Only games listed in `allowed_games` (and `allowed_systems`, if set) are visible/launchable.
    #[default]
    Curated,
    /// All games within `allowed_systems` (or the whole library if `allowed_systems` is null).
    Systems,
    /// Full library browsing and launching inside a locked-down kiosk shell.
    Full,
}

impl KioskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleGame => "single_game",
            Self::Curated => "curated",
            Self::Systems => "systems",
            Self::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "single_game" | "single-game" | "single" => Some(Self::SingleGame),
            "curated" => Some(Self::Curated),
            "systems" => Some(Self::Systems),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// Strictness rank (`SingleGame` = 0 narrowest, `Full` = 3 widest) for policy intersection.
    pub fn rank(self) -> u8 {
        match self {
            Self::SingleGame => 0,
            Self::Curated => 1,
            Self::Systems => 2,
            Self::Full => 3,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Policy attached when `role == Role::Kiosk`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KioskPolicy {
    pub tier: KioskTier,
    pub allowed_games: Vec<String>,
    pub allow_save_states: bool,
    pub allow_settings: bool,
    pub auto_launch: bool,
}

/// Policy attached when `role == Role::Kids`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KidsPolicy {
    pub passkey_configured: bool,
    pub allow_favorites_edit: bool,
    pub allow_save_delete: bool,
    #[serde(default = "default_true")]
    pub allow_save_states: bool,
    pub allow_settings: bool,
}

impl Default for KidsPolicy {
    fn default() -> Self {
        Self {
            passkey_configured: false,
            allow_favorites_edit: false,
            allow_save_delete: false,
            allow_save_states: true,
            allow_settings: false,
        }
    }
}

/// Shared permission schema serialized on `/api/me`, `/api/auth/login`, `/api/server/info`,
/// `/api/server/profiles`, and `/api/server/keys`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyPermissions {
    pub role: Role,
    pub can_issue_keys: bool,
    pub allow_web: bool,
    pub allow_app: bool,
    pub allow_stream: bool,
    pub allow_download: bool,
    pub allow_multiplayer: bool,
    /// `None` allows all systems. `Some(list)` restricts access to those canonical system folder IDs.
    pub allowed_systems: Option<Vec<String>>,
    pub kiosk: Option<KioskPolicy>,
    pub kids: Option<KidsPolicy>,
}

impl Default for KeyPermissions {
    fn default() -> Self {
        Self {
            role: Role::User,
            can_issue_keys: false,
            allow_web: true,
            allow_app: true,
            allow_stream: true,
            allow_download: true,
            allow_multiplayer: true,
            allowed_systems: None,
            kiosk: None,
            kids: None,
        }
    }
}

impl KeyPermissions {
    /// Unrestricted admin permissions (used by the server key and admin sessions).
    pub fn full_admin() -> Self {
        Self { role: Role::Admin, can_issue_keys: true, ..Self::default() }
    }

    /// Standard unrestricted player permissions.
    pub fn default_user() -> Self {
        Self::default()
    }

    /// Default permissions for a profile based on its admin flag.
    pub fn for_profile(is_admin: bool) -> Self {
        if is_admin { Self::full_admin() } else { Self::default_user() }
    }

    /// Legacy flat capability view kept alongside `permissions`.
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            allow_web: self.allow_web,
            allow_app: self.allow_app,
            allow_download: self.allow_download,
            allow_stream: self.allow_stream,
            allow_multiplayer: self.allow_multiplayer,
        }
    }

    /// Normalizes fields and enforces that a key bound to a non-admin profile cannot hold `admin`.
    pub fn normalize(&mut self, profile_is_admin: bool, passkey_configured: bool) {
        if !profile_is_admin && self.role == Role::Admin {
            self.role = Role::User;
        }
        if let Some(systems) = &mut self.allowed_systems {
            let mut seen = HashSet::new();
            let mut clean = Vec::with_capacity(systems.len());
            for raw in systems.drain(..) {
                let s = raw.trim().to_ascii_lowercase();
                if !s.is_empty() && seen.insert(s.clone()) {
                    clean.push(s);
                }
            }
            *systems = clean;
        }
        if self.role == Role::Kiosk {
            let kiosk = self.kiosk.get_or_insert_with(KioskPolicy::default);
            let mut seen = HashSet::new();
            let mut clean = Vec::with_capacity(kiosk.allowed_games.len());
            for raw in kiosk.allowed_games.drain(..) {
                let g = raw.trim().to_owned();
                let key = g.to_ascii_lowercase();
                if !g.is_empty() && seen.insert(key) {
                    clean.push(g);
                }
            }
            kiosk.allowed_games = clean;
            self.kids = None;
        } else if self.role == Role::Kids {
            let kids = self.kids.get_or_insert_with(KidsPolicy::default);
            kids.passkey_configured = passkey_configured;
            self.kiosk = None;
        } else {
            self.kiosk = None;
            self.kids = None;
        }
    }

    /// Compares effective permissions while ignoring the server-global `passkey_configured` bit.
    pub fn same_policy(&self, other: &Self) -> bool {
        let strip = |p: &Self| {
            let mut copy = p.clone();
            if let Some(kids) = &mut copy.kids {
                kids.passkey_configured = false;
            }
            copy
        };
        strip(self) == strip(other)
    }

    /// Whether a canonical system folder (e.g. `"nes"`, `"snes"`, `"psx"`) is permitted.
    pub fn allows_system(&self, system_folder: &str) -> bool {
        match &self.allowed_systems {
            None => true,
            Some(list) => list.iter().any(|s| s.eq_ignore_ascii_case(system_folder)),
        }
    }

    /// Whether an emulator ID (e.g. `"nesemu"`, `"mdemu"`) handles at least one permitted system.
    pub fn allows_emulator(&self, emulator_id: &str) -> bool {
        if self.allowed_systems.is_none() {
            return true;
        }
        SYSTEMS
            .iter()
            .any(|sys| sys.emulator_id() == Some(emulator_id) && self.allows_system(sys.folder))
    }

    /// Whether the caller may edit profile settings, hotkeys, or small config files.
    pub fn can_edit_settings(&self) -> bool {
        match self.role {
            Role::Kiosk => self.kiosk.as_ref().is_some_and(|k| k.allow_settings),
            Role::Kids => self.kids.as_ref().is_some_and(|k| k.allow_settings),
            Role::Admin | Role::User => true,
        }
    }

    /// Whether the caller may create or load savestates.
    pub fn can_use_save_states(&self) -> bool {
        match self.role {
            Role::Kiosk => self.kiosk.as_ref().is_some_and(|k| k.allow_save_states),
            Role::Kids => self.kids.as_ref().is_none_or(|k| k.allow_save_states),
            Role::Admin | Role::User => true,
        }
    }

    /// Strictly intersects a child policy with `self` (the parent profile policy or issuing key
    /// policy) so a child key can never escalate role, capabilities, allowed systems, kiosk tier,
    /// or kids permissions above its parent.
    pub fn intersect(&self, child: &Self, passkey_configured: bool) -> Self {
        let role = match self.role {
            Role::Kids => Role::Kids,
            Role::Kiosk => Role::Kiosk,
            Role::User => {
                if child.role == Role::Admin {
                    Role::User
                } else {
                    child.role
                }
            }
            Role::Admin => child.role,
        };
        let allowed_systems = match (&self.allowed_systems, &child.allowed_systems) {
            (None, None) => None,
            (Some(p), None) => Some(p.clone()),
            (None, Some(c)) => Some(c.clone()),
            (Some(p), Some(c)) => Some(
                p.iter()
                    .filter(|s| c.iter().any(|cs| cs.eq_ignore_ascii_case(s)))
                    .cloned()
                    .collect(),
            ),
        };
        let kiosk = if role == Role::Kiosk {
            Some(match (&self.kiosk, &child.kiosk) {
                (Some(pk), Some(ck)) => {
                    let tier = if pk.tier.rank() <= ck.tier.rank() { pk.tier } else { ck.tier };
                    let allowed_games = match pk.tier {
                        KioskTier::SingleGame => pk.allowed_games.iter().take(1).cloned().collect(),
                        KioskTier::Curated => {
                            if ck.allowed_games.is_empty() {
                                pk.allowed_games.clone()
                            } else {
                                pk.allowed_games
                                    .iter()
                                    .filter(|g| {
                                        let g_norm = normalize_game_key(g);
                                        ck.allowed_games
                                            .iter()
                                            .any(|cg| normalize_game_key(cg) == g_norm)
                                    })
                                    .cloned()
                                    .collect()
                            }
                        }
                        KioskTier::Systems | KioskTier::Full => ck.allowed_games.clone(),
                    };
                    KioskPolicy {
                        tier,
                        allowed_games,
                        allow_save_states: pk.allow_save_states && ck.allow_save_states,
                        allow_settings: pk.allow_settings && ck.allow_settings,
                        auto_launch: pk.auto_launch || ck.auto_launch,
                    }
                }
                (Some(pk), None) => pk.clone(),
                (None, Some(ck)) => ck.clone(),
                (None, None) => KioskPolicy::default(),
            })
        } else {
            None
        };
        let kids = if role == Role::Kids {
            Some(match (&self.kids, &child.kids) {
                (Some(pk), Some(ck)) => KidsPolicy {
                    passkey_configured,
                    allow_favorites_edit: pk.allow_favorites_edit && ck.allow_favorites_edit,
                    allow_save_delete: pk.allow_save_delete && ck.allow_save_delete,
                    allow_save_states: pk.allow_save_states && ck.allow_save_states,
                    allow_settings: pk.allow_settings && ck.allow_settings,
                },
                (Some(pk), None) => KidsPolicy { passkey_configured, ..pk.clone() },
                (None, Some(ck)) => KidsPolicy { passkey_configured, ..ck.clone() },
                (None, None) => KidsPolicy { passkey_configured, ..KidsPolicy::default() },
            })
        } else {
            None
        };
        let mut out = Self {
            role,
            can_issue_keys: self.can_issue_keys && child.can_issue_keys,
            allow_web: self.allow_web && child.allow_web,
            allow_app: self.allow_app && child.allow_app,
            allow_stream: self.allow_stream && child.allow_stream,
            allow_download: self.allow_download && child.allow_download,
            allow_multiplayer: self.allow_multiplayer && child.allow_multiplayer,
            allowed_systems,
            kiosk,
            kids,
        };
        out.normalize(self.role == Role::Admin, passkey_configured);
        out
    }

    /// Whether the caller may delete saves.
    pub fn can_delete_saves(&self) -> bool {
        match self.role {
            Role::Kiosk => false,
            Role::Kids => self.kids.as_ref().is_some_and(|k| k.allow_save_delete),
            _ => true,
        }
    }

    /// Evaluates whether a game entry on the shelf is visible and launchable under this policy.
    pub fn check_game(
        &self,
        game_id: &str,
        entry: &Entry,
        kids_keys: &HashSet<String>,
    ) -> Result<(), &'static str> {
        let system_folder = SYSTEMS[entry.system].folder;
        if !self.allows_system(system_folder) {
            return Err("system not permitted for this key");
        }
        match self.role {
            Role::Admin | Role::User => Ok(()),
            Role::Kids => {
                if game_matches_any(game_id, entry, kids_keys) {
                    Ok(())
                } else {
                    Err("game not permitted in kids mode")
                }
            }
            Role::Kiosk => {
                let policy = self.kiosk.as_ref();
                let tier = policy.map_or(KioskTier::Curated, |k| k.tier);
                match tier {
                    KioskTier::Systems | KioskTier::Full => Ok(()),
                    KioskTier::SingleGame => {
                        let first = policy
                            .and_then(|k| k.allowed_games.first())
                            .map(|s| s.trim().to_ascii_lowercase());
                        let Some(target) = first.filter(|s| !s.is_empty()) else {
                            return Err("kiosk single_game tier has no pinned game configured");
                        };
                        let one: HashSet<String> = std::iter::once(target).collect();
                        if game_matches_any(game_id, entry, &one) {
                            Ok(())
                        } else {
                            Err("game not permitted for this kiosk key")
                        }
                    }
                    KioskTier::Curated => {
                        let allowed: HashSet<String> = policy
                            .into_iter()
                            .flat_map(|k| k.allowed_games.iter())
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if game_matches_any(game_id, entry, &allowed) {
                            Ok(())
                        } else {
                            Err("game not permitted for this kiosk key")
                        }
                    }
                }
            }
        }
    }
}

/// Canonical favorite key matching `frontend::home::favorite_key(entry.system, &plain)`.
pub fn canonical_game_key(entry: &Entry) -> String {
    let plain = frontend::groups::plain(&entry.name());
    frontend::home::favorite_key(entry.system, &plain)
}

/// Checks whether `game_id` / `entry` matches any normalized (lowercase) identifier in `allowed`.
/// Supports file `game_id`, `save_key`, canonical `favorite_key(system, plain_title)`, and
/// `favorite_key(system, raw_name)`.
pub fn game_matches_any(game_id: &str, entry: &Entry, allowed: &HashSet<String>) -> bool {
    if allowed.is_empty() {
        return false;
    }
    if allowed.contains(&game_id.to_ascii_lowercase()) {
        return true;
    }
    let save_key = shelf::save_key(game_id, entry).to_ascii_lowercase();
    if allowed.contains(&save_key) {
        return true;
    }
    let canonical = canonical_game_key(entry);
    if allowed.contains(&canonical) {
        return true;
    }
    let raw_fav = frontend::home::favorite_key(entry.system, &entry.name());
    allowed.contains(&raw_fav)
}

/// Normalizes a client-supplied kids/favorite game key to lowercase trimmed form.
pub fn normalize_game_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((sys, title)) = trimmed.split_once(':') {
        let sys_clean = sys.trim().to_ascii_lowercase();
        let plain_title = frontend::groups::plain(title);
        if !sys_clean.is_empty() && !plain_title.is_empty() {
            return format!("{sys_clean}:{plain_title}");
        }
    }
    trimmed.to_ascii_lowercase()
}

/// Parses a profile's stored baseline policy (`role`, `permissions`, `is_admin`, `can_issue_keys`).
pub fn parse_profile_policy(
    profile_id: &str,
    role_col: &str,
    perms_json: &str,
    is_admin: bool,
    can_issue_keys: bool,
    passkey_configured: bool,
) -> KeyPermissions {
    if profile_id == "admin" {
        return KeyPermissions::full_admin();
    }
    let mut perms = if !perms_json.trim().is_empty() {
        serde_json::from_str::<KeyPermissions>(perms_json)
            .unwrap_or_else(|_| KeyPermissions::for_profile(is_admin))
    } else {
        KeyPermissions::for_profile(is_admin)
    };
    if is_admin {
        perms.role = Role::Admin;
    } else if !role_col.trim().is_empty()
        && let Some(role) = Role::parse(role_col)
    {
        perms.role = role;
    }
    perms.can_issue_keys = can_issue_keys;
    perms.normalize(is_admin, passkey_configured);
    perms
}

/// Parses stored `role` and `permissions` columns from `api_keys` with safe defaults for older
/// databases where both columns are empty. An empty `role_col` means the key inherits its
/// profile's current role dynamically; an explicit role pins it (still capped by the profile).
pub fn parse_stored_permissions(
    role_col: &str,
    perms_json: &str,
    profile_is_admin: bool,
    passkey_configured: bool,
) -> KeyPermissions {
    let mut perms = if !perms_json.trim().is_empty() {
        serde_json::from_str::<KeyPermissions>(perms_json)
            .unwrap_or_else(|_| KeyPermissions::for_profile(profile_is_admin))
    } else {
        let mut p = KeyPermissions::for_profile(profile_is_admin);
        p.can_issue_keys = false;
        p
    };
    if role_col.trim().is_empty() {
        perms.role = if profile_is_admin { Role::Admin } else { Role::User };
    } else if let Some(role) = Role::parse(role_col) {
        perms.role = role;
    }
    perms.normalize(profile_is_admin, passkey_configured);
    perms
}

/// One game entry stored in the Kids catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KidsGameEntry {
    pub key: String,
    pub game_id: String,
    pub system: String,
    pub title: String,
    pub added_at: i64,
}

/// Creates access-control tables (`kids_games`) if missing.
pub fn init_tables(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS kids_games (
             scope TEXT NOT NULL DEFAULT '*',
             game_key TEXT NOT NULL,
             game_id TEXT NOT NULL DEFAULT '',
             system TEXT NOT NULL DEFAULT '',
             title TEXT NOT NULL DEFAULT '',
             added_at INTEGER NOT NULL,
             PRIMARY KEY (scope, game_key)
         );",
    )
    .map_err(|e| format!("init access tables: {e}"))
}

/// Whether a server-side kids mode exit passkey is currently set.
pub fn passkey_configured(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT value FROM kv WHERE key = ?1",
        params![KIDS_PASSKEY_KV],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .is_some_and(|v| !v.trim().is_empty())
}

/// Sets or clears (`None` or empty string) the server-side kids mode passkey.
/// Returns `Ok(passkey_configured)`.
pub fn set_passkey(conn: &Connection, passkey: Option<&str>) -> Result<bool, String> {
    let clean = passkey.map(str::trim).filter(|s| !s.is_empty());
    let Some(secret) = clean else {
        conn.execute("DELETE FROM kv WHERE key = ?1", params![KIDS_PASSKEY_KV])
            .map_err(|e| format!("clear kids passkey: {e}"))?;
        return Ok(false);
    };
    if secret.len() > 128 {
        return Err("passkey must be at most 128 characters".into());
    }
    let salt = random_hex(16)?;
    let digest = sha256_hex(format!("emuserver-kids-passkey:{salt}:{secret}").as_bytes());
    let stored = format!("{salt}:{digest}");
    conn.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![KIDS_PASSKEY_KV, stored],
    )
    .map_err(|e| format!("save kids passkey: {e}"))?;
    Ok(true)
}

/// Verifies a candidate passkey against the stored salted SHA-256 hash.
/// Returns `true` if no passkey is configured.
pub fn verify_passkey(conn: &Connection, candidate: &str) -> bool {
    let stored: Option<String> = conn
        .query_row("SELECT value FROM kv WHERE key = ?1", params![KIDS_PASSKEY_KV], |r| r.get(0))
        .ok()
        .filter(|v: &String| !v.trim().is_empty());
    let Some(stored) = stored else {
        return true;
    };
    let Some((salt, expected)) = stored.split_once(':') else {
        return false;
    };
    let actual = sha256_hex(format!("emuserver-kids-passkey:{salt}:{}", candidate.trim()).as_bytes());
    constant_time_eq(actual.as_bytes(), expected.as_bytes())
}

/// Lists kids catalog entries. When `profile_id` is `Some(id)` (not `"*"`), returns the union of
/// the shared `"*"` catalog and that profile's entries (deduplicated by `key`).
pub fn list_kids_games(conn: &Connection, profile_id: Option<&str>) -> Vec<KidsGameEntry> {
    let scope = profile_id.map(str::trim).filter(|s| !s.is_empty() && *s != SHARED_KIDS_SCOPE);
    let rows: Vec<KidsGameEntry> = if let Some(pid) = scope {
        let Ok(mut stmt) = conn.prepare(
            "SELECT game_key, game_id, system, title, added_at
             FROM kids_games
             WHERE scope = ?1 OR scope = ?2
             ORDER BY added_at ASC, game_key ASC",
        ) else {
            return Vec::new();
        };
        let Ok(mapped) = stmt.query_map(params![SHARED_KIDS_SCOPE, pid], |r| {
            Ok(KidsGameEntry {
                key: r.get(0)?,
                game_id: r.get(1)?,
                system: r.get(2)?,
                title: r.get(3)?,
                added_at: r.get(4)?,
            })
        }) else {
            return Vec::new();
        };
        mapped.flatten().collect()
    } else {
        let Ok(mut stmt) = conn.prepare(
            "SELECT game_key, game_id, system, title, added_at
             FROM kids_games
             WHERE scope = ?1
             ORDER BY added_at ASC, game_key ASC",
        ) else {
            return Vec::new();
        };
        let Ok(mapped) = stmt.query_map(params![SHARED_KIDS_SCOPE], |r| {
            Ok(KidsGameEntry {
                key: r.get(0)?,
                game_id: r.get(1)?,
                system: r.get(2)?,
                title: r.get(3)?,
                added_at: r.get(4)?,
            })
        }) else {
            return Vec::new();
        };
        mapped.flatten().collect()
    };
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(rows.len());
    for entry in rows {
        if seen.insert(entry.key.to_ascii_lowercase()) {
            out.push(entry);
        }
    }
    out
}

/// Normalized set of allowed kids identifiers (`game_key` and non-empty `game_id`) for a profile.
pub fn kids_key_set(conn: &Connection, profile_id: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for entry in list_kids_games(conn, Some(profile_id)) {
        if !entry.key.is_empty() {
            set.insert(entry.key.to_ascii_lowercase());
        }
        if !entry.game_id.is_empty() {
            set.insert(entry.game_id.to_ascii_lowercase());
        }
    }
    set
}

/// Adds or updates a game in the kids catalog for `scope` (`"*"` for shared household list or a
/// specific `profile_id`).
pub fn add_kids_game(
    conn: &Connection,
    scope: &str,
    key: &str,
    game_id: &str,
    system: &str,
    title: &str,
    now_secs: i64,
) -> Result<String, String> {
    let norm = normalize_game_key(key);
    if norm.is_empty() {
        return Err("game key cannot be empty".into());
    }
    let clean_scope = if scope.trim().is_empty() { SHARED_KIDS_SCOPE } else { scope.trim() };
    conn.execute(
        "INSERT INTO kids_games (scope, game_key, game_id, system, title, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(scope, game_key) DO UPDATE SET
             game_id = CASE WHEN excluded.game_id != '' THEN excluded.game_id ELSE kids_games.game_id END,
             system = CASE WHEN excluded.system != '' THEN excluded.system ELSE kids_games.system END,
             title = CASE WHEN excluded.title != '' THEN excluded.title ELSE kids_games.title END",
        params![clean_scope, norm, game_id.trim(), system.trim().to_ascii_lowercase(), title.trim(), now_secs],
    )
    .map_err(|e| format!("add kids game: {e}"))?;
    Ok(norm)
}

/// Removes a game from the kids catalog by normalized key or `game_id`.
pub fn remove_kids_game(
    conn: &Connection,
    scope: &str,
    key: Option<&str>,
    game_id: Option<&str>,
) -> bool {
    let clean_scope = if scope.trim().is_empty() { SHARED_KIDS_SCOPE } else { scope.trim() };
    let mut removed = 0usize;
    if let Some(raw_key) = key.filter(|s| !s.trim().is_empty()) {
        let norm = normalize_game_key(raw_key);
        removed += conn
            .execute(
                "DELETE FROM kids_games WHERE scope = ?1 AND (game_key = ?2 OR game_key = ?3)",
                params![clean_scope, norm, raw_key.trim().to_ascii_lowercase()],
            )
            .unwrap_or(0);
    }
    if let Some(gid) = game_id.filter(|s| !s.trim().is_empty()) {
        removed += conn
            .execute(
                "DELETE FROM kids_games WHERE scope = ?1 AND (game_id = ?2 OR game_key = ?2)",
                params![clean_scope, gid.trim()],
            )
            .unwrap_or(0);
    }
    removed > 0
}

/// Replaces all kids catalog entries for `scope`.
pub fn replace_kids_games(
    conn: &Connection,
    scope: &str,
    entries: &[(String, String, String, String)],
    now_secs: i64,
) -> Result<(), String> {
    let clean_scope = if scope.trim().is_empty() { SHARED_KIDS_SCOPE } else { scope.trim() };
    conn.execute("DELETE FROM kids_games WHERE scope = ?1", params![clean_scope])
        .map_err(|e| format!("clear kids games: {e}"))?;
    for (key, game_id, system, title) in entries {
        let norm = normalize_game_key(key);
        if norm.is_empty() {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO kids_games (scope, game_key, game_id, system, title, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![clean_scope, norm, game_id.trim(), system.trim().to_ascii_lowercase(), title.trim(), now_secs],
        )
        .map_err(|e| format!("insert kids game: {e}"))?;
    }
    Ok(())
}

/// Removes profile-scoped kids entries when a profile is deleted.
pub fn delete_profile_kids_games(conn: &Connection, profile_id: &str) {
    let _ = conn.execute("DELETE FROM kids_games WHERE scope = ?1", params![profile_id]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(system_folder: &str, name: &str) -> Entry {
        let system = frontend::system(system_folder).expect("known system");
        Entry {
            system,
            path: PathBuf::from(format!("/roms/{system_folder}/{name}.rom")),
            size: 1024,
            modified: 0,
            title: None,
            id_kind: frontend::library::IdKind::None,
            identity: None,
            failed: None,
            plays: 0,
            played: None,
        }
    }

    #[test]
    fn non_admin_profile_caps_admin_role_to_user() {
        let mut perms = KeyPermissions::full_admin();
        perms.normalize(false, false);
        assert_eq!(perms.role, Role::User);
    }

    #[test]
    fn allowed_systems_filters_games_and_emulators() {
        let mut perms = KeyPermissions {
            role: Role::User,
            allowed_systems: Some(vec!["NES".into(), "gba".into()]),
            ..KeyPermissions::default()
        };
        perms.normalize(false, false);
        assert!(perms.allows_system("nes"));
        assert!(perms.allows_system("gba"));
        assert!(!perms.allows_system("snes"));
        assert!(perms.allows_emulator("nesemu"));
        assert!(!perms.allows_emulator("snesemu"));

        let nes = entry("nes", "Super Mario Bros.");
        let snes = entry("snes", "Super Metroid");
        let empty = HashSet::new();
        assert!(perms.check_game("id1", &nes, &empty).is_ok());
        assert!(perms.check_game("id2", &snes, &empty).is_err());
    }

    #[test]
    fn kiosk_tiers_enforce_single_game_curated_systems_and_full() {
        let mario = entry("nes", "Super Mario Bros.");
        let zelda = entry("nes", "The Legend of Zelda");
        let metroid = entry("snes", "Super Metroid");
        let empty = HashSet::new();

        let single = KeyPermissions {
            role: Role::Kiosk,
            kiosk: Some(KioskPolicy {
                tier: KioskTier::SingleGame,
                allowed_games: vec!["nes:super mario bros".into(), "id_zelda".into()],
                allow_save_states: false,
                allow_settings: false,
                auto_launch: true,
            }),
            ..KeyPermissions::default()
        };
        assert!(single.check_game("id_mario", &mario, &empty).is_ok());
        assert!(single.check_game("id_zelda", &zelda, &empty).is_err());
        assert!(!single.can_edit_settings());
        assert!(!single.can_use_save_states());
        assert!(!single.can_delete_saves());

        let curated = KeyPermissions {
            role: Role::Kiosk,
            kiosk: Some(KioskPolicy {
                tier: KioskTier::Curated,
                allowed_games: vec!["nes:super mario bros".into(), "id_zelda".into()],
                allow_save_states: true,
                allow_settings: false,
                auto_launch: false,
            }),
            ..KeyPermissions::default()
        };
        assert!(curated.check_game("id_mario", &mario, &empty).is_ok());
        assert!(curated.check_game("id_zelda", &zelda, &empty).is_ok());
        assert!(curated.check_game("id_metroid", &metroid, &empty).is_err());
        assert!(curated.can_use_save_states());

        let systems = KeyPermissions {
            role: Role::Kiosk,
            allowed_systems: Some(vec!["nes".into()]),
            kiosk: Some(KioskPolicy { tier: KioskTier::Systems, ..KioskPolicy::default() }),
            ..KeyPermissions::default()
        };
        assert!(systems.check_game("id_mario", &mario, &empty).is_ok());
        assert!(systems.check_game("id_zelda", &zelda, &empty).is_ok());
        assert!(systems.check_game("id_metroid", &metroid, &empty).is_err());

        let full = KeyPermissions {
            role: Role::Kiosk,
            kiosk: Some(KioskPolicy { tier: KioskTier::Full, ..KioskPolicy::default() }),
            ..KeyPermissions::default()
        };
        assert!(full.check_game("id_metroid", &metroid, &empty).is_ok());
    }

    #[test]
    fn kids_passkey_and_catalog_persistence() {
        let conn = Connection::open_in_memory().expect("db");
        conn.execute_batch("CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .expect("kv");
        init_tables(&conn).expect("kids tables");

        assert!(!passkey_configured(&conn));
        assert!(verify_passkey(&conn, ""));

        assert!(set_passkey(&conn, Some("4242")).expect("set"));
        assert!(passkey_configured(&conn));
        assert!(verify_passkey(&conn, "4242"));
        assert!(!verify_passkey(&conn, "0000"));

        let stored = add_kids_game(&conn, SHARED_KIDS_SCOPE, "NES:Super Mario Bros.", "g1", "nes", "Super Mario Bros.", 100)
            .expect("add");
        assert_eq!(stored, "nes:super mario bros");

        let keys = kids_key_set(&conn, "p_kid");
        let mario = entry("nes", "Super Mario Bros.");
        let zelda = entry("nes", "The Legend of Zelda");
        let mut kids_perms = KeyPermissions { role: Role::Kids, ..KeyPermissions::default() };
        kids_perms.normalize(false, true);
        assert!(kids_perms.check_game("g1", &mario, &keys).is_ok());
        assert!(kids_perms.check_game("g2", &zelda, &keys).is_err());
        assert!(!kids_perms.can_delete_saves());

        assert!(remove_kids_game(&conn, SHARED_KIDS_SCOPE, Some("nes:super mario bros"), None));
        assert!(kids_key_set(&conn, "p_kid").is_empty());

        assert!(!set_passkey(&conn, None).expect("clear"));
        assert!(!passkey_configured(&conn));
    }

    #[test]
    fn intersect_strictly_caps_child_key_to_parent_policy() {
        let parent = KeyPermissions {
            role: Role::User,
            can_issue_keys: true,
            allow_web: true,
            allow_app: true,
            allow_stream: true,
            allow_download: false,
            allow_multiplayer: false,
            allowed_systems: Some(vec!["nes".into(), "snes".into()]),
            kiosk: None,
            kids: None,
        };
        let requested = KeyPermissions {
            role: Role::Admin,
            can_issue_keys: true,
            allow_web: true,
            allow_app: false,
            allow_stream: true,
            allow_download: true,
            allow_multiplayer: true,
            allowed_systems: Some(vec!["snes".into(), "gba".into()]),
            kiosk: None,
            kids: None,
        };
        let eff = parent.intersect(&requested, false);
        assert_eq!(eff.role, Role::User);
        assert!(eff.can_issue_keys);
        assert!(eff.allow_web);
        assert!(!eff.allow_app);
        assert!(eff.allow_stream);
        assert!(!eff.allow_download);
        assert!(!eff.allow_multiplayer);
        assert_eq!(eff.allowed_systems, Some(vec!["snes".into()]));

        // Kids profile always stays kids and ANDs capabilities.
        let kids_parent = KeyPermissions {
            role: Role::Kids,
            can_issue_keys: false,
            allow_multiplayer: false,
            kids: Some(KidsPolicy {
                passkey_configured: true,
                allow_favorites_edit: false,
                allow_save_delete: false,
                allow_save_states: false,
                allow_settings: false,
            }),
            ..KeyPermissions::default()
        };
        let kids_child = KeyPermissions {
            role: Role::User,
            allow_multiplayer: true,
            kids: Some(KidsPolicy {
                passkey_configured: false,
                allow_favorites_edit: true,
                allow_save_delete: true,
                allow_save_states: true,
                allow_settings: true,
            }),
            ..KeyPermissions::default()
        };
        let eff_kids = kids_parent.intersect(&kids_child, true);
        assert_eq!(eff_kids.role, Role::Kids);
        assert!(!eff_kids.allow_multiplayer);
        assert!(!eff_kids.can_use_save_states());
        assert!(!eff_kids.can_edit_settings());
        assert!(!eff_kids.can_delete_saves());
    }
}
