//! **Who may sign in, and how**: the settings of the sign-ins that come from elsewhere (an OpenID
//! Connect provider, or a reverse proxy that signs people in), and the logins that tie a person of
//! such a sign-in to a profile here.
//!
//! The settings are read from the environment (`EMUSERVER_OIDC_ISSUER` and so on). An admin may also
//! write most of them in **Settings, Server, Sign-in**, kept in the `kv` table under `signin`, and
//! those take the place of the environment's; one written empty hands it back. The client secret is
//! never shown back. `EMUSERVER_ROOT_SIGN_IN`, `EMUSERVER_PROXY_AUTH_UNCHECKED`,
//! `EMUSERVER_OIDC_CA_FILE` and `EMUSERVER_TRUSTED_PROXIES` are the environment's alone: they say who can get in at all, so that
//! a sign-in that went wrong is put right by restarting the server, never by a page.
//!
//! A login is a profile that somebody signs in to from elsewhere. Its name is the one the provider
//! or the proxy gives (`preferred_username`, `Remote-User`), and it is unique. The first OpenID
//! Connect sign-in binds it to the provider's account (its issuer and `sub`): from then on that
//! account has this login, also when the provider renames it, and another account with the same name
//! is refused. A name with no login gets one, with a profile of its own, unless
//! `EMUSERVER_CREATE_USERS=false`; such a login is held until an admin lets it in, unless
//! `EMUSERVER_HOLD_NEW_USERS=false` or the provider puts it in `EMUSERVER_ADMIN_GROUP`. The root's
//! profile, `admin`, is never a login: the root key alone signs in to it.
//!
//! What a login's keys may do follows its sign-in: they sleep while it has none, as when it ended or
//! the login is held or switched off, and wake when the person signs in again ([`keys_awake`]).

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// The `kv` key the settings an admin wrote are kept under.
pub const KV_KEY: &str = "signin";

/// Settings that are secrets: written, never shown back.
pub const SECRETS: &[&str] = &["oidc_client_secret"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    Bool,
    Hours,
    Policy,
}

/// One setting: its name (and `EMUSERVER_` + its name in capitals in the environment), its kind,
/// whether an admin may write it, and its default.
struct Def {
    name: &'static str,
    kind: Kind,
    written: bool,
    default: &'static str,
}

const DEFS: &[Def] = &[
    Def {
        name: "root_sign_in",
        kind: Kind::Bool,
        written: false,
        default: "true",
    },
    Def {
        name: "oidc_issuer",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "oidc_client_id",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "oidc_client_secret",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "oidc_ca_file",
        kind: Kind::Text,
        written: false,
        default: "",
    },
    Def {
        name: "oidc_scopes",
        kind: Kind::Text,
        written: true,
        default: "openid profile email",
    },
    Def {
        name: "oidc_label",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "username_claim",
        kind: Kind::Text,
        written: true,
        default: "preferred_username",
    },
    Def {
        name: "groups_claim",
        kind: Kind::Text,
        written: true,
        default: "groups",
    },
    Def {
        name: "admin_group",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "create_users",
        kind: Kind::Bool,
        written: true,
        default: "true",
    },
    Def {
        name: "hold_new_users",
        kind: Kind::Bool,
        written: true,
        default: "true",
    },
    Def {
        name: "new_user_policy",
        kind: Kind::Policy,
        written: true,
        default: "",
    },
    Def {
        name: "sign_in_hours",
        kind: Kind::Hours,
        written: true,
        default: "12",
    },
    Def {
        name: "auto_sign_in",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "proxy_auth_user_header",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "proxy_auth_groups_header",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "proxy_auth_logout_url",
        kind: Kind::Text,
        written: true,
        default: "",
    },
    Def {
        name: "proxy_auth_unchecked",
        kind: Kind::Bool,
        written: false,
        default: "false",
    },
];

fn env_name(name: &str) -> String {
    format!("EMUSERVER_{}", name.to_ascii_uppercase())
}

fn truthy(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

fn parse_policy_strict(value: &Value) -> Result<crate::access::KeyPermissions, String> {
    let mut policy: crate::access::KeyPermissions = match value {
        Value::Object(_) => serde_json::from_value(value.clone())
            .map_err(|e| format!("invalid new_user_policy: {e}"))?,
        Value::String(s) => serde_json::from_str(s.trim())
            .map_err(|e| format!("invalid new_user_policy JSON: {e}"))?,
        _ => return Err("'new_user_policy' must be a policy object or JSON string".into()),
    };
    if policy.role == crate::access::Role::Admin {
        return Err(
            "new user default policy cannot have role 'admin' (use admin_group instead)".into(),
        );
    }
    policy.normalize(false);
    Ok(policy)
}

fn parse_policy_lenient(value: Option<&Value>) -> crate::access::KeyPermissions {
    let Some(value) = value else {
        return crate::access::KeyPermissions::default_user();
    };
    if value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty()) {
        return crate::access::KeyPermissions::default_user();
    }
    let parsed: Result<crate::access::KeyPermissions, _> = match value {
        Value::Object(_) => serde_json::from_value(value.clone()),
        Value::String(s) => serde_json::from_str(s.trim()),
        _ => return crate::access::KeyPermissions::default_user(),
    };
    match parsed {
        Ok(mut policy) => {
            policy.normalize(false);
            policy
        }
        Err(_) => crate::access::KeyPermissions::default_user(),
    }
}

/// The sign-in settings in use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// The root key signs in to the page.
    pub root_sign_in: bool,
    pub oidc_issuer: String,
    pub oidc_client_id: String,
    #[serde(skip)]
    pub oidc_client_secret: String,
    /// A file with the certificate (PEM) that the provider's is checked against, where browsers do
    /// not trust it.
    pub oidc_ca_file: String,
    pub oidc_scopes: String,
    /// What the button on the sign-in page says after "Sign in with".
    pub oidc_label: String,
    pub username_claim: String,
    pub groups_claim: String,
    /// The provider's group whose members are admins here; empty makes none.
    pub admin_group: String,
    pub create_users: bool,
    pub hold_new_users: bool,
    /// Baseline access policy applied to newly auto-created external-auth profiles.
    pub new_user_policy: crate::access::KeyPermissions,
    /// The longest a sign-in from elsewhere lasts, in hours; a proxy's lasts this long unused.
    pub sign_in_hours: i64,
    /// `oidc`: a browser that is not signed in goes to the provider at once.
    pub auto_sign_in: String,
    pub proxy_auth_user_header: String,
    pub proxy_auth_groups_header: String,
    pub proxy_auth_logout_url: String,
    /// Believe the proxy's headers without the check that it removes a visitor's own.
    pub proxy_auth_unchecked: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_lookup(|_| None)
    }
}

impl Settings {
    /// The settings from a lookup of the environment's variables.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut values = Map::new();
        for def in DEFS {
            let raw = lookup(&env_name(def.name)).unwrap_or_else(|| def.default.to_owned());
            values.insert(def.name.to_owned(), Value::String(raw));
        }
        Self::from_values(&values)
    }

    /// The environment's settings.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_values(values: &Map<String, Value>) -> Self {
        let text = |name: &str| {
            let raw = values.get(name).map_or_else(String::new, |v| match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            });
            let raw = raw.trim().to_owned();
            if raw.is_empty() {
                DEFS.iter()
                    .find(|d| d.name == name)
                    .map_or_else(String::new, |d| d.default.to_owned())
            } else {
                raw
            }
        };
        let flag = |name: &str| match values.get(name) {
            Some(Value::Bool(b)) => *b,
            _ => truthy(&text(name)),
        };
        let hours = match values.get("sign_in_hours") {
            Some(Value::Number(n)) => n.as_i64().unwrap_or(12),
            _ => text("sign_in_hours").parse::<i64>().unwrap_or(12),
        };
        let new_user_policy = parse_policy_lenient(values.get("new_user_policy"));
        Self {
            root_sign_in: flag("root_sign_in"),
            oidc_issuer: text("oidc_issuer").trim_end_matches('/').to_owned(),
            oidc_client_id: text("oidc_client_id"),
            oidc_client_secret: text("oidc_client_secret"),
            oidc_ca_file: text("oidc_ca_file"),
            oidc_scopes: text("oidc_scopes"),
            oidc_label: text("oidc_label"),
            username_claim: text("username_claim"),
            groups_claim: text("groups_claim"),
            admin_group: text("admin_group"),
            create_users: flag("create_users"),
            hold_new_users: flag("hold_new_users"),
            new_user_policy,
            sign_in_hours: hours.clamp(1, 24 * 400),
            auto_sign_in: text("auto_sign_in").to_ascii_lowercase(),
            proxy_auth_user_header: text("proxy_auth_user_header"),
            proxy_auth_groups_header: text("proxy_auth_groups_header"),
            proxy_auth_logout_url: text("proxy_auth_logout_url"),
            proxy_auth_unchecked: flag("proxy_auth_unchecked"),
        }
    }

    fn value_of(&self, name: &str) -> Value {
        match name {
            "root_sign_in" => json!(self.root_sign_in),
            "oidc_issuer" => json!(self.oidc_issuer),
            "oidc_client_id" => json!(self.oidc_client_id),
            "oidc_client_secret" => json!(self.oidc_client_secret),
            "oidc_ca_file" => json!(self.oidc_ca_file),
            "oidc_scopes" => json!(self.oidc_scopes),
            "oidc_label" => json!(self.oidc_label),
            "username_claim" => json!(self.username_claim),
            "groups_claim" => json!(self.groups_claim),
            "admin_group" => json!(self.admin_group),
            "create_users" => json!(self.create_users),
            "hold_new_users" => json!(self.hold_new_users),
            "new_user_policy" => json!(self.new_user_policy),
            "sign_in_hours" => json!(self.sign_in_hours),
            "auto_sign_in" => json!(self.auto_sign_in),
            "proxy_auth_user_header" => json!(self.proxy_auth_user_header),
            "proxy_auth_groups_header" => json!(self.proxy_auth_groups_header),
            "proxy_auth_logout_url" => json!(self.proxy_auth_logout_url),
            "proxy_auth_unchecked" => json!(self.proxy_auth_unchecked),
            _ => Value::Null,
        }
    }

    /// These settings with what an admin wrote laid over them: only the settings an admin may write,
    /// one written empty or not at all left as it is here.
    pub fn overlaid(&self, written: &Map<String, Value>) -> Self {
        let mut values: Map<String, Value> = DEFS
            .iter()
            .map(|d| (d.name.to_owned(), self.value_of(d.name)))
            .collect();
        for def in DEFS.iter().filter(|d| d.written) {
            match written.get(def.name) {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) if s.trim().is_empty() => {}
                Some(value) => {
                    values.insert(def.name.to_owned(), value.clone());
                }
            }
        }
        Self::from_values(&values)
    }

    /// Whether an OpenID Connect provider is set up.
    pub fn oidc_enabled(&self) -> bool {
        !self.oidc_issuer.is_empty() && !self.oidc_client_id.is_empty()
    }

    /// Whether a proxy's header may sign people in (the proxy must also be trusted).
    pub fn proxy_enabled(&self) -> bool {
        !self.proxy_auth_user_header.is_empty()
    }

    /// The longest a sign-in from elsewhere lasts, in seconds.
    pub fn sign_in_seconds(&self) -> i64 {
        self.sign_in_hours * 3600
    }

    /// Whether these groups make an admin.
    pub fn admin_in(&self, groups: &[String]) -> bool {
        !self.admin_group.is_empty() && groups.iter().any(|g| g == &self.admin_group)
    }

    /// What the sign-in page is told, which anybody may ask for: the ways in, and nothing secret.
    pub fn public_view(&self, proxy_trusted: bool) -> Value {
        let label = if self.oidc_label.is_empty() {
            "your account"
        } else {
            self.oidc_label.as_str()
        };
        json!({
            "root": self.root_sign_in,
            "oidc": self.oidc_enabled().then(|| json!({ "label": label })),
            "proxy": (self.proxy_enabled() && proxy_trusted).then(|| json!({
                "logout_url": self.proxy_auth_logout_url,
            })),
            "auto": if self.auto_sign_in == "oidc" && self.oidc_enabled() { "oidc" } else { "" },
        })
    }
}

/// What an admin wrote, from the `kv` table.
pub fn written(conn: &Connection) -> Map<String, Value> {
    conn.query_row("SELECT value FROM kv WHERE key = ?1", [KV_KEY], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    .and_then(|v| v.as_object().cloned())
    .unwrap_or_default()
}

/// The settings in use: the environment's with what an admin wrote over them.
pub fn load(conn: &Connection, environment: &Settings) -> Settings {
    environment.overlaid(&written(conn))
}

/// What an admin sees in **Sign-in**: each setting, where it comes from, and for a secret only
/// whether one is set.
pub fn admin_view(conn: &Connection, environment: &Settings) -> Value {
    let kept = written(conn);
    let current = environment.overlaid(&kept);
    let mut settings = Map::new();
    for def in DEFS {
        let from_page = def.written
            && kept
                .get(def.name)
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
        let mut value = current.value_of(def.name);
        let mut env_value = environment.value_of(def.name);
        if SECRETS.contains(&def.name) {
            value = json!(!current.oidc_client_secret.is_empty());
            env_value = json!(!environment.oidc_client_secret.is_empty());
        }
        settings.insert(
            def.name.to_owned(),
            json!({
                "value": value,
                "environment": env_value,
                "from": if from_page { "page" } else { "environment" },
                "writable": def.written,
                "secret": SECRETS.contains(&def.name),
                "variable": env_name(def.name),
            }),
        );
    }
    Value::Object(settings)
}

/// Whether a header name is one an HTTP request can carry.
fn header_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Whether an address of a provider is one a server may be given: HTTPS, or HTTP to this machine.
pub fn allowed_url(text: &str) -> bool {
    if let Some(rest) = text.strip_prefix("https://") {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    let Some(rest) = text.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host =
        host.rsplit_once(':').map_or(
            host,
            |(h, port)| if port.parse::<u16>().is_ok() { h } else { host },
        );
    matches!(host, "localhost" | "[::1]") || host.starts_with("127.")
}

/// Writes what an admin changed. A setting left out stays as it was, one given as `""` or `null`
/// goes back to the environment's, and the secret is never answered with.
///
/// # Errors
///
/// What is wrong with the first value that cannot be taken, and nothing is written then.
pub fn write(conn: &Connection, changes: &Map<String, Value>) -> Result<(), String> {
    let mut kept = written(conn);
    for (name, value) in changes {
        let Some(def) = DEFS.iter().find(|d| d.name == name) else {
            return Err(format!("there is no setting '{name}'"));
        };
        if !def.written {
            return Err(format!(
                "'{name}' is set in the environment alone, as {}",
                env_name(name)
            ));
        }
        let empty = value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty());
        if empty {
            kept.remove(name);
            continue;
        }
        let checked = match def.kind {
            Kind::Bool => match value {
                Value::Bool(b) => json!(b),
                Value::String(s) => json!(truthy(s)),
                _ => return Err(format!("'{name}' is on or off")),
            },
            Kind::Hours => {
                let hours = match value {
                    Value::Number(n) => n.as_i64(),
                    Value::String(s) => s.trim().parse::<i64>().ok(),
                    _ => None,
                };
                match hours {
                    Some(h) if (1..=24 * 400).contains(&h) => json!(h),
                    _ => return Err(format!("'{name}' is a number of hours, from 1")),
                }
            }
            Kind::Policy => {
                let policy = parse_policy_strict(value)?;
                json!(policy)
            }
            Kind::Text => {
                let Some(text) = value.as_str().map(str::trim) else {
                    return Err(format!("'{name}' is text"));
                };
                if text.len() > 2048 || text.chars().any(char::is_control) {
                    return Err(format!(
                        "'{name}' is too long, or has characters that cannot be in it"
                    ));
                }
                match name.as_str() {
                    "oidc_issuer" if !allowed_url(text) => {
                        return Err(
                            "the issuer is an https:// address (http:// only on this machine)"
                                .into(),
                        );
                    }
                    "proxy_auth_logout_url" if !allowed_url(text) => {
                        return Err("the logout page is an https:// address".into());
                    }
                    "proxy_auth_user_header" | "proxy_auth_groups_header" if !header_name(text) => {
                        return Err(format!("'{text}' cannot be the name of a header"));
                    }
                    "auto_sign_in" if text != "oidc" => {
                        return Err("the sign-in to go to at once is 'oidc', or none".into());
                    }
                    _ => {}
                }
                json!(text)
            }
        };
        kept.insert(name.clone(), checked);
    }
    let text = serde_json::to_string(&Value::Object(kept)).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![KV_KEY, text],
    )
    .map_err(|e| format!("keep the sign-in settings: {e}"))?;
    Ok(())
}

/// Makes the table of logins.
///
/// # Errors
///
/// When the database cannot be written.
pub fn init(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS logins (
             profile_id TEXT PRIMARY KEY,
             login TEXT NOT NULL UNIQUE COLLATE NOCASE,
             via TEXT NOT NULL DEFAULT '',
             oidc_subject TEXT NOT NULL DEFAULT '',
             groups TEXT NOT NULL DEFAULT '[]',
             provider_admin INTEGER NOT NULL DEFAULT 0,
             held INTEGER NOT NULL DEFAULT 0,
             disabled INTEGER NOT NULL DEFAULT 0,
             created_at INTEGER NOT NULL,
             last_sign_in INTEGER,
             sign_in_until INTEGER
         );",
    )
    .map_err(|e| format!("init logins: {e}"))
}

/// A login, as the admin sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Login {
    pub profile_id: String,
    pub login: String,
    /// How it last signed in: `oidc`, `proxy`, or `""` before its first sign-in.
    pub via: String,
    /// Whether an account of the provider is bound to it.
    pub bound: bool,
    pub groups: Vec<String>,
    pub provider_admin: bool,
    pub held: bool,
    pub disabled: bool,
    pub created_at: i64,
    pub last_sign_in: Option<i64>,
    pub sign_in_until: Option<i64>,
}

const LOGIN_COLUMNS: &str =
    "profile_id, login, via, oidc_subject, groups, provider_admin, held, disabled,
     created_at, last_sign_in, sign_in_until";

fn login_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Login> {
    let groups: String = r.get(4)?;
    Ok(Login {
        profile_id: r.get(0)?,
        login: r.get(1)?,
        via: r.get(2)?,
        bound: !r.get::<_, String>(3)?.is_empty(),
        groups: serde_json::from_str(&groups).unwrap_or_default(),
        provider_admin: r.get::<_, i64>(5)? != 0,
        held: r.get::<_, i64>(6)? != 0,
        disabled: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        last_sign_in: r.get(9)?,
        sign_in_until: r.get(10)?,
    })
}

/// Every login.
pub fn logins(conn: &Connection) -> Vec<Login> {
    let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT {LOGIN_COLUMNS} FROM logins ORDER BY login"
    )) else {
        return Vec::new();
    };
    stmt.query_map([], login_row)
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// The login of a profile, where it has one.
pub fn login_of(conn: &Connection, profile_id: &str) -> Option<Login> {
    conn.query_row(
        &format!("SELECT {LOGIN_COLUMNS} FROM logins WHERE profile_id = ?1"),
        [profile_id],
        login_row,
    )
    .optional()
    .ok()
    .flatten()
}

fn login_named(conn: &Connection, login: &str) -> Option<(Login, String)> {
    conn.query_row(
        &format!("SELECT {LOGIN_COLUMNS} FROM logins WHERE login = ?1"),
        [login],
        |r| Ok((login_row(r)?, r.get::<_, String>(3)?)),
    )
    .optional()
    .ok()
    .flatten()
}

/// The login that an account of a provider is bound to.
fn login_of_account(conn: &Connection, account: &str) -> Option<(Login, String)> {
    conn.query_row(
        &format!("SELECT {LOGIN_COLUMNS} FROM logins WHERE oidc_subject = ?1"),
        [account],
        |r| Ok((login_row(r)?, r.get::<_, String>(3)?)),
    )
    .optional()
    .ok()
    .flatten()
}

/// An account of a provider, as a login is bound to it: a `sub` is one provider's alone.
pub fn account(issuer: &str, sub: &str) -> String {
    format!("{} {sub}", issuer.trim_end_matches('/'))
}

/// Whether a name can be a login.
pub fn valid_login(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the provider gave no name".into());
    }
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("the name is too long, or has characters that cannot be in it".into());
    }
    Ok(name)
}

/// Why a sign-in from elsewhere is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// There is no login of that name, and sign-ins make none.
    NoAccount(String),
    /// The login is bound to another account of the provider.
    Bound(String),
    /// An admin switched the login off.
    Disabled(String),
    /// The name cannot be a login.
    Invalid(String),
    /// The database failed.
    Failed(String),
}

impl Refused {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAccount(_) => "no_account",
            Self::Bound(_) => "bound",
            Self::Disabled(_) => "disabled",
            Self::Invalid(_) => "invalid",
            Self::Failed(_) => "failed",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NoAccount(m)
            | Self::Bound(m)
            | Self::Disabled(m)
            | Self::Invalid(m)
            | Self::Failed(m) => m,
        }
    }
}

/// Who a sign-in from elsewhere is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub profile_id: String,
    pub profile_name: String,
    pub is_admin: bool,
    /// Signed in, but waiting for an admin to let them in.
    pub held: bool,
    /// The login and its profile were made by this sign-in.
    pub created: bool,
}

/// The login of a sign-in from elsewhere, with the groups the provider gives now. An OpenID Connect
/// sign-in is told by its `account` ([`account()`]), whatever its name is now, and by its name only
/// where no login is bound to the account yet: the login of that name is bound to it then, unless it
/// is another account's. A proxy gives a name alone, and `account` is empty. Where there is no such
/// login, one is made if the settings allow it.
///
/// # Errors
///
/// [`Refused`] says why the sign-in is not taken.
pub fn ensure_login(
    conn: &Connection,
    settings: &Settings,
    name: &str,
    via: &str,
    account: &str,
    groups: &[String],
    now: i64,
) -> Result<Admitted, Refused> {
    let name = valid_login(name).map_err(Refused::Invalid)?;
    let mut groups: Vec<String> = groups
        .iter()
        .map(|g| g.trim().trim_start_matches('/').to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    groups.sort();
    groups.dedup();
    let provider_admin = settings.admin_in(&groups);
    let groups_text = serde_json::to_string(&groups).unwrap_or_else(|_| "[]".into());
    let until = now + settings.sign_in_seconds();
    let failed = |e: rusqlite::Error| Refused::Failed(e.to_string());
    let known = (via == "oidc").then(|| login_of_account(conn, account)).flatten();
    let (profile_id, held, created) = match known.or_else(|| login_named(conn, name)) {
        None => {
            if !settings.create_users {
                return Err(Refused::NoAccount(format!(
                    "There is no login '{name}' on this server. Ask its admin for one."
                )));
            }
            let profile = crate::admin::create_profile_with_policy(
                conn,
                name,
                settings.new_user_policy.clone(),
                now,
            )
            .map_err(Refused::Failed)?;
            let held = settings.hold_new_users && !provider_admin;
            conn.execute(
                "INSERT INTO logins (profile_id, login, via, oidc_subject, groups, provider_admin, held,
                     created_at, last_sign_in, sign_in_until)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
                params![
                    profile.id,
                    name,
                    via,
                    if via == "oidc" { account } else { "" },
                    groups_text,
                    i64::from(provider_admin),
                    i64::from(held),
                    now,
                    until
                ],
            )
            .map_err(failed)?;
            (profile.id, held, true)
        }
        Some((login, bound_subject)) => {
            if login.disabled {
                return Err(Refused::Disabled(format!(
                    "The login '{}' is switched off.",
                    login.login
                )));
            }
            if via == "oidc" && !bound_subject.is_empty() && bound_subject != account {
                return Err(Refused::Bound(format!(
                    "The login '{}' belongs to another account of the provider.",
                    login.login
                )));
            }
            // The provider naming the admins' group lets a held login in.
            let held = login.held && !provider_admin;
            // A proxy names the person on every request: nothing is written while nothing changed
            // and the sign-in has more than a minute less than its whole time to go.
            let same = login.via == via
                && login.groups == groups
                && login.provider_admin == provider_admin
                && login.held == held
                && (via != "oidc" || !bound_subject.is_empty())
                && login.sign_in_until.is_some_and(|u| u >= until - 60);
            if !same {
                conn.execute(
                    "UPDATE logins SET via = ?2, groups = ?3, provider_admin = ?4, held = ?5,
                         last_sign_in = ?6, sign_in_until = ?7,
                         oidc_subject = CASE WHEN ?2 = 'oidc' AND oidc_subject = '' THEN ?8 ELSE oidc_subject END
                     WHERE profile_id = ?1",
                    params![login.profile_id, via, groups_text, i64::from(provider_admin), i64::from(held), now, until, account],
                )
                .map_err(failed)?;
            }
            (login.profile_id, held, false)
        }
    };
    let (profile_name, profile_admin) = crate::admin::profile_role(conn, &profile_id)
        .ok_or_else(|| Refused::Failed(format!("the profile of '{name}' is gone")))?;
    Ok(Admitted {
        profile_id,
        profile_name,
        is_admin: profile_admin || provider_admin,
        held,
        created,
    })
}

/// The person of a login signed out: it has no sign-in until the next one.
pub fn end_sign_in(conn: &Connection, profile_id: &str) {
    let _ = conn.execute("UPDATE logins SET sign_in_until = NULL WHERE profile_id = ?1", params![profile_id]);
}

/// Whether a profile is a login whose person signed out, or never signed in.
pub fn signed_out(conn: &Connection, profile_id: &str) -> bool {
    login_of(conn, profile_id).is_some_and(|login| login.sign_in_until.is_none())
}

/// Whether the keys of a profile work now. Those of a profile that is no login always do; those of a
/// login only while its sign-in lasts and it is neither held nor switched off.
pub fn keys_awake(conn: &Connection, profile_id: &str, now: i64) -> bool {
    match login_of(conn, profile_id) {
        None => true,
        Some(login) => {
            !login.held && !login.disabled && login.sign_in_until.is_some_and(|until| until > now)
        }
    }
}

/// Whether a profile is a login that is held or switched off, which may do nothing but wait.
pub fn shut_out(conn: &Connection, profile_id: &str) -> Option<&'static str> {
    let login = login_of(conn, profile_id)?;
    if login.disabled {
        Some("disabled")
    } else if login.held {
        Some("held")
    } else {
        None
    }
}

/// Whether the provider made a profile an admin at its last sign-in.
pub fn provider_admin(conn: &Connection, profile_id: &str) -> bool {
    login_of(conn, profile_id).is_some_and(|l| l.provider_admin && !l.held && !l.disabled)
}

/// What an admin changes of a profile's login: its name (making it a login, so that somebody
/// signs in to a profile that is already there), letting it in, or switching it off.
#[derive(Clone, Debug, Default)]
pub struct LoginChange {
    pub login: Option<String>,
    pub approve: bool,
    pub disabled: Option<bool>,
    /// Forget the provider's account it is bound to, for one that moved to another.
    pub unbind: bool,
    /// Make the profile no login again.
    pub remove: bool,
}

/// Changes a profile's login as an admin asked.
///
/// # Errors
///
/// What is wrong: the root's profile, a name that another login has, no such profile.
pub fn change_login(
    conn: &Connection,
    profile_id: &str,
    change: &LoginChange,
    now: i64,
) -> Result<Option<Login>, String> {
    if profile_id == "admin" {
        return Err("the root's profile is signed in to with the root key alone".into());
    }
    if crate::admin::profile_role(conn, profile_id).is_none() {
        return Err("there is no such profile".into());
    }
    let db = |e: rusqlite::Error| format!("change the login: {e}");
    if change.remove || change.unbind {
        // Whoever the provider signed in to it is out, and signs in again as what it is now.
        conn.execute("DELETE FROM sessions WHERE owner = ?1 AND via = 'oidc'", [profile_id])
            .map_err(db)?;
    }
    if change.remove {
        conn.execute("DELETE FROM logins WHERE profile_id = ?1", [profile_id])
            .map_err(db)?;
        return Ok(None);
    }
    if let Some(name) = &change.login {
        let name = valid_login(name)?;
        if let Some((other, _)) = login_named(conn, name)
            && other.profile_id != profile_id
        {
            return Err(format!("'{name}' is the login of another profile"));
        }
        let changed = conn
            .execute(
                "UPDATE logins SET login = ?2 WHERE profile_id = ?1",
                params![profile_id, name],
            )
            .map_err(db)?;
        if changed == 0 {
            conn.execute(
                "INSERT INTO logins (profile_id, login, created_at) VALUES (?1, ?2, ?3)",
                params![profile_id, name, now],
            )
            .map_err(db)?;
        }
    }
    if login_of(conn, profile_id).is_none() {
        return Err("the profile is no login: give it a login name first".into());
    }
    if change.approve {
        conn.execute(
            "UPDATE logins SET held = 0 WHERE profile_id = ?1",
            [profile_id],
        )
        .map_err(db)?;
    }
    if let Some(off) = change.disabled {
        conn.execute(
            "UPDATE logins SET disabled = ?2 WHERE profile_id = ?1",
            params![profile_id, i64::from(off)],
        )
        .map_err(db)?;
    }
    if change.unbind {
        conn.execute(
            "UPDATE logins SET oidc_subject = '' WHERE profile_id = ?1",
            [profile_id],
        )
        .map_err(db)?;
    }
    Ok(login_of(conn, profile_id))
}

/// A profile that is deleted takes its login with it.
pub fn forget(conn: &Connection, profile_id: &str) {
    let _ = conn.execute("DELETE FROM logins WHERE profile_id = ?1", [profile_id]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE profiles (id TEXT PRIMARY KEY, name TEXT NOT NULL,
                 is_admin INTEGER NOT NULL DEFAULT 0,
                 role TEXT NOT NULL DEFAULT 'user',
                 permissions TEXT NOT NULL DEFAULT '',
                 can_issue_keys INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL);
             CREATE TABLE api_keys (id TEXT PRIMARY KEY, profile_id TEXT NOT NULL,
                 is_profile_key INTEGER NOT NULL DEFAULT 0,
                 revoked INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE sessions (token_hash TEXT PRIMARY KEY, owner TEXT NOT NULL, via TEXT NOT NULL);
             INSERT INTO profiles VALUES
                 ('admin', 'Admin', 1, 'admin', '', 1, 0),
                 ('p_kid', 'Kid', 0, 'user', '', 0, 0);",
        )
        .unwrap();
        init(&conn).unwrap();
        conn
    }

    fn env(pairs: &[(&str, &str)]) -> Settings {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Settings::from_lookup(move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        })
    }

    #[test]
    fn what_an_admin_wrote_takes_the_place_of_the_environment_and_empty_hands_it_back() {
        let conn = db();
        let environment = env(&[
            ("EMUSERVER_OIDC_ISSUER", "https://auth.example.com/"),
            ("EMUSERVER_OIDC_CLIENT_SECRET", "from-env"),
            ("EMUSERVER_ROOT_SIGN_IN", "false"),
        ]);
        assert_eq!(environment.oidc_issuer, "https://auth.example.com");
        assert!(!environment.root_sign_in);
        assert_eq!(environment.oidc_scopes, "openid profile email");
        let mut changes = Map::new();
        changes.insert("oidc_issuer".into(), json!("https://id.example.org"));
        changes.insert("sign_in_hours".into(), json!("48"));
        changes.insert("create_users".into(), json!(false));
        write(&conn, &changes).unwrap();
        let now = load(&conn, &environment);
        assert_eq!(now.oidc_issuer, "https://id.example.org");
        assert_eq!(now.sign_in_hours, 48);
        assert!(!now.create_users);
        assert_eq!(now.oidc_client_secret, "from-env");
        let view = admin_view(&conn, &environment);
        assert_eq!(
            view["oidc_client_secret"]["value"],
            json!(true),
            "a secret says only that it is set"
        );
        assert_eq!(view["oidc_issuer"]["from"], "page");
        assert_eq!(view["root_sign_in"]["writable"], false);
        let mut back = Map::new();
        back.insert("oidc_issuer".into(), json!(""));
        write(&conn, &back).unwrap();
        assert_eq!(
            load(&conn, &environment).oidc_issuer,
            "https://auth.example.com"
        );
        assert_eq!(
            load(&conn, &environment).sign_in_hours,
            48,
            "what was left out stays"
        );
    }

    #[test]
    fn what_cannot_be_taken_is_refused_and_nothing_is_written() {
        let conn = db();
        for (name, value) in [
            ("root_sign_in", json!(false)),
            ("proxy_auth_unchecked", json!(true)),
            ("nonsense", json!("x")),
            ("oidc_issuer", json!("http://auth.example.com")),
            ("proxy_auth_user_header", json!("Remote User")),
            ("sign_in_hours", json!(0)),
            ("auto_sign_in", json!("saml")),
        ] {
            let mut changes = Map::new();
            changes.insert("oidc_label".into(), json!("Authelia"));
            changes.insert(name.into(), value);
            assert!(write(&conn, &changes).is_err(), "{name}");
        }
        assert!(written(&conn).is_empty());
        let mut local = Map::new();
        local.insert("oidc_issuer".into(), json!("http://127.0.0.1:9000/realm"));
        write(&conn, &local).unwrap();
    }

    #[test]
    fn the_sign_in_page_is_told_the_ways_in_and_nothing_secret() {
        let s = env(&[
            ("EMUSERVER_OIDC_ISSUER", "https://auth.example.com"),
            ("EMUSERVER_OIDC_CLIENT_ID", "emuserver"),
            ("EMUSERVER_OIDC_CLIENT_SECRET", "hush"),
            ("EMUSERVER_OIDC_LABEL", "Authelia"),
            ("EMUSERVER_AUTO_SIGN_IN", "oidc"),
            ("EMUSERVER_PROXY_AUTH_USER_HEADER", "Remote-User"),
        ]);
        let view = s.public_view(false);
        assert_eq!(view["oidc"]["label"], "Authelia");
        assert_eq!(view["auto"], "oidc");
        assert_eq!(view["root"], true);
        assert!(
            view["proxy"].is_null(),
            "a proxy that is not trusted signs nobody in"
        );
        assert!(!view.to_string().contains("hush"));
        assert!(s.public_view(true)["proxy"].is_object());
    }

    #[test]
    fn a_new_name_gets_a_held_login_and_the_admins_group_lets_it_in() {
        let conn = db();
        let s = env(&[("EMUSERVER_ADMIN_GROUP", "admins")]);
        let first = ensure_login(
            &conn,
            &s,
            "alice",
            "oidc",
            "sub-1",
            &["players".into()],
            100,
        )
        .unwrap();
        assert!(first.created && first.held && !first.is_admin);
        assert!(
            !keys_awake(&conn, &first.profile_id, 101),
            "a held login's keys sleep"
        );
        assert_eq!(shut_out(&conn, &first.profile_id), Some("held"));
        let again =
            ensure_login(&conn, &s, "ALICE", "oidc", "sub-1", &["admins".into()], 200).unwrap();
        assert_eq!(
            again.profile_id, first.profile_id,
            "a name is the same whatever its case"
        );
        assert!(!again.held && again.is_admin && !again.created);
        assert!(keys_awake(&conn, &first.profile_id, 201));
        assert!(
            !keys_awake(&conn, &first.profile_id, 200 + 12 * 3600),
            "they sleep when the sign-in ends"
        );
        let other = ensure_login(&conn, &s, "alice", "oidc", "sub-2", &[], 300);
        assert_eq!(other.unwrap_err().code(), "bound");
        let by_proxy = ensure_login(&conn, &s, "alice", "proxy", "", &[], 300).unwrap();
        assert!(
            !by_proxy.is_admin,
            "the groups are the ones of this sign-in"
        );
    }

    #[test]
    fn sign_ins_make_no_login_where_the_settings_say_so() {
        let conn = db();
        let closed = env(&[("EMUSERVER_CREATE_USERS", "false")]);
        assert_eq!(
            ensure_login(&conn, &closed, "bob", "proxy", "", &[], 1)
                .unwrap_err()
                .code(),
            "no_account"
        );
        let open = env(&[("EMUSERVER_HOLD_NEW_USERS", "no")]);
        let bob = ensure_login(&conn, &open, "bob", "proxy", "", &[], 1).unwrap();
        assert!(!bob.held);
        assert_eq!(
            ensure_login(&conn, &open, " ", "proxy", "", &[], 1)
                .unwrap_err()
                .code(),
            "invalid"
        );
    }

    #[test]
    fn an_admin_gives_a_profile_a_login_lets_it_in_and_switches_it_off() {
        let conn = db();
        let s = env(&[("EMUSERVER_CREATE_USERS", "false")]);
        assert!(
            change_login(
                &conn,
                "admin",
                &LoginChange {
                    login: Some("root".into()),
                    ..Default::default()
                },
                1
            )
            .is_err()
        );
        assert!(
            change_login(
                &conn,
                "p_kid",
                &LoginChange {
                    approve: true,
                    ..Default::default()
                },
                1
            )
            .is_err()
        );
        let made = change_login(
            &conn,
            "p_kid",
            &LoginChange {
                login: Some("kid".into()),
                ..Default::default()
            },
            1,
        )
        .unwrap()
        .unwrap();
        assert!(!made.held && !made.bound);
        let kid = ensure_login(&conn, &s, "kid", "oidc", "sub-kid", &[], 5).unwrap();
        assert_eq!(
            (kid.profile_id.as_str(), kid.profile_name.as_str()),
            ("p_kid", "Kid"),
            "the profile with its saves"
        );
        change_login(
            &conn,
            "p_kid",
            &LoginChange {
                disabled: Some(true),
                ..Default::default()
            },
            6,
        )
        .unwrap();
        assert_eq!(
            ensure_login(&conn, &s, "kid", "oidc", "sub-kid", &[], 7)
                .unwrap_err()
                .code(),
            "disabled"
        );
        assert_eq!(shut_out(&conn, "p_kid"), Some("disabled"));
        change_login(
            &conn,
            "p_kid",
            &LoginChange {
                disabled: Some(false),
                unbind: true,
                ..Default::default()
            },
            8,
        )
        .unwrap();
        assert!(
            ensure_login(&conn, &s, "kid", "oidc", "sub-new", &[], 9).is_ok(),
            "unbound, another account binds it"
        );
        end_sign_in(&conn, "p_kid");
        assert!(signed_out(&conn, "p_kid"));
        assert!(!keys_awake(&conn, "p_kid", 11));
        assert!(keys_awake(&conn, "admin", 11), "a profile that is no login");
        change_login(
            &conn,
            "p_kid",
            &LoginChange {
                remove: true,
                ..Default::default()
            },
            12,
        )
        .unwrap();
        assert!(login_of(&conn, "p_kid").is_none());
    }

    #[test]
    fn new_user_policy_applies_to_auto_created_logins_and_refuses_admin_role() {
        let conn = db();
        let env_policy = r#"{"role":"user","can_issue_keys":true,"allow_download":false,"allow_save_sync":false,"allowed_systems":["nes","snes"]}"#;
        let environment = env(&[
            ("EMUSERVER_HOLD_NEW_USERS", "false"),
            ("EMUSERVER_NEW_USER_POLICY", env_policy),
            ("EMUSERVER_ADMIN_GROUP", "admins"),
        ]);
        assert_eq!(environment.new_user_policy.role, crate::access::Role::User);
        assert!(environment.new_user_policy.can_issue_keys);
        assert!(!environment.new_user_policy.allow_download);
        assert!(!environment.new_user_policy.allow_save_sync);
        assert_eq!(
            environment.new_user_policy.allowed_systems,
            Some(vec!["nes".to_owned(), "snes".to_owned()])
        );

        // Role 'admin' is refused when written through admin settings.
        let mut bad = Map::new();
        bad.insert("new_user_policy".into(), json!({ "role": "admin" }));
        assert!(write(&conn, &bad).is_err());

        // Overriding via page settings applies to newly auto-created logins.
        let mut changes = Map::new();
        changes.insert(
            "new_user_policy".into(),
            json!({
                "role": "kids",
                "allow_download": false,
                "allow_multiplayer": false,
                "allowed_systems": ["nes"],
                "kids": {
                    "allow_save_states": true,
                    "allow_save_delete": false,
                    "allow_favorites_edit": false,
                    "allow_settings": false
                }
            }),
        );
        write(&conn, &changes).unwrap();
        let current = load(&conn, &environment);
        assert_eq!(current.new_user_policy.role, crate::access::Role::Kids);
        assert_eq!(current.new_user_policy.allowed_systems, Some(vec!["nes".to_owned()]));

        let view = admin_view(&conn, &environment);
        assert_eq!(view["new_user_policy"]["from"], "page");
        assert_eq!(view["new_user_policy"]["value"]["role"], "kids");

        let kid_login = ensure_login(&conn, &current, "timmy", "proxy", "", &[], 100).unwrap();
        assert!(kid_login.created && !kid_login.held && !kid_login.is_admin);
        let stored_policy = crate::admin::profile_policy(&conn, &kid_login.profile_id).unwrap();
        assert_eq!(stored_policy.role, crate::access::Role::Kids);
        assert!(!stored_policy.allow_download);
        assert!(!stored_policy.allow_multiplayer);
        assert_eq!(stored_policy.allowed_systems, Some(vec!["nes".to_owned()]));

        // A user in admin_group gets admin while in the group, and drops back to the stored
        // default policy if removed from the group later.
        let adm = ensure_login(&conn, &current, "dana", "proxy", "", &["admins".into()], 100).unwrap();
        assert!(adm.is_admin);
        assert_eq!(
            crate::admin::profile_policy(&conn, &adm.profile_id).unwrap().role,
            crate::access::Role::Admin
        );
        let demoted = ensure_login(&conn, &current, "dana", "proxy", "", &[], 200).unwrap();
        assert!(!demoted.is_admin);
        assert_eq!(
            crate::admin::profile_policy(&conn, &demoted.profile_id).unwrap().role,
            crate::access::Role::Kids
        );

        // Clearing the page override hands control back to EMUSERVER_NEW_USER_POLICY.
        let mut reset = Map::new();
        reset.insert("new_user_policy".into(), Value::Null);
        write(&conn, &reset).unwrap();
        let reverted = load(&conn, &environment);
        assert_eq!(reverted.new_user_policy.role, crate::access::Role::User);
        assert!(reverted.new_user_policy.can_issue_keys);
        assert!(!reverted.new_user_policy.allow_save_sync);
    }
}
