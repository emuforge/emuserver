//! **The frontend as a module for a page**: its screens, the screen while a game loads, and the app's
//! own menu over a game, which runs in a worker of the page ([`game`]). The page gives it what the
//! player does and what the server says, and does what it asks for. It imports nothing.

mod game;
mod overlay;

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use forge_app::clock::Instant;
use forge_app::control::Control;
use forge_app::hotkeys::{HotkeyAction, HotkeyTracker, Hotkeys};
use forge_app::mirror::Game;
use forge_app::shell::{
    Button, DisplayMetrics, DragPhase, Ended, GameMenu, Held, InputSource, MenuFlow, PadSnapshot,
    Point, Touch, Touched, View,
};
use forge_app::standalone::Waker;
use forge_app::touch_controls::canonical_system;
use forge_app::ui_gpu::{UiBatches, UiFrame};
use frontend::core_settings::{resolve_launch_controls, resolve_launch_touch};
use frontend::draw::{Canvas, Text};
use frontend::front::Front;
use frontend::game_menu::InGame;
use frontend::home::{Home, Layout};
use frontend::library::Library;
use frontend::meta::Meta;
use frontend::meta::link::{Ask, Remote, Tell};
use frontend::remote::{self, RemoteGame, Save, SavedGame};
use frontend::settings::Settings;
use frontend::setup::{ServerInfo, ServerKeyInfo, ServerProfileSummary};
use game::Running;
use overlay::LoadingState;
use serde::{Deserialize, Serialize};

/// The folder of the small files that the server keeps for a person.
const KEPT: &str = "app";

struct WebState {
    held: Held,
    front: Front,
    loading: Option<LoadingState>,
    /// The game that the worker runs, and whether the menu is open over it.
    game: Option<Running>,
    menu_open: bool,
    /// Whether the browser window itself is currently fullscreen.
    browser_fullscreen: bool,
    /// Where the discs were when the menu opened.
    disc: usize,
    hotkeys: Hotkeys,
    hotkey_tracker: HotkeyTracker,
    ui_text: Text,
    size: (u32, u32),
    scale: f32,
    insets: [f32; 4],
    touch: bool,
    dark: bool,
    touch_gesture: Touch,
    touch_id: Option<i32>,
    touch_dragging: bool,
    rgba: Vec<u8>,
    frame: UiFrame,
    batches: UiBatches,
    /// The games menu's library on a canvas of its own on the GPU: its list, its batches, the
    /// epoch of that canvas's GPU, and whether it draws there.
    picker_frame: UiFrame,
    picker_batches: UiBatches,
    picker_epoch: u64,
    picker_gpu: bool,
    /// Which of the page's GPUs the textures are on.
    epoch: u64,
    loading_changed: bool,
    out_buf: Vec<u8>,
    /// The metadata's other end, which the host carries to the server and back.
    remote: Remote,
    /// What was asked and is not sent yet.
    asks: Vec<Ask>,
    /// Set when something arrived that the view has to look at.
    woken: Arc<AtomicBool>,
    /// The room over a game that several play.
    bar: frontend::room_ui::RoomUi,
    /// What the room's UI asked, for the page.
    bar_does: Vec<frontend::room_ui::UiDoes>,
    /// The size the room's UI was drawn at last, and whether it showed then.
    bar_drawn: ((u32, u32), bool),
    /// The room's UI as it was drawn last and before, and the first row of each that has something.
    bar_now: (Vec<u8>, usize),
    bar_before: (Vec<u8>, usize),
    /// The rows that the last drawing changed.
    bar_rows: std::ops::Range<usize>,
    /// When the games' art was given to the room's UI last.
    art_at: Option<forge_app::clock::Instant>,
    /// The library as the games menu drew it last.
    picker_pixels: Vec<u8>,
    /// The last click in the games menu, for a double click.
    picker_click: Option<(forge_app::clock::Instant, (f32, f32))>,
}

impl WebState {
    /// With the menu and the game that it is over, while it is open.
    fn menu<T>(&mut self, with: impl FnOnce(&mut InGame, &mut Running) -> T) -> Option<T> {
        let game = self.game.as_mut().filter(|_| self.menu_open)?;
        Some(with(self.front.home.in_game(), game))
    }

    /// The same, for what can end the menu or change the disc: the page does that. `false` when the
    /// menu is not open.
    fn menu_hears(&mut self, hear: impl FnOnce(&mut InGame, &mut Running) -> MenuFlow) -> bool {
        let Some(flow) = self.menu(hear) else {
            return false;
        };
        let menu = self.front.home.in_game();
        let (disc, path) = (menu.disc(), menu.disc_put_in().cloned());
        let stream_changes = menu.take_stream_changes();
        let room_asks = menu.take_room_asks();
        let copy = menu.take_copy();
        let Some(game) = self.game.as_mut() else {
            return true;
        };
        for ask in room_asks {
            game.actions
                .push(serde_json::json!({ "action": "room", "message": ask }));
        }
        if let Some(text) = copy {
            game.actions
                .push(serde_json::json!({ "action": "copy", "text": text }));
        }
        for (id, value) in stream_changes {
            game.actions.push(serde_json::json!({
                "action": "stream_setting",
                "id": id,
                "value": value,
            }));
        }
        if disc != self.disc {
            let action = path.and_then(|path| game::disc_action(&path, self.disc));
            game.actions.extend(action);
            self.disc = disc;
        }
        if flow == MenuFlow::Resume {
            game.actions.push(serde_json::json!({ "action": "resume" }));
        }
        true
    }

    /// The player does not want the game that is loading.
    fn cancel_loading(&mut self) {
        self.front
            .pending_actions
            .push(r#"{"action":"cancel_loading"}"#.into());
    }

    /// Pushes current viewport scale, safe-area insets, touch mode, and theme preference into the
    /// touch recognizer, `Front`, and active pause menu.
    fn apply_metrics(&mut self) {
        self.touch_gesture.set_scale(self.scale);
        let metrics = DisplayMetrics {
            scale: self.scale,
            insets: self.insets,
            touch: self.touch,
            dark_mode: Some(self.dark),
        };
        self.front.display_metrics(metrics);
        self.front.mark_changed();
        self.loading_changed = true;
        self.menu(|menu, _| menu.display_metrics(metrics));
    }

    /// Cancels any active touch gesture so state never leaks across screen transitions.
    fn cancel_touch(&mut self) {
        self.touch_id = None;
        if self.touch_dragging {
            self.touch_dragging = false;
            if self
                .menu(|menu, game| menu.drag(DragPhase::End, (0.0, 0.0), game))
                .is_none()
            {
                let _ = self.front.drag(DragPhase::End, (0.0, 0.0));
            }
        } else if self.touch_gesture.cancel()
            && self.loading.is_none()
            && self.menu(|menu, _| menu.scroll_end()).is_none()
        {
            self.front.scroll_end();
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<WebState>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut WebState) -> R) -> R {
    STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let st = borrow.as_mut().expect("emuserver-web not initialized");
        f(st)
    })
}

fn read_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        // SAFETY: host allocated this slice via `ef_alloc` and keeps it valid during the call.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

fn read_str<'a>(ptr: *const u8, len: usize) -> &'a str {
    std::str::from_utf8(read_bytes(ptr, len)).unwrap_or("")
}

fn btn_from_code(code: u32) -> Option<Button> {
    Some(match code {
        0 => Button::Up,
        1 => Button::Down,
        2 => Button::Left,
        3 => Button::Right,
        4 => Button::South,
        5 => Button::East,
        6 => Button::West,
        7 => Button::North,
        8 => Button::L1,
        9 => Button::R1,
        10 => Button::L2,
        11 => Button::R2,
        12 => Button::Start,
        13 => Button::Select,
        _ => return None,
    })
}

/// Allocates `len` bytes in wasm linear memory.
#[unsafe(no_mangle)]
pub extern "C" fn ef_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Frees memory previously returned by `ef_alloc`.
///
/// # Safety
/// `ptr` must have been returned by `ef_alloc` with the same `len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ef_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: matches `ef_alloc` allocation capacity.
        unsafe {
            let _ = Vec::from_raw_parts(ptr, 0, len.max(1));
        }
    }
}

/// Updates monotonic (`performance.now()`) and UTC wall clocks from the browser host.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_clock(now_ms: f64, unix_secs: u64) {
    forge_app::clock::set_now_ms(now_ms);
    forge_app::clock::set_unix_secs(unix_secs);
}

/// Why this module stopped, if it did.
static PANIC: Mutex<String> = Mutex::new(String::new());

/// Its length, and where it is.
#[unsafe(no_mangle)]
pub extern "C" fn ef_panic_len() -> usize {
    PANIC.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// See [`ef_panic_len`].
#[unsafe(no_mangle)]
pub extern "C" fn ef_panic_ptr() -> *const u8 {
    PANIC
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ptr()
}

/// Initializes the full emuforge `Front` view in `emuserver` mode.
#[unsafe(no_mangle)]
pub extern "C" fn ef_init(width: u32, height: u32, scale: f32, touch: u32) {
    std::panic::set_hook(Box::new(|why| {
        *PANIC.lock().unwrap_or_else(PoisonError::into_inner) = why.to_string();
    }));
    let lib = Library::from_entries(Vec::new());
    let empty = vec![
        "No games found on emuserver yet.".into(),
        "Open Settings -> Server to add read-only ROM folders or rescan.".into(),
    ];
    let is_touch = touch != 0;
    let (meta, remote) = Meta::remote();
    let mut home = Home::new(lib, empty, is_touch, None).with_meta(meta);
    home.frontend_data = KEPT.into();
    let mut settings = Settings::default();
    if is_touch {
        settings.view = Layout::Tiles;
    }
    let mut front = Front::new(home, settings, KEPT.into(), false);
    front.server_mode = true;
    front.set_gpu_accelerated(false);
    let woken = Arc::new(AtomicBool::new(true));
    let wake = woken.clone();
    front.shown(Waker::from_fn(move || wake.store(true, Ordering::Relaxed)));
    front.display_metrics(DisplayMetrics {
        scale: scale.max(1.0),
        insets: [0.0; 4],
        touch: is_touch,
        dark_mode: Some(true),
    });
    let size = (width.max(320), height.max(240));
    let scale = scale.max(1.0);
    let mut touch_gesture = Touch::default();
    touch_gesture.set_scale(scale);
    let hotkeys = Hotkeys::default();
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(WebState {
            front,
            held: Held::default(),
            loading: None,
            game: None,
            menu_open: false,
            browser_fullscreen: false,
            disc: 0,
            hotkeys,
            hotkey_tracker: HotkeyTracker::default(),
            ui_text: Text::new(),
            size,
            scale,
            insets: [0.0; 4],
            touch: is_touch,
            dark: true,
            touch_gesture,
            touch_id: None,
            touch_dragging: false,
            rgba: Vec::new(),
            frame: UiFrame::default(),
            batches: UiBatches::default(),
            picker_frame: UiFrame::default(),
            picker_batches: UiBatches::default(),
            picker_epoch: 1 << 40,
            picker_gpu: false,
            epoch: 0,
            loading_changed: false,
            out_buf: Vec::new(),
            remote,
            asks: Vec::new(),
            woken,
            bar: frontend::room_ui::RoomUi::new(),
            bar_does: Vec::new(),
            bar_drawn: ((0, 0), false),
            bar_now: Default::default(),
            bar_before: Default::default(),
            bar_rows: 0..0,
            art_at: None,
            picker_pixels: Vec::new(),
            picker_click: None,
        });
    });
}

/// Updates the WASM frontend's host locale hint from the browser (`navigator.languages`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_locale(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len).trim();
    let tag = (!raw.is_empty()).then_some(raw);
    with_state(|st| {
        st.front.set_locale_hint(tag);
    });
}

/// Updates viewport dimensions, scale factor, touch mode, and whether the person's system is dark.
#[unsafe(no_mangle)]
pub extern "C" fn ef_resize(width: u32, height: u32, scale: f32, touch: u32, dark: u32) {
    with_state(|st| {
        st.size = (width.max(320), height.max(240));
        st.scale = scale.max(1.0);
        st.touch = touch != 0;
        st.dark = dark != 0;
        st.apply_metrics();
    });
}

/// Updates safe-area insets in physical canvas pixels (`left, top, right, bottom`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_insets(left: f32, top: f32, right: f32, bottom: f32) {
    with_state(|st| {
        let next = [left.max(0.0), top.max(0.0), right.max(0.0), bottom.max(0.0)];
        if st.insets != next {
            st.insets = next;
            st.apply_metrics();
        }
    });
}

#[derive(Deserialize)]
struct ApiProfileJson {
    id: String,
    name: String,
    #[serde(default)]
    is_admin: bool,
    #[serde(default)]
    role: Option<frontend::access::AccessRole>,
    #[serde(default)]
    can_issue_keys: bool,
    #[serde(default)]
    permissions: Option<frontend::access::KeyPermissions>,
    #[serde(default)]
    key_count: usize,
}

#[derive(Deserialize)]
struct ApiKeyJson {
    id: String,
    name: String,
    prefix: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    client: String,
    created_at: i64,
    #[serde(default)]
    last_used: Option<i64>,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    role: Option<frontend::access::AccessRole>,
    #[serde(default)]
    can_issue_keys: bool,
    #[serde(default)]
    is_profile_key: bool,
    #[serde(default)]
    permissions: Option<frontend::access::KeyPermissions>,
}

#[derive(Deserialize)]
struct ApiServerInfo {
    #[serde(default)]
    version: String,
    #[serde(default)]
    public_url: String,
    #[serde(default)]
    current_profile: String,
    #[serde(default)]
    current_profile_name: String,
    #[serde(default = "default_true")]
    is_admin: bool,
    #[serde(default)]
    can_issue_keys: bool,
    #[serde(default)]
    games: usize,
    #[serde(default)]
    cores: usize,
    #[serde(default)]
    folders: Vec<String>,
    #[serde(default)]
    profiles: Vec<ApiProfileJson>,
    #[serde(default)]
    keys: Vec<ApiKeyJson>,
    #[serde(default)]
    last_created_key: Option<String>,
    #[serde(default)]
    last_created_qr: Option<String>,
    #[serde(default)]
    last_created_browser_url: Option<String>,
    #[serde(default)]
    last_created_key_name: Option<String>,
    #[serde(default)]
    last_created_key_profile: Option<String>,
    #[serde(default)]
    has_igdb: bool,
    #[serde(default)]
    has_sgdb: bool,
    #[serde(default)]
    cache_entries: usize,
    #[serde(default)]
    cache_bytes: u64,
    #[serde(default)]
    cache_cores_bytes: u64,
    #[serde(default)]
    cache_roms_bytes: u64,
    #[serde(default)]
    cache_art_bytes: u64,
    #[serde(default)]
    role: Option<frontend::access::AccessRole>,
    #[serde(default)]
    permissions: Option<frontend::access::KeyPermissions>,
    #[serde(default)]
    kids_games: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// Updates live `emuserver` status displayed inside Settings -> Server.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_server_info(ptr: *const u8, len: usize) {
    let Ok(raw) = serde_json::from_str::<ApiServerInfo>(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| {
        let profiles = raw
            .profiles
            .into_iter()
            .map(|p| {
                let default_perms = if p.is_admin {
                    frontend::access::KeyPermissions::unrestricted()
                } else {
                    frontend::access::KeyPermissions::standard_user()
                };
                let permissions = p.permissions.unwrap_or(default_perms);
                let role = p.role.unwrap_or(permissions.role);
                let can_issue_keys = p.can_issue_keys || permissions.can_issue_keys;
                ServerProfileSummary {
                    id: p.id,
                    name: p.name,
                    is_admin: p.is_admin,
                    role,
                    can_issue_keys,
                    permissions,
                    key_count: p.key_count,
                }
            })
            .collect();
        let keys = raw
            .keys
            .into_iter()
            .map(|k| {
                let perms = k.permissions.unwrap_or_default();
                let role = k.role.unwrap_or(perms.role);
                let can_issue_keys = k.can_issue_keys || perms.can_issue_keys;
                let mut item = ServerKeyInfo::default();
                item.id = k.id;
                item.name = k.name;
                item.prefix = k.prefix;
                item.profile = k.profile;
                item.client = k.client;
                item.created_at = k.created_at;
                item.last_used = k.last_used;
                item.expires_at = k.expires_at;
                item.state = if k.state.is_empty() {
                    "active".into()
                } else {
                    k.state
                };
                item.role = role;
                item.can_issue_keys = can_issue_keys;
                item.is_profile_key = k.is_profile_key;
                item.permissions = perms;
                item
            })
            .collect();
        let default_perms = if raw.is_admin {
            frontend::access::KeyPermissions::unrestricted()
        } else {
            frontend::access::KeyPermissions::standard_user()
        };
        let permissions = raw.permissions.unwrap_or(default_perms);
        let role = raw.role.unwrap_or(permissions.role);
        let can_issue_keys = raw.can_issue_keys || permissions.can_issue_keys;
        let mut info = ServerInfo::default();
        info.version = raw.version;
        info.public_url = raw.public_url;
        info.current_profile = raw.current_profile;
        info.current_profile_name = raw.current_profile_name;
        info.is_admin = raw.is_admin;
        info.games = raw.games;
        info.cores = raw.cores;
        info.folders = raw.folders;
        info.profiles = profiles;
        info.keys = keys;
        info.last_created_key = raw.last_created_key;
        info.last_created_qr = raw.last_created_qr;
        info.last_created_browser_url = raw.last_created_browser_url;
        info.last_created_key_name = raw.last_created_key_name;
        info.last_created_key_profile = raw.last_created_key_profile;
        info.has_igdb = raw.has_igdb;
        info.has_sgdb = raw.has_sgdb;
        info.cache_entries = raw.cache_entries;
        info.cache_bytes = raw.cache_bytes;
        info.cache_cores_bytes = raw.cache_cores_bytes;
        info.cache_roms_bytes = raw.cache_roms_bytes;
        info.cache_art_bytes = raw.cache_art_bytes;
        info.role = role;
        info.can_issue_keys = can_issue_keys;
        info.permissions = permissions;
        info.kids_games = raw.kids_games;
        st.front.set_server_info(info);
    });
}

/// Delivers server folder rescan progress or completion counts to the WASM frontend.
#[unsafe(no_mangle)]
pub extern "C" fn ef_server_rescan_status(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct RescanMsg {
        #[serde(default)]
        status: String,
        #[serde(default)]
        total: Option<usize>,
        #[serde(default)]
        added: Option<usize>,
        #[serde(default)]
        removed: Option<usize>,
        #[serde(default)]
        message: Option<String>,
    }
    if let Ok(msg) = serde_json::from_str::<RescanMsg>(read_str(ptr, len)) {
        with_state(|st| {
            st.front.apply_server_rescan_status(
                &msg.status,
                msg.total,
                msg.added,
                msg.removed,
                msg.message,
            );
        });
    }
}

/// Delivers server core disk-refresh or update-check feedback to the WASM frontend.
#[unsafe(no_mangle)]
pub extern "C" fn ef_server_cores_status(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct CoresStatusMsg {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        manual: bool,
        #[serde(default = "default_true")]
        online: bool,
        #[serde(default)]
        count: usize,
        #[serde(default)]
        added: usize,
        #[serde(default)]
        updated: usize,
        #[serde(default)]
        removed: usize,
        #[serde(default)]
        updated_names: Vec<String>,
        #[serde(default)]
        error: Option<String>,
    }
    fn default_true() -> bool {
        true
    }
    if let Ok(msg) = serde_json::from_str::<CoresStatusMsg>(read_str(ptr, len)) {
        with_state(|st| {
            st.front.apply_server_cores_status(
                &msg.kind,
                msg.ok,
                msg.manual,
                msg.online,
                msg.count,
                msg.added,
                msg.updated,
                msg.removed,
                &msg.updated_names,
                msg.error.as_deref(),
            );
        });
    }
}

/// Delivers the result of a same-origin `GET /api/docs/{repo}/{*path}` fetch to the WASM frontend.
#[unsafe(no_mangle)]
pub extern "C" fn ef_docs_result(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct DocsResultMsg {
        #[serde(default)]
        repo: String,
        #[serde(default)]
        path: String,
        #[serde(default)]
        is_summary: bool,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        markdown: String,
        #[serde(default)]
        error: String,
        #[serde(default)]
        cache: String,
    }
    if let Ok(msg) = serde_json::from_str::<DocsResultMsg>(read_str(ptr, len)) {
        let outcome = if msg.ok {
            Ok(msg.markdown.as_str())
        } else if msg.error.is_empty() {
            Err("Failed to load documentation")
        } else {
            Err(msg.error.as_str())
        };
        with_state(|st| {
            st.front.apply_doc_fetch_result(
                &msg.repo,
                &msg.path,
                msg.is_summary,
                outcome,
                &msg.cache,
            );
        });
    }
}

/// Shows an admin the sign-in settings and logins: `{"view": GET /api/server/signin, "note": text or
/// null}`, the note being what to say of what was done to them.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_server_signin(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct Said {
        view: frontend::signin::SignInView,
        note: Option<String>,
    }
    if let Ok(said) = serde_json::from_str::<Said>(read_str(ptr, len)) {
        with_state(|st| st.front.set_server_signin(said.view, said.note));
    }
}

/// Loads persisted `settings.txt` text from `emuserver`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_settings(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    if raw.trim().is_empty() {
        return;
    }
    let parsed = Settings::parse(raw);
    with_state(|st| {
        st.front.settings = parsed.clone();
        st.front.settings.fullscreen = st.browser_fullscreen;
        st.front.home.is_fullscreen = st.browser_fullscreen;
        frontend::i18n::apply(parsed.language.as_deref());
        st.front.home.set_layout(parsed.view);
        st.front.home.set_theme_spec(parsed.theme.clone());
        st.front.home.set_provider(parsed.provider);
        if let Some(meta) = st.front.home.meta_mut() {
            meta.set_sgdb_options(parsed.sgdb_options());
        }
        st.front
            .home
            .set_arcade(parsed.arcade_provider, parsed.arcade_art);
        st.front.home.set_regions(parsed.regions.clone());
        st.front.home.set_favorites(parsed.favorites.clone());
        st.front.home.search_limit_to_tab = parsed.search_limit_to_tab;
        st.front.home.mobile_mode = parsed.mobile_mode;
        st.front.home.ports = parsed.port_tunings();
        st.front.mark_changed();
    });
}

/// Loads persisted `hotkeys.txt` text from `emuserver` into both `Front` and the live in-game tracker.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_hotkeys(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    if raw.trim().is_empty() {
        return;
    }
    let parsed = Hotkeys::parse(raw);
    with_state(|st| {
        st.hotkeys = parsed;
        // The menu over a game reads them there.
        let _ = st.hotkeys.write(Path::new(KEPT));
        st.front.set_hotkeys_text(raw);
    });
}

/// Returns updated `hotkeys.txt` bytes if any shortcut changed in Settings -> Controllers -> Hotkeys.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_hotkeys() -> usize {
    with_state(|st| {
        let Some(text) = st.front.take_hotkeys_text() else {
            return 0;
        };
        let parsed = Hotkeys::parse(&text);
        st.hotkeys = parsed.clone();
        st.out_buf = text.into_bytes();
        st.out_buf.len()
    })
}

/// Evaluates the shared `forge_app::hotkeys::HotkeyTracker` against connected gamepad bitmasks
/// (`0..=16`, matching `PadSnapshot` / `PadInput::is_pressed_mask`). Returns JSON
/// `{ triggered: [...], fast_forward_held, block_game }`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_poll_game_hotkeys(mask: u32, connected: u32) -> usize {
    with_state(|st| {
        let masks: &[u32] = if connected != 0 { &[mask] } else { &[] };
        let poll =
            st.hotkey_tracker
                .poll_masks(&st.hotkeys, masks, forge_app::clock::Instant::now());
        let triggered: Vec<&'static str> = poll.triggered.iter().map(|a| a.key()).collect();
        let val = serde_json::json!({
            "triggered": triggered,
            "fast_forward_held": poll.fast_forward_held,
            "block_game": poll.block_game,
        });
        st.out_buf = val.to_string().into_bytes();
        st.out_buf.len()
    })
}

/// Resolves a browser `KeyboardEvent.code` against the user's configured `hotkeys.keys`.
/// Returns action key string bytes (`"menu"`, `"save_state"`, etc.) or `0` if unbound.
#[unsafe(no_mangle)]
pub extern "C" fn ef_hotkey_for_key(code_ptr: *const u8, code_len: usize, alt: u32) -> usize {
    let code = read_str(code_ptr, code_len);
    with_state(|st| {
        let action: Option<&'static str> = if alt != 0 && (code == "Enter" || code == "NumpadEnter")
        {
            Some("fullscreen")
        } else if code == "Escape" {
            Some("menu")
        } else {
            let mut found = None;
            for (i, act) in HotkeyAction::ALL.into_iter().enumerate() {
                let bound = st.hotkeys.keys[i].trim();
                if !bound.is_empty() && bound.eq_ignore_ascii_case(code) {
                    found = Some(act.key());
                    break;
                }
            }
            found
        };
        let Some(name) = action else { return 0 };
        st.out_buf = name.as_bytes().to_vec();
        st.out_buf.len()
    })
}

/// Returns updated `settings.txt` bytes if any setting changed since the last call.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_settings() -> usize {
    with_state(|st| {
        let Some(text) = st.front.take_settings_text() else {
            return 0;
        };
        st.out_buf = text.into_bytes();
        st.out_buf.len()
    })
}

/// Returns `1` if the user clicked Rescan inside the Rust UI.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_rescan() -> u32 {
    with_state(|st| u32::from(st.front.take_rescan_requested()))
}

/// Drains one queued JSON action from Settings -> Server / Metadata.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_action() -> usize {
    with_state(|st| {
        let list = st.front.take_pending_actions();
        if list.is_empty() {
            return 0;
        }
        st.out_buf = serde_json::to_vec(&list).unwrap_or_default();
        st.out_buf.len()
    })
}

/// What the server says of its live rooms, and of the one that this person asked to come into.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RoomsTold {
    Rooms(Vec<frontend::live_rooms::Room>),
    Line(frontend::live_rooms::Line),
    Waiting(String),
    Said(String),
    /// They are in it.
    Left {},
}

/// Tells the screen of the live rooms what the page heard, as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn ef_rooms_tell(ptr: *const u8, len: usize) {
    use frontend::live_rooms::Asking;
    let Ok(told) = serde_json::from_str(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| {
        let home = &mut st.front.home;
        let changed = match told {
            RoomsTold::Rooms(rooms) => home.rooms.came("", "", rooms),
            RoomsTold::Line(line) => home.rooms.connected("", "", line),
            RoomsTold::Waiting(says) => {
                home.rooms.told(Some(Asking::Waiting(says)));
                true
            }
            RoomsTold::Said(says) => {
                home.rooms.told(Some(Asking::Said(says)));
                true
            }
            RoomsTold::Left {} => {
                home.rooms.left();
                true
            }
        };
        if changed {
            home.mark_changed();
        }
    });
}

/// Opens or closes Settings (wired to Xbox / Guide button on controllers).
#[unsafe(no_mangle)]
pub extern "C" fn ef_toggle_settings() {
    with_state(|st| st.front.toggle_settings());
}

/// Tracks mouse pointer hover position; returns `1` when over an interactive target.
#[unsafe(no_mangle)]
pub extern "C" fn ef_hover(x: f64, y: f64) -> u32 {
    with_state(|st| {
        let in_menu = st.menu(|menu, _| menu.hover(Some((x, y))));
        u32::from(in_menu.unwrap_or_else(|| st.front.hover(Some((x, y)))))
    })
}

/// Forwards live connected gamepad snapshots (name, buttons bitmask, sticks, triggers) into
/// `Front::pads()` so Settings -> Controllers live tester & remapping match native behavior.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pads(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct PadJson {
        name: String,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        sticks: [f32; 4],
        #[serde(default)]
        triggers: [f32; 2],
    }
    let Ok(raw) = serde_json::from_str::<Vec<PadJson>>(read_str(ptr, len)) else {
        return;
    };
    let snaps: Vec<PadSnapshot> = raw
        .into_iter()
        .map(|p| PadSnapshot {
            name: p.name,
            buttons: p.buttons,
            sticks: p.sticks,
            triggers: p.triggers,
        })
        .collect();
    with_state(|st| {
        if st.menu(|menu, _| menu.pads(&snaps)).is_none() {
            st.front.pads(&snaps);
        }
    });
}

/// Clears hover highlight when the pointer leaves the canvas.
#[unsafe(no_mangle)]
pub extern "C" fn ef_hover_leave() {
    with_state(|st| {
        st.menu(|menu, _| menu.hover(None));
        let _ = st.front.hover(None);
    });
}

/// Takes what the server says of its cores (`GET /api/cores`), with those that are coming as ids.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_cores(ptr: *const u8, len: usize) {
    if let Ok(cores) = serde_json::from_str::<Vec<serde_json::Value>>(read_str(ptr, len)) {
        frontend::cores::set_server_cores(&cores);
        with_state(|st| st.front.cores_changed());
    }
}

/// Whether the browser's Back has something to go back from here, but a game.
#[unsafe(no_mangle)]
pub extern "C" fn ef_goes_back() -> u32 {
    with_state(|st| u32::from(st.menu_open || st.loading.is_some() || st.front.goes_back()))
}

/// Goes back one step, as the gamepad's button for it does.
#[unsafe(no_mangle)]
pub extern "C" fn ef_back() {
    with_state(|st| {
        st.front.input_source(InputSource::MouseKeyboard);
        st.menu(|menu, _| menu.input_source(InputSource::MouseKeyboard));
        if st.menu_hears(|menu, game| menu.go_back(game)) {
            return;
        }
        if st.loading.is_some() {
            st.cancel_loading();
        } else {
            let _ = st.front.back();
        }
    });
}

/// Notes that a game of the library was played now, by its id.
#[unsafe(no_mangle)]
pub extern "C" fn ef_played(ptr: *const u8, len: usize) {
    with_state(|st| st.front.home.played_remote(read_str(ptr, len)));
}

/// Replaces the library with the list of `/api/games`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_games(ptr: *const u8, len: usize) {
    let Ok(games) = serde_json::from_str::<Vec<RemoteGame>>(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| {
        st.front
            .home
            .set_remote_entries(games.iter().filter_map(RemoteGame::entry).collect());
        st.front.mark_changed();
    });
}

/// The connection to the server is a new one: what is shown is asked about again.
#[unsafe(no_mangle)]
pub extern "C" fn ef_meta_connected() {
    with_state(|st| {
        st.asks.clear();
        st.remote.teller.connected();
    });
}

/// What the server's metadata worker said, as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn ef_meta_tell(ptr: *const u8, len: usize) -> u32 {
    let Ok(tell) = serde_json::from_str::<Tell>(read_str(ptr, len)) else {
        return 0;
    };
    with_state(|st| st.remote.teller.tell(tell));
    1
}

/// What is asked of it, as a JSON list, or nothing.
#[unsafe(no_mangle)]
pub extern "C" fn ef_meta_take_asks() -> usize {
    with_state(|st| {
        st.asks.extend(st.remote.asks.take());
        if st.asks.is_empty() {
            return 0;
        }
        st.out_buf = serde_json::to_vec(&std::mem::take(&mut st.asks)).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Whether the player wants to give a picture of their own, which comes to [`ef_own_art`].
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_wants_art_file() -> u32 {
    with_state(|st| u32::from(st.front.home.take_wants_art_file()))
}

/// The picture that the player gave: the bytes of its file.
#[unsafe(no_mangle)]
pub extern "C" fn ef_own_art(ptr: *const u8, len: usize) {
    let bytes = read_bytes(ptr, len).to_vec();
    with_state(|st| {
        st.front.home.own_art(bytes);
        st.front.mark_changed();
    });
}

/// What the screens of saves ask of the server, as a JSON list, or nothing.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_save_asks() -> usize {
    with_state(|st| {
        let asks = st.front.take_save_asks();
        if asks.is_empty() {
            return 0;
        }
        st.out_buf = serde_json::to_vec(&asks).unwrap_or_default();
        st.out_buf.len()
    })
}

/// What the server answered: `{file, saves}` for one game, `{all}` for all, or `{error}` with
/// either.
#[unsafe(no_mangle)]
pub extern "C" fn ef_saves_came(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct Came {
        file: Option<String>,
        #[serde(default)]
        saves: Vec<Save>,
        #[serde(default)]
        all: Vec<SavedGame>,
        error: Option<String>,
    }
    let Ok(came) = serde_json::from_str::<Came>(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| match came.file {
        Some(file) => st
            .front
            .saves_came(&file, came.error.map_or(Ok(came.saves), Err)),
        None => st
            .front
            .all_saves_came(came.error.map_or(Ok(came.all), Err)),
    });
}

/// What is on the screen, for tests and for people who do not see it: each control with its name,
/// its place and its state, and the text, as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn ef_inspect() -> usize {
    with_state(|st| {
        let mut out = forge_app::ui_inspect::UiRecorder::new();
        let size = st.size;
        if st
            .menu(|menu, game| menu.inspect(size, game, &mut out))
            .is_none()
        {
            st.front.inspect(size, &mut out);
        }
        let display = DisplayMetrics {
            scale: st.scale,
            insets: st.insets,
            touch: st.touch,
            dark_mode: None,
        };
        st.out_buf = out
            .finish(st.size, display)
            .to_json(None, true)
            .to_string()
            .into_bytes();
        st.out_buf.len()
    })
}

/// The icon (PNG) of an emulator, by its id: its length, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn ef_emulator_icon(ptr: *const u8, len: usize) -> usize {
    let id = read_str(ptr, len);
    let icon = frontend::SYSTEMS
        .iter()
        .find(|s| s.emulator_id() == Some(id))
        .and_then(|s| s.icon_png());
    with_state(|st| {
        st.out_buf = icon.unwrap_or_default();
        st.out_buf.len()
    })
}

/// A QR code as a picture (PNG) to send to somebody, from `{"text", "name", "browser"}`: its length,
/// or 0.
#[unsafe(no_mangle)]
pub extern "C" fn ef_qr_png(ptr: *const u8, len: usize) -> usize {
    #[derive(Deserialize)]
    struct Wanted {
        text: String,
        name: String,
        browser: bool,
    }
    let Ok(wanted) = serde_json::from_str::<Wanted>(read_str(ptr, len)) else {
        return 0;
    };
    let what = if wanted.browser {
        "Scan to open the games in a browser"
    } else {
        "Scan with the emuforge app: Pair with a Server"
    };
    let png = frontend::qr::picture(&wanted.text, [what, &wanted.name]);
    with_state(|st| {
        st.out_buf = png.unwrap_or_default();
        st.out_buf.len()
    })
}

/// Shows or updates the in-canvas ROM/core download loading screen.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_loading(ptr: *const u8, len: usize) {
    if let Ok(state) = serde_json::from_str::<LoadingState>(read_str(ptr, len)) {
        with_state(|st| {
            if st.loading.is_none() {
                st.cancel_touch();
            }
            st.loading = Some(state);
            st.loading_changed = true;
        });
    }
}

/// Clears the in-canvas loading screen.
#[unsafe(no_mangle)]
pub extern "C" fn ef_clear_loading() {
    with_state(|st| {
        if st.loading.is_some() {
            st.cancel_touch();
        }
        st.loading = None;
        st.front.mark_changed();
    });
}

/// The worker has the core of a game: from its `hello` and what the player chose for the game, the
/// values of the settings (`{"core", "page"}`), or why not (`{"error"}`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_comes(ptr: *const u8, len: usize) -> usize {
    #[derive(Deserialize)]
    struct Comes {
        hello: serde_json::Value,
        id: String,
        title: String,
        system: String,
        #[serde(default)]
        streamed: bool,
    }
    let Ok(comes) = serde_json::from_str::<Comes>(read_str(ptr, len)) else {
        return 0;
    };
    with_state(|st| {
        let game = Game {
            id: comes.id,
            title: comes.title,
            frame_rate: 60.0,
            changes_discs: false,
        };
        let mut running = match Running::new(comes.hello, &game, &comes.system, comes.streamed) {
            Ok(running) => running,
            Err(e) => {
                st.out_buf = serde_json::json!({ "error": e }).to_string().into_bytes();
                return st.out_buf.len();
            }
        };
        let menu = st.front.home.in_game();
        let profile = menu.profile_of(&running);
        let emu_name = running.session().emulator().name;
        let data = Path::new(KEPT).join(emu_name);
        let controls = resolve_launch_controls(&profile, Some(&data));
        let touch = resolve_launch_touch(&profile, Path::new(KEPT), canonical_system(emu_name));
        let using_touch = st.touch || st.front.settings.mobile_mode;
        let stream_resolved = frontend::core_settings::resolve_stream_settings(emu_name, &profile);
        let mut chosen = running.choose(&profile, controls.as_deref(), touch, using_touch);
        // Browser fullscreen requires a user gesture, so the in-game menu must reflect the actual
        // live window state rather than a saved profile preference.
        running.sync_fullscreen(st.browser_fullscreen);
        if let Some(obj) = chosen.as_object_mut() {
            obj.insert("stream".into(), serde_json::json!(stream_resolved));
        }
        st.front.home.in_game().set_streamed(comes.streamed);
        st.out_buf = chosen.to_string().into_bytes();
        st.game = Some(running);
        st.out_buf.len()
    })
}

/// The game runs, and this is what its core says of it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_runs(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct Runs {
        id: String,
        title: String,
        frame_rate: f64,
        changes_discs: bool,
        /// What the core says of the running game.
        #[serde(default)]
        info: serde_json::Value,
    }
    let Ok(Runs {
        id,
        title,
        frame_rate,
        changes_discs,
        info,
    }) = serde_json::from_str(read_str(ptr, len))
    else {
        return;
    };
    with_state(|st| {
        let fullscreen = st.browser_fullscreen;
        if let Some(running) = st.game.as_mut() {
            // The core said what it is before, so this is as good.
            let _ = running.runs(
                &Game {
                    id,
                    title,
                    frame_rate,
                    changes_discs,
                },
                &info,
            );
            running.sync_fullscreen(fullscreen);
        }
    });
}

/// What each player holds, from the keys, touch controls, and gamepads:
/// `[[buttons, [axes], [lt, rt]], ...]`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_input(ptr: *const u8, len: usize) -> usize {
    let Ok(held) = serde_json::from_str(read_str(ptr, len)) else {
        return 0;
    };
    with_state(|st| {
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        let players: Vec<_> = running
            .players(&held)
            .into_iter()
            .map(|(input, triggers)| (input.buttons, input.axes, triggers))
            .collect();
        st.out_buf = serde_json::to_vec(&players).unwrap_or_default();
        st.out_buf.len()
    })
}

/// The app's shaders for the game's picture: the vertex one (0) and the fragment one (1).
#[unsafe(no_mangle)]
pub extern "C" fn ef_picture_shader(which: u32) -> usize {
    with_state(|st| {
        st.out_buf = forge_app::picture::shaders()[usize::from(which != 0)]
            .clone()
            .into_bytes();
        st.out_buf.len()
    })
}

/// Where the game's picture is in a window of this size, as four numbers of 32 bits: its left and
/// bottom edges, and its size ([`Running::place`]).
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_place(
    window_width: u32,
    window_height: u32,
    width: u32,
    height: u32,
    core: f64,
    square: f64,
) -> usize {
    with_state(|st| {
        let (insets, menu_open) = (st.insets, st.menu_open);
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        let place = running.place(
            (window_width, window_height),
            (width, height),
            core,
            square,
            insets,
            menu_open,
        );
        st.out_buf = place.iter().flat_map(|at| at.to_le_bytes()).collect();
        st.out_buf.len()
    })
}

/// Delivers a multi-touch pointer event (`phase`: 0=Down, 1=Move, 2=Up, 3=Cancel) to the in-game
/// touch controller overlay. Returns a bitmask:
/// `1` = open pause menu, `2` = inputs changed, `4` = overlay/layout changed, `8` = touch disabled.
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_touch(
    phase: u32,
    id: i32,
    x: f32,
    y: f32,
    window_width: u32,
    window_height: u32,
    core: f64,
    square: f64,
) -> u32 {
    with_state(|st| {
        if st.menu_open || st.loading.is_some() {
            return 0;
        }
        let insets = st.insets;
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        running.touch_event(
            phase,
            id,
            (x, y),
            (window_width, window_height),
            insets,
            (core, square),
        )
    })
}

/// Updates the live controller hint from the running core (e.g. PS1 DualShock activation).
/// Returns `1` if the touch layout changed and needs a redraw.
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_controller(ptr: *const u8, len: usize) -> u32 {
    let hint = read_str(ptr, len);
    let hint = (!hint.is_empty()).then_some(hint);
    with_state(|st| {
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        u32::from(running.set_controller_hint(hint))
    })
}

/// Clears all held in-game touch fingers (e.g. on pause, tab blur, or exit).
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_touch_clear() {
    with_state(|st| {
        if let Some(running) = st.game.as_mut() {
            running.clear_touch();
        }
    });
}

/// Polls one frame of direct picture taps outside touch controls (DS touch, light guns, paddles).
/// Returns JSON `{"dot": [x, y] | null, "pressed": bool}` or `0` when idle.
#[unsafe(no_mangle)]
pub extern "C" fn ef_game_touch_tap(game_width: u32, game_height: u32) -> usize {
    with_state(|st| {
        if st.menu_open || st.loading.is_some() {
            return 0;
        }
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        let Some(val) = running.poll_touch_tap((game_width, game_height)) else {
            return 0;
        };
        st.out_buf = val.to_string().into_bytes();
        st.out_buf.len()
    })
}

/// Returns JSON describing any needed full or dirty-rect update for `#touch-canvas`, or `0` when
/// nothing visually changed.
#[unsafe(no_mangle)]
pub extern "C" fn ef_touch_overlay(
    window_width: u32,
    window_height: u32,
    core: f64,
    square: f64,
    force: u32,
) -> usize {
    with_state(|st| {
        let (insets, menu_open) = (st.insets, st.menu_open);
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        let Some(val) = running.update_touch_overlay(
            (window_width, window_height),
            insets,
            core,
            square,
            menu_open,
            force != 0,
        ) else {
            return 0;
        };
        st.out_buf = val.to_string().into_bytes();
        st.out_buf.len()
    })
}

/// Opens the app's own menu over the game, which is held.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_open(ptr: *const u8, len: usize) {
    let Ok(opening) = serde_json::from_str(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| {
        st.cancel_touch();
        let fullscreen = st.browser_fullscreen;
        let Some(running) = st.game.as_mut() else {
            return;
        };
        running.clear_touch();
        running.opens(&opening);
        running.sync_fullscreen(fullscreen);
        let menu = st.front.home.in_game();
        menu.open(running);
        st.disc = menu.disc();
        st.menu_open = true;
    });
}

/// What a room said, with what the page knows that the room does not: the address that its links
/// are made into, and the games that its host can change to. Gives words to show over the game,
/// if any, as `{"toast": ...}`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_room_heard(ptr: *const u8, len: usize) -> usize {
    #[derive(Deserialize)]
    struct Heard {
        message: forge_stream::room::FromRoom,
        /// The page's address, which a link's `#room=...&invite=...` follows.
        address: String,
        #[serde(default)]
        games: Vec<(String, String)>,
    }
    let Ok(heard) = serde_json::from_str::<Heard>(read_str(ptr, len)) else {
        return 0;
    };
    with_state(|st| {
        let menu = st.front.home.in_game();
        let mut beep = false;
        let toast = match heard.message {
            forge_stream::room::FromRoom::Welcome { ref room, .. } => {
                let id = room.id.clone();
                let address = |token: &str| format!("{}#room={id}&invite={token}", heard.address);
                let Some((mut view, _)) =
                    frontend::room_menu::RoomView::welcome(heard.message, address)
                else {
                    return 0;
                };
                view.games = heard.games;
                st.bar.welcome(&view);
                menu.set_room(Some(view));
                None
            }
            message => {
                let before = menu.room().map(|room| room.state.game.generation);
                let words = menu.room_mut().and_then(|room| room.hear(message.clone()));
                let you = menu.room().map_or(0, |room| room.you);
                if let forge_stream::room::FromRoom::State { room } = &message
                    && before.is_some_and(|b| b != room.game.generation)
                {
                    st.bar.swapped(&room.game.title);
                }
                beep = st.bar.hear(&message, you);
                words
            }
        };
        // A guest's room looks as its host's does.
        if let Some(room) = st.front.home.in_game().room().cloned()
            && !room.hosting()
        {
            st.front.home.set_room_theme(room.state.theme.as_deref());
        }
        st.out_buf = serde_json::json!({ "toast": toast, "beep": beep })
            .to_string()
            .into_bytes();
        st.out_buf.len()
    })
}

/// The games menu has the library, as the home screen draws it, while it is open; what is
/// launched there is the room's next game.
fn sync_picker(st: &mut WebState) {
    let open = bar_shows(st) && (st.bar.picker().is_some() || st.bar.wants_art());
    if open && !st.front.home.picker_open() {
        let ids: Vec<String> = st
            .front
            .home
            .in_game()
            .room()
            .map(|room| room.games.iter().map(|(id, _)| id.clone()).collect())
            .unwrap_or_default();
        st.front.home.open_picker(&ids);
    } else if !open && st.front.home.picker_open() {
        st.front.home.close_picker();
    }
    let playing = st
        .front
        .home
        .in_game()
        .room()
        .map(|room| room.state.game.id.clone());
    if let Some(game_id) = st
        .front
        .home
        .take_picked()
        .filter(|id| Some(id) != playing.as_ref())
    {
        st.bar_does.push(frontend::room_ui::UiDoes::Room(
            forge_stream::room::ToRoom::ChangeGame { game_id },
        ));
        st.bar.close_games();
        st.front.home.close_picker();
    }
    // The front end's own work goes on while its library is in the menu: the server's list and
    // its pictures come as they do on the home screen.
    if st.front.home.picker_open() {
        let _ = st.front.woken();
    }
}

/// Draws the library into the games menu's place of `pixels`, a picture of `size`.
fn draw_picker(st: &mut WebState, pixels: &mut [u8], size: (u32, u32), area: frontend::draw::Rect) {
    let (w, h) = (area.w.max(1.0) as u32, area.h.max(1.0) as u32);
    let mut own = std::mem::take(&mut st.picker_pixels);
    own.clear();
    own.resize(w as usize * h as usize * 4, 0);
    st.front.home.draw_picker(&mut own, (w, h));
    let (x0, y0) = (area.x.max(0.0) as usize, area.y.max(0.0) as usize);
    let stride = size.0 as usize * 4;
    for row in 0..h as usize {
        let y = y0 + row;
        if y >= size.1 as usize {
            break;
        }
        let from = &own[row * w as usize * 4..(row + 1) * w as usize * 4];
        let n = from.len().min(stride.saturating_sub(x0 * 4));
        pixels[y * stride + x0 * 4..y * stride + x0 * 4 + n].copy_from_slice(&from[..n]);
    }
    st.picker_pixels = own;
}

/// Whether the room shows over the game: one started for co-op, or one that others joined.
fn bar_shows(st: &mut WebState) -> bool {
    st.front
        .home
        .in_game()
        .room()
        .is_some_and(|room| room.state.listed || room.state.members.len() > 1)
}

/// Whether any pixel of two rows of the same length differs. Never inlined: by itself it is compiled to
/// vectors, and WebAssembly goes through bytes one at a time otherwise.
#[inline(never)]
fn differs(a: &[u8], b: &[u8]) -> bool {
    let word = |c: &[u8]| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .fold(0, |acc, (a, b)| acc | (word(a) ^ word(b)))
        != 0
}

/// Draws the room's UI at the window's size and the page's pixel ratio when it changed, and gives how many
/// rows of the window are not as they were; 0 when all are. They start at [`ef_bar_row`], with their pixels at
/// [`ef_bar_pixels`]. A window of another size starts empty. A room that does not show is drawn empty, once.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_draw(width: u32, height: u32, scale: f32) -> usize {
    with_state(|st| {
        let shows = bar_shows(st);
        st.bar.set_scale(scale);
        if st.bar.wants_art()
            && st
                .art_at
                .is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(400))
        {
            st.art_at = Some(forge_app::clock::Instant::now());
            if let Some(room) = st.front.home.in_game().room().cloned() {
                let art = st.front.home.room_art(&[room.state.game.id.clone()]);
                st.bar.set_art(art);
            }
        }
        sync_picker(st);
        let home_moves = st.front.home.picker_open()
            && !st.picker_gpu
            && (View::changed(&st.front.home)
                || View::next(&st.front.home)
                    .is_some_and(|at| at <= forge_app::clock::Instant::now()));
        let ((dw, dh), was) = st.bar_drawn;
        let resized = (dw, dh) != (width, height);
        if !resized && was == shows && (!shows || (!st.bar.changed() && !home_moves)) {
            return 0;
        }
        st.bar_drawn = ((width, height), shows);
        let (stride, rows) = (width as usize * 4, height as usize);
        std::mem::swap(&mut st.bar_now, &mut st.bar_before);
        if resized {
            for (pixels, first) in [&mut st.bar_now, &mut st.bar_before] {
                pixels.clear();
                pixels.resize(stride * rows, 0);
                *first = rows;
            }
        }
        // Most of the window is the game's: only what was drawn on is cleared, compared and given.
        let (mut pixels, first) = std::mem::take(&mut st.bar_now);
        pixels[first * stride..].fill(0);
        if shows && let Some(room) = st.front.home.in_game().room().cloned() {
            let theme = st.front.home.active_theme();
            {
                let mut canvas = Canvas::new(&mut pixels, (width, height));
                st.bar.draw(&mut canvas, &theme, &room);
            }
            if let Some(area) = st.bar.picker().filter(|_| !st.picker_gpu) {
                draw_picker(st, &mut pixels, (width, height), area);
            }
        }
        let empty = vec![0; stride];
        let first = pixels
            .chunks_exact(stride)
            .position(|row| differs(row, &empty))
            .unwrap_or(rows);
        st.bar_now = (pixels, first);
        let (now, before) = (&st.bar_now.0, &st.bar_before.0);
        let changed = |&row: &usize| {
            let at = row * stride..(row + 1) * stride;
            differs(&now[at.clone()], &before[at])
        };
        let mut span = first.min(st.bar_before.1)..rows;
        st.bar_rows = match span.find(changed) {
            Some(from) => from..(from..rows).rev().find(changed).unwrap_or(from) + 1,
            None => 0..0,
        };
        st.bar_rows.len()
    })
}

/// The window's first row that [`ef_bar_draw`] changed.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_row() -> usize {
    with_state(|st| st.bar_rows.start)
}

/// The pixels of the rows that [`ef_bar_draw`] changed, RGBA, until it is called again.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_pixels() -> *const u8 {
    with_state(|st| st.bar_now.0[st.bar_rows.start * st.bar_drawn.0.0 as usize * 4..].as_ptr())
}

/// The pointer at a point of the page, in its pixels: pressed (0), moved (1) or let go (2).
/// Whether the room's UI took it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_pointer(x: f32, y: f32, kind: u32) -> u32 {
    use forge_app::shell::Pointer;
    with_state(|st| {
        if !bar_shows(st) {
            return 0;
        }
        let Some(room) = st.front.home.in_game().room().cloned() else {
            return 0;
        };
        let what = match kind {
            0 => Pointer::Down,
            2 => Pointer::Up,
            _ => Pointer::Move,
        };
        if let Some(area) = st.bar.picker().filter(|r| r.contains((x, y))) {
            let local = (f64::from(x - area.x), f64::from(y - area.y));
            match what {
                Pointer::Move => {
                    let _ = View::hover(&mut st.front.home, Some(local));
                }
                Pointer::Down => {
                    let now = forge_app::clock::Instant::now();
                    let double = st.picker_click.is_some_and(|(when, was)| {
                        now.duration_since(when) < Duration::from_millis(400)
                            && (was.0 - x).hypot(was.1 - y) < 6.0
                    });
                    st.picker_click = Some((now, (x, y)));
                    let how = if double {
                        Point::DoubleClick
                    } else {
                        Point::Click
                    };
                    let _ = View::point(&mut st.front.home, local, how);
                }
                Pointer::Up => {}
            }
            return 1;
        }
        let (taken, does) = st.bar.pointer((x, y), what, &room);
        st.bar_does.extend(does);
        u32::from(taken)
    })
}

/// The wheel at a point of the page, by lines (down is positive): whether the room's UI took it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_wheel(x: f32, y: f32, lines: f32) -> u32 {
    with_state(|st| {
        if st.bar.in_picker((x, y)) {
            let _ = View::scroll(&mut st.front.home, f64::from(lines) * 48.0);
            return 1;
        }
        u32::from(bar_shows(st) && st.bar.wheel((x, y), lines))
    })
}

/// The page's pixels at its bottom that the room's bar takes from the game.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_inset() -> u32 {
    with_state(|st| if bar_shows(st) { st.bar.inset() } else { 0 })
}

/// When the room's UI changes by itself next, in milliseconds from now; 0 for never.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_next_ms() -> u32 {
    with_state(|st| {
        st.bar.next().map_or(0, |at| {
            at.saturating_duration_since(forge_app::clock::Instant::now())
                .as_millis()
                .clamp(1, 60_000) as u32
        })
    })
}

/// Returns `1` when a pending knock-approval repeat nag chime is due.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_take_nag() -> i32 {
    with_state(|st| i32::from(st.bar.take_nag()))
}

/// The stream's volume as the page has it, from 0 to 1, and whether its sound is off.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_volume(volume: f32, muted: u32) {
    with_state(|st| st.bar.set_volume(volume, muted != 0));
}

/// The local time's distance from UTC, in minutes, for the chat's times.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_utc_offset(minutes: i32) {
    with_state(|st| st.bar.set_utc_offset(minutes));
}

/// Asks the person for their name before they join in, with a suggestion.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_ask_name(ptr: *const u8, len: usize) {
    let suggested = read_str(ptr, len).to_owned();
    with_state(|st| st.bar.ask_name(&suggested));
}

/// What can be chosen on the room's UI, as JSON: `[{"name": ..., "rect": [x, y, w, h]}]`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_hits() -> usize {
    with_state(|st| {
        let hits: Vec<serde_json::Value> = (st.bar.targets().into_iter())
            .map(|(r, name)| serde_json::json!({ "name": name, "rect": [r.x, r.y, r.w, r.h] }))
            .collect();
        st.out_buf = serde_json::to_vec(&hits).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Gives a controller the room's UI, or the game back.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_toggle() {
    with_state(|st| {
        if bar_shows(st) {
            st.bar.toggle();
        }
    });
}

/// Whether the room's UI takes the keys and the buttons (1), and is being typed in (2).
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_state() -> u32 {
    with_state(|st| {
        if !bar_shows(st) {
            0
        } else if st.front.home.picker_open() {
            if View::typing(&st.front.home) { 2 } else { 1 }
        } else if st.bar.typing() {
            2
        } else {
            u32::from(st.bar.is_open())
        }
    })
}

/// Text typed into the room's UI (Enter as `\r`, Backspace as `\u{8}`, Escape as `\u{1b}`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_text(ptr: *const u8, len: usize) {
    let typed = read_str(ptr, len).to_owned();
    with_state(|st| {
        if st.front.home.picker_open() && View::typing(&st.front.home) {
            let _ = View::text(&mut st.front.home, &typed);
            return;
        }
        let does = st.bar.text(&typed);
        st.bar_does.extend(does);
    });
}

/// A button for the room's UI, by its code ([`Button`]'s place).
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_press(code: u32) {
    let Some(button) = btn_from_code(code) else {
        return;
    };
    with_state(|st| {
        if st.front.home.picker_open() && button != Button::Start {
            let _ = View::press(&mut st.front.home, button);
            return;
        }
        let Some(room) = st.front.home.in_game().room().cloned() else {
            return;
        };
        let does = st.bar.press(button, &room);
        st.bar_does.extend(does);
    });
}

/// What the room's UI asked since the last call, as JSON: `{"room": message}`, `{"copy": text}`,
/// `{"volume": v}`, `{"mute": bool}`, `{"mic": bool}`, `{"camera": bool}`, `{"mute_member": id,
/// "off": bool}`, `{"hide_member": id, "off": bool}`, `{"mic_device": id}`, `{"camera_device": id}`,
/// `"devices"`, `"reload"`, `"menu"` or `"fullscreen"`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_take() -> usize {
    use frontend::room_ui::UiDoes;
    with_state(|st| {
        if st.bar_does.is_empty() {
            return 0;
        }
        let does: Vec<serde_json::Value> = std::mem::take(&mut st.bar_does)
            .into_iter()
            .map(|does| match does {
                UiDoes::Room(ask) => serde_json::json!({ "room": ask }),
                UiDoes::Copy(text) => serde_json::json!({ "copy": text }),
                UiDoes::Volume(v) => serde_json::json!({ "volume": v }),
                UiDoes::Mute(off) => serde_json::json!({ "mute": off }),
                UiDoes::Mic(on) => serde_json::json!({ "mic": on }),
                UiDoes::Camera(on) => serde_json::json!({ "camera": on }),
                UiDoes::MuteMember(id, off) => serde_json::json!({ "mute_member": id, "off": off }),
                UiDoes::HideMember(id, off) => serde_json::json!({ "hide_member": id, "off": off }),
                UiDoes::Devices => serde_json::json!("devices"),
                UiDoes::MicDevice(id) => serde_json::json!({ "mic_device": id }),
                UiDoes::CameraDevice(id) => serde_json::json!({ "camera_device": id }),
                UiDoes::Reload => serde_json::json!("reload"),
                UiDoes::Fullscreen => serde_json::json!("fullscreen"),
                UiDoes::Menu => serde_json::json!("menu"),
            })
            .collect();
        st.out_buf = serde_json::to_vec(&does).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Whether someone's camera is shown by the page, under the bar, which leaves their tile open for it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_live(member: u32, on: u32) {
    with_state(|st| st.bar.set_live(member, on != 0));
}

/// Where the cameras of [`ef_bar_live`] show, as the bar was drawn last, in the page's pixels, as JSON:
/// `[{"member": id, "rect": [x, y, w, h], "shown": [x, y, w, h]}]`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_live_tiles() -> usize {
    with_state(|st| {
        let shows = bar_shows(st) && st.bar.inset() > 0;
        let tiles: Vec<serde_json::Value> = (st.bar.live_tiles().iter())
            .filter(|_| shows)
            .map(|t| {
                let [rect, shown] = [t.rect, t.shown].map(|r| [r.x, r.y, r.w, r.h]);
                serde_json::json!({ "member": t.member, "rect": rect, "shown": shown })
            })
            .collect();
        st.out_buf = serde_json::to_vec(&tiles).unwrap_or_default();
        st.out_buf.len()
    })
}

/// The microphones and cameras to choose from, as JSON: `{"mics": [{"id": ..., "name": ...}],
/// "mic": id, "cams": [...], "cam": id}`, with the chosen ones' ids (empty: the system's choice).
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_devices(ptr: *const u8, len: usize) {
    let Ok(said) = serde_json::from_str::<serde_json::Value>(read_str(ptr, len)) else {
        return;
    };
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    let list = |key: &str| {
        (said[key].as_array().into_iter().flatten())
            .map(|d| frontend::room_ui::Device {
                id: text(&d["id"]),
                name: text(&d["name"]),
            })
            .collect()
    };
    with_state(|st| {
        st.bar.set_devices(
            list("mics"),
            &text(&said["mic"]),
            list("cams"),
            &text(&said["cam"]),
        )
    });
}

/// Sets whether a room member is currently speaking (`speaking != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_speaking(member: u32, speaking: i32) {
    with_state(|st| {
        st.bar.set_speaking(member, speaking != 0);
    });
}

/// Syncs the local member tile's camera and mic toggle highlights with actual device state.
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_set_local_media(camera: i32, mic: i32) {
    with_state(|st| {
        st.bar.set_local_media(camera != 0, mic != 0);
    });
}

/// Says a few words on the room's UI (the clipboard's answer: "Link copied").
#[unsafe(no_mangle)]
pub extern "C" fn ef_bar_say(ptr: *const u8, len: usize) {
    let words = read_str(ptr, len).to_owned();
    with_state(|st| st.bar.say(words));
}

/// The room is left: the menu has none.
#[unsafe(no_mangle)]
pub extern "C" fn ef_room_left() {
    with_state(|st| {
        st.front.home.in_game().set_room(None);
        st.front.home.set_room_theme(None);
        st.front.home.close_picker();
        st.bar.close_games();
    });
}

/// This person's theme as a room's guests see it ([`frontend::home::Home::theme_lines`]), for a
/// host to send its room: its length in the out buffer.
#[unsafe(no_mangle)]
pub extern "C" fn ef_theme_lines() -> usize {
    with_state(|st| {
        st.out_buf = st.front.home.theme_lines().into_bytes();
        st.out_buf.len()
    })
}

/// What the stream runs at, in words, as the session reported it: shown under Stream scaling.
#[unsafe(no_mangle)]
pub extern "C" fn ef_stream_note(ptr: *const u8, len: usize) {
    let note = read_str(ptr, len).to_owned();
    with_state(|st| st.front.home.in_game().set_stream_note(&note));
}

/// Closes it: the game goes on.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_close() {
    with_state(|st| {
        st.cancel_touch();
        if let Some(running) = st.game.as_mut() {
            running.clear_touch();
        }
        st.menu_open = false;
    });
}

/// The states that the server has in the slots: those whose pictures are still to come.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_slots(ptr: *const u8, len: usize) -> usize {
    let Ok(kept) = serde_json::from_str(read_str(ptr, len)) else {
        return 0;
    };
    with_state(|st| {
        let Some(running) = st.game.as_mut() else {
            return 0;
        };
        st.out_buf = serde_json::to_vec(&running.slots_are(kept)).unwrap_or_default();
        st.menu(|menu, game| menu.slots_changed(game));
        st.out_buf.len()
    })
}

/// The picture of such a state, by the server's number of it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_slot_picture(
    id: f64,
    ptr: *const u8,
    len: usize,
    width: u32,
    height: u32,
) {
    let rgba = read_bytes(ptr, len).to_vec();
    if rgba.len() != width as usize * height as usize * 4 {
        return;
    }
    with_state(|st| {
        if let Some(running) = st.game.as_mut() {
            running.slot_picture_is(id as i64, (width, height), rgba);
        }
        st.menu(|menu, game| menu.slots_changed(game));
    });
}

/// Says something in the menu.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_told(ptr: *const u8, len: usize) {
    let what = read_str(ptr, len).to_owned();
    with_state(|st| st.menu(|menu, _| menu.told(what)));
}

/// The disc at this place of the game's is in the drive, still or again.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_disc_is(disc: u32) {
    with_state(|st| {
        st.disc = disc as usize;
        st.front.home.in_game().disc_is_still(disc as usize);
    });
}

/// What the menu did since the last time, as a list of actions.
#[unsafe(no_mangle)]
pub extern "C" fn ef_menu_take_actions() -> usize {
    with_state(|st| {
        let actions = st
            .game
            .as_mut()
            .map(|game| std::mem::take(&mut game.actions));
        let Some(actions) = actions.filter(|actions| !actions.is_empty()) else {
            return 0;
        };
        st.out_buf = serde_json::to_vec(&actions).unwrap_or_default();
        st.out_buf.len()
    })
}

/// These are the small files that the server keeps for this person, by their names.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_files(ptr: *const u8, len: usize) {
    if let Ok(files) = serde_json::from_str(read_str(ptr, len)) {
        forge_app::texts::host_has(files);
    }
}

/// Those that changed, with nothing for one that is gone.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_files() -> usize {
    let changed = forge_app::texts::host_keeps();
    if changed.is_empty() {
        return 0;
    }
    with_state(|st| {
        st.out_buf = serde_json::to_vec(&changed).unwrap_or_default();
        st.out_buf.len()
    })
}

/// How long before its time a frame of an animation is drawn: the browser says when it draws, and
/// one that comes a little early is not to be missed.
const EARLY: Duration = Duration::from_millis(12);

/// Whether what is on the screen (the loading screen, the menu over a game, or `Front`) is another now.
#[unsafe(no_mangle)]
pub extern "C" fn ef_changed() -> u32 {
    with_state(|st| {
        if st.loading.is_some() {
            u32::from(st.loading_changed)
        } else if st.menu_open {
            st.menu_hears(|menu, game| menu.turn(game));
            u32::from(
                st.menu(|menu, _| menu.tick() | menu.changed())
                    .unwrap_or_default(),
            )
        } else {
            let due = st
                .front
                .next()
                .is_some_and(|at| at <= Instant::now() + EARLY);
            if st.woken.swap(false, Ordering::Relaxed) || due {
                let _ = st.front.woken();
            }
            u32::from(st.front.changed())
        }
    })
}

/// Whether the page has a GPU to draw on. With one, the interface is animated and comes as a list of
/// what to draw ([`ef_frame`]); without, as pixels ([`ef_draw`]). Each call is a new GPU, which has
/// no textures yet.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_gpu(on: u32) {
    with_state(|st| {
        st.epoch += 1;
        st.loading_changed = true;
        st.front.set_gpu_accelerated(on != 0);
        st.front.mark_changed();
        st.rgba = Vec::new();
    });
}

/// Whether this name of a renderer is one that only pretends to be a GPU, as the app sees it.
#[unsafe(no_mangle)]
pub extern "C" fn ef_is_software(ptr: *const u8, len: usize) -> u32 {
    u32::from(forge_app::ui_gpu::is_software_renderer(read_str(ptr, len)))
}

/// The app's shaders for the interface: the vertex one (0) and the fragment one (1).
#[unsafe(no_mangle)]
pub extern "C" fn ef_ui_shader(which: u32) -> usize {
    with_state(|st| {
        st.out_buf = forge_app::ui_gpu::shaders()[usize::from(which != 0)]
            .clone()
            .into_bytes();
        st.out_buf.len()
    })
}

/// What is on the screen now, as a list for the page's GPU ([`UiBatches::for_page`]). Every list has
/// to be drawn: what it uploads does not come again.
#[unsafe(no_mangle)]
pub extern "C" fn ef_frame() -> *const i32 {
    with_state(|st| {
        let mut frame = std::mem::take(&mut st.frame);
        frame.begin(st.size, st.epoch);
        if let Some(loading) = &st.loading {
            let theme = st.front.home.active_theme();
            let mut canvas = Canvas::recording(&mut frame);
            overlay::draw_loading(&mut canvas, st.size, &mut st.ui_text, &theme, loading);
            st.loading_changed = false;
        } else if st.menu_open {
            // The game is seen through it, on the canvas under this one.
            frame.clear = [0; 4];
            st.menu(|menu, game| menu.draw_gpu(&mut frame, game));
        } else {
            st.front.draw_gpu(&mut frame);
        }
        st.frame = frame;
        st.batches.for_page(&st.frame).as_ptr()
    })
}

/// What the page asks its `VideoDecoder` about, as JSON in the out buffer:
/// `[[encoder, codec, full_color_codec_or_null], ...]` ([`forge_stream::caps::PROBES`]).
#[unsafe(no_mangle)]
pub extern "C" fn ef_stream_probes() -> usize {
    with_state(|st| {
        st.out_buf = serde_json::to_vec(&forge_stream::caps::PROBES).unwrap_or_default();
        st.out_buf.len()
    })
}

/// What the page's `VideoDecoder` answered to the probes, as JSON `{"codecs": [true|false|null; 4],
/// "full_color": [...]}` in their order: the stream's settings are held to it from now on.
#[unsafe(no_mangle)]
pub extern "C" fn ef_stream_decodes(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct Answers {
        codecs: [Option<bool>; 4],
        full_color: [Option<bool>; 4],
    }
    let Ok(answers) = serde_json::from_str::<Answers>(read_str(ptr, len)) else {
        return;
    };
    frontend::core_settings::set_stream_decodes(forge_stream::caps::Decodes::from_answers(
        answers.codecs,
        answers.full_color,
    ));
    with_state(|st| st.front.mark_changed());
}

/// Records whether both server and browser passed the WebTransport (UDP) smoke test (`1` = available).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_stream_webtransport(on: u32) {
    frontend::core_settings::set_stream_webtransport_available(on != 0);
    with_state(|st| st.front.mark_changed());
}

/// Whether the games menu's library is drawn on a GPU canvas of its own (1), from now on; each call
/// with 1 is a new GPU, which has no textures yet.
#[unsafe(no_mangle)]
pub extern "C" fn ef_picker_gpu(on: u32) {
    with_state(|st| {
        st.picker_gpu = on != 0;
        st.picker_epoch += 1;
        st.bar_drawn = ((0, 0), false);
    });
}

/// Where the games menu has the library, as JSON `[x, y, width, height]` in the page's pixels, in
/// the out buffer; 0 while it is closed.
#[unsafe(no_mangle)]
pub extern "C" fn ef_picker_rect() -> usize {
    with_state(|st| {
        let Some(r) = st.bar.picker().filter(|_| st.front.home.picker_open()) else {
            return 0;
        };
        st.out_buf = serde_json::to_vec(&[r.x, r.y, r.w, r.h]).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Whether the library in the games menu has to be drawn again.
#[unsafe(no_mangle)]
pub extern "C" fn ef_picker_changed() -> u32 {
    with_state(|st| {
        let home = &st.front.home;
        u32::from(
            home.picker_open()
                && (View::changed(home)
                    || View::next(home).is_some_and(|at| at <= forge_app::clock::Instant::now())),
        )
    })
}

/// The games menu's library as a list of what to draw on its GPU canvas, of `width` by `height`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_picker_frame(width: u32, height: u32) -> *const i32 {
    with_state(|st| {
        let mut frame = std::mem::take(&mut st.picker_frame);
        frame.begin((width, height), st.picker_epoch);
        let _ = View::draw_gpu(&mut st.front.home, &mut frame);
        st.picker_frame = frame;
        st.picker_batches.for_page(&st.picker_frame).as_ptr()
    })
}

/// The page drew the games menu's list: its pixels are on the GPU.
#[unsafe(no_mangle)]
pub extern "C" fn ef_picker_drawn() {
    with_state(|st| st.picker_frame.uploads = Vec::new());
}

/// The page drew the list: its pixels are on the GPU, and are not kept here too.
#[unsafe(no_mangle)]
pub extern "C" fn ef_frame_drawn() {
    with_state(|st| st.frame.uploads = Vec::new());
}

/// What is on the screen now, as pixels, drawn by the CPU.
#[unsafe(no_mangle)]
pub extern "C" fn ef_draw() -> *const u8 {
    with_state(|st| {
        st.rgba
            .resize(st.size.0 as usize * st.size.1 as usize * 4, 0);
        if let Some(loading) = &st.loading {
            let theme = st.front.home.active_theme();
            let mut canvas = Canvas::new(&mut st.rgba, st.size);
            overlay::draw_loading(&mut canvas, st.size, &mut st.ui_text, &theme, loading);
            st.loading_changed = false;
        } else if st.menu_open {
            // The game is seen through it, on the canvas under this one.
            let (mut rgba, size) = (std::mem::take(&mut st.rgba), st.size);
            rgba.fill(0);
            st.menu(|menu, game| menu.draw(&mut rgba, size, game));
            st.rgba = rgba;
        } else {
            st.front.draw(&mut st.rgba, st.size);
        }
        st.rgba.as_ptr()
    })
}

/// Byte length of the latest rendered RGBA framebuffer.
#[unsafe(no_mangle)]
pub extern "C" fn ef_draw_len() -> usize {
    with_state(|st| st.rgba.len())
}

/// What the gamepads hold (a bit for each button, `0..14`): a press, and again while a direction or
/// a trigger is held, as in the app. `1` when something was pressed.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pad_held(codes: u32) -> u32 {
    let held = (0..14)
        .filter(|code| codes & (1 << code) != 0)
        .filter_map(btn_from_code)
        .fold(0, |held, button| held | button.bit());
    let pressed = with_state(|st| {
        let pressed = st.held.update(held, Instant::now());
        if held != 0 {
            st.front.input_source(InputSource::Gamepad);
            st.menu(|menu, _| menu.input_source(InputSource::Gamepad));
        }
        let locked = (st.menu(|menu, _| menu.capturing_input() || menu.lock_gamepad_nav()))
            .unwrap_or_else(|| st.front.capturing_input() || st.front.lock_gamepad_nav());
        if locked { Vec::new() } else { pressed }
    });
    for button in &pressed {
        if let Some(code) = (0..14).find(|&code| btn_from_code(code) == Some(*button)) {
            ef_press(code);
        }
    }
    u32::from(!pressed.is_empty())
}

/// What is held now ended a game: it is no press here.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pad_rest() {
    with_state(|st| st.held.rest(Instant::now()));
}

/// Delivers a standard gamepad/keyboard navigation button press (`0..14`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_press(code: u32) {
    let Some(btn) = btn_from_code(code) else {
        return;
    };
    with_state(|st| {
        if st.menu_hears(|menu, game| menu.press(btn, game)) {
            return;
        }
        if st.loading.is_some() {
            // Nothing under it hears of a press.
            if btn == Button::East {
                st.cancel_loading();
            }
        } else {
            let _ = st.front.press(btn);
        }
    });
}

/// Delivers a pointer click/tap (`how`: 0=Click, 1=Double, 2=Right, 3=Touch).
#[unsafe(no_mangle)]
pub extern "C" fn ef_point(x: f64, y: f64, how: u32) {
    let p = match how {
        1 => Point::DoubleClick,
        2 => Point::RightClick,
        3 => Point::Touch,
        _ => Point::Click,
    };
    with_state(|st| {
        st.front.input_source(InputSource::MouseKeyboard);
        st.menu(|menu, _| menu.input_source(InputSource::MouseKeyboard));
        if st.menu_hears(|menu, game| menu.point((x, y), p, game)) {
            return;
        }
        if st.loading.is_some() {
            if overlay::loading_cancel(st.size).contains((x as f32, y as f32)) {
                st.cancel_loading();
            }
        } else {
            let _ = st.front.point((x, y), p);
        }
    });
}

/// Delivers direct pointer drag events (`phase`: 0=Start, 1=Move, 2=End).
#[unsafe(no_mangle)]
pub extern "C" fn ef_drag(phase: u32, x: f64, y: f64) -> u32 {
    let p = match phase {
        0 => DragPhase::Start,
        1 => DragPhase::Move,
        _ => DragPhase::End,
    };
    with_state(|st| {
        let in_menu = st.menu(|menu, game| menu.drag(p, (x, y), game));
        u32::from(in_menu.unwrap_or_else(|| st.front.drag(p, (x, y))))
    })
}

/// Delivers vertical scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll(by: f64) {
    with_state(|st| {
        if !st.menu_hears(|menu, game| menu.scroll(by, game)) {
            let _ = st.front.scroll(by);
        }
    });
}

/// Delivers horizontal scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_x(ox: f64, oy: f64, by: f64) {
    with_state(|st| {
        if !st.menu_hears(|menu, game| menu.scroll_x((ox, oy), by, game)) {
            let _ = st.front.scroll_x((ox, oy), by);
        }
    });
}

/// Delivers a touch gesture event (`phase`: 0=Start, 1=Move, 2=End, 3=Cancel), matching the
/// native Android and desktop touch state machine: direct 1:1 drags (sliders, touch editor) take
/// precedence, otherwise drags beyond DPI-scaled slop lock onto vertical or horizontal scroll with
/// kinetic fling on release, and short touches become `Point::Touch` taps on finger-up.
/// Returns `1` when the event updated view state and warrants a redraw.
#[unsafe(no_mangle)]
pub extern "C" fn ef_touch(phase: u32, id: i32, x: f64, y: f64) -> u32 {
    with_state(|st| {
        let at = (x, y);
        match phase {
            0 => {
                if st.touch_id.is_some() {
                    return 0;
                }
                st.touch_id = Some(id);
                st.front.input_source(InputSource::MouseKeyboard);
                st.menu(|menu, _| menu.input_source(InputSource::MouseKeyboard));
                if st.loading.is_some() {
                    st.touch_gesture.down(at);
                    return 0;
                }
                let started_drag = st
                    .menu(|menu, game| menu.drag(DragPhase::Start, at, game))
                    .unwrap_or_else(|| st.front.drag(DragPhase::Start, at));
                if started_drag {
                    st.touch_dragging = true;
                    1
                } else {
                    st.touch_gesture.down(at);
                    1
                }
            }
            1 => {
                if st.touch_id != Some(id) {
                    return 0;
                }
                if st.loading.is_some() {
                    let _ = st.touch_gesture.moved(at);
                    return 0;
                }
                if st.touch_dragging {
                    if st
                        .menu(|menu, game| menu.drag(DragPhase::Move, at, game))
                        .is_none()
                    {
                        let _ = st.front.drag(DragPhase::Move, at);
                    }
                    return 1;
                }
                match st.touch_gesture.moved(at) {
                    Touched::Scroll(by) => {
                        if !st.menu_hears(|menu, game| menu.scroll(by, game)) {
                            let _ = st.front.scroll(by);
                        }
                        1
                    }
                    Touched::ScrollX(down, by) => {
                        if !st.menu_hears(|menu, game| menu.scroll_x(down, by, game)) {
                            let _ = st.front.scroll_x(down, by);
                        }
                        1
                    }
                    _ => 0,
                }
            }
            2 => {
                if st.touch_id != Some(id) {
                    return 0;
                }
                st.touch_id = None;
                if st.touch_dragging {
                    st.touch_dragging = false;
                    if st
                        .menu(|menu, game| menu.drag(DragPhase::End, at, game))
                        .is_none()
                    {
                        let _ = st.front.drag(DragPhase::End, at);
                    }
                    return 1;
                }
                match st.touch_gesture.up(at) {
                    Touched::Tap(pt) => {
                        if !st.menu_hears(|menu, game| menu.point(pt, Point::Touch, game)) {
                            if st.loading.is_some() {
                                if overlay::loading_cancel(st.size)
                                    .contains((pt.0 as f32, pt.1 as f32))
                                {
                                    st.cancel_loading();
                                }
                            } else {
                                let _ = st.front.point(pt, Point::Touch);
                            }
                        }
                        1
                    }
                    Touched::ScrollEnd => {
                        if st.loading.is_none() && st.menu(|menu, _| menu.scroll_end()).is_none() {
                            st.front.scroll_end();
                        }
                        1
                    }
                    _ => 0,
                }
            }
            _ => {
                if st.touch_id != Some(id) {
                    return 0;
                }
                st.touch_id = None;
                if st.touch_dragging {
                    st.touch_dragging = false;
                    if st
                        .menu(|menu, game| menu.drag(DragPhase::End, at, game))
                        .is_none()
                    {
                        let _ = st.front.drag(DragPhase::End, at);
                    }
                    1
                } else if st.touch_gesture.cancel() {
                    if st.loading.is_none() && st.menu(|menu, _| menu.scroll_end()).is_none() {
                        st.front.scroll_end();
                    }
                    1
                } else {
                    0
                }
            }
        }
    })
}

/// Notifies the view that a touch drag ended.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_end() {
    with_state(|st| {
        if st.menu(|menu, _| menu.scroll_end()).is_none() {
            st.front.scroll_end();
        }
    });
}

/// Returns `1` when Settings -> Controllers is actively capturing a key or gamepad button.
#[unsafe(no_mangle)]
pub extern "C" fn ef_capturing() -> u32 {
    with_state(|st| {
        let in_menu = st.menu(|menu, _| menu.capturing_input());
        u32::from(in_menu.unwrap_or_else(|| st.front.capturing_input()))
    })
}

/// Delivers a captured keyboard key name (e.g. `"F5"`, `"KeyP"`) during interactive rebinding.
#[unsafe(no_mangle)]
pub extern "C" fn ef_captured_key(ptr: *const u8, len: usize) {
    let key = read_str(ptr, len);
    with_state(|st| {
        if !st.menu_hears(|menu, game| menu.captured_key(key, game)) {
            let _ = st.front.captured_key(key);
        }
    });
}

/// Delivers a captured gamepad token name (e.g. `"north"`, `"r1"`, `"l3"`) during rebinding.
#[unsafe(no_mangle)]
pub extern "C" fn ef_captured_pad(ptr: *const u8, len: usize) {
    let pad = read_str(ptr, len);
    with_state(|st| {
        if !st.menu_hears(|menu, game| menu.captured_pad(pad, game)) {
            let _ = st.front.captured_pad(pad);
        }
    });
}

/// Returns `1` when the view is actively capturing text input.
#[unsafe(no_mangle)]
pub extern "C" fn ef_typing() -> u32 {
    with_state(|st| {
        if st.menu_open {
            0
        } else {
            u32::from(st.front.typing())
        }
    })
}

/// Whether the player wants the whole screen (2), or no longer (1), since the last time (0).
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_fullscreen() -> u32 {
    with_state(|st| st.front.fullscreen().map_or(0, |on| 1 + u32::from(on)))
}

/// The browser has the page on the whole screen, or no longer.
#[unsafe(no_mangle)]
pub extern "C" fn ef_fullscreen_changed(on: u32) {
    let on = on != 0;
    with_state(|st| {
        st.browser_fullscreen = on;
        st.front.fullscreen_changed(on);
        st.bar.set_fullscreen(on);
        if let Some(running) = st.game.as_mut()
            && running.sync_fullscreen(on)
        {
            st.front.mark_changed();
        }
    });
}

/// Delivers typed text while searching or editing fields in Settings.
#[unsafe(no_mangle)]
pub extern "C" fn ef_text(ptr: *const u8, len: usize) {
    let text = read_str(ptr, len);
    with_state(|st| {
        if !st.menu_open {
            let _ = st.front.text(text);
        }
    });
}

/// Opens search (`/` or Ctrl+F).
#[unsafe(no_mangle)]
pub extern "C" fn ef_find() {
    with_state(|st| {
        if !st.menu_open {
            let _ = st.front.find();
        }
    });
}

/// Informs the Home UI whether the connected server supports game streaming (enables the
/// `Stream` and `Co-op` launch buttons across all shells).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_server_streaming(enabled: u32) {
    with_state(|st| {
        let on = enabled != 0;
        if st.front.home.server_streaming != on {
            st.front.home.server_streaming = on;
            st.front.mark_changed();
        }
    });
}

/// Sets the exact native emulator IDs the connected server can stream (JSON array of strings).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_server_stream_cores(ptr: *const u8, len: usize) {
    let Ok(list) = serde_json::from_str::<Vec<String>>(read_str(ptr, len)) else {
        return;
    };
    let next: std::collections::HashSet<String> = list.into_iter().collect();
    with_state(|st| {
        if st.front.home.server_stream_cores != next {
            st.front.home.server_stream_cores = next;
            st.front.mark_changed();
        }
    });
}

/// Cycles the persisted MangoHud stats overlay (`Off` -> `Compact` -> `Detailed` -> `Off`) for
/// the active streamed game and returns the new mode string via `ef_out_ptr`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_cycle_stream_stats() -> usize {
    with_state(|st| {
        let Some(game) = st.game.as_ref() else {
            return 0;
        };
        let next = st.front.home.in_game().cycle_stream_stats(game);
        st.out_buf = next.into_bytes();
        st.out_buf.len()
    })
}

#[derive(Serialize)]
struct LaunchPayload {
    game_id: String,
    system: String,
    emulator_id: String,
    title: String,
    mode: String,
    stream_settings: std::collections::BTreeMap<String, String>,
    /// Its discs, if it has more than one.
    discs: Vec<LaunchDisc>,
}

#[derive(Serialize)]
struct LaunchDisc {
    game_id: String,
    name: String,
}

/// Checks if the user pressed Play/Stream on a game.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_launch() -> usize {
    with_state(|st| {
        let Some((sys_idx, emulator_id, path, title, mode)) = st.front.home.take_pending_launch()
        else {
            return 0;
        };
        let game_id = remote::id_of(Path::new(&path))
            .unwrap_or_default()
            .to_owned();
        let system = frontend::SYSTEMS
            .get(sys_idx)
            .map_or("", |s| s.folder)
            .to_owned();
        let discs = (st.front.home.discs_of(Path::new(&path)).into_iter())
            .filter_map(|(name, at)| {
                Some(LaunchDisc {
                    game_id: remote::id_of(&at)?.to_owned(),
                    name,
                })
            })
            .collect();
        let profile_key = st
            .front
            .home
            .in_game()
            .active_profile_key()
            .unwrap_or_else(|| frontend::report::slugify_title(&title));
        let store = frontend::core_settings::CoreProfileStore::load(Path::new(KEPT), &emulator_id);
        let profile = store.resolve_for_game(&profile_key);
        let stream_settings =
            frontend::core_settings::resolve_stream_settings(&emulator_id, &profile);
        let payload = LaunchPayload {
            game_id,
            system,
            emulator_id,
            title,
            mode: mode.as_str().to_owned(),
            stream_settings,
            discs,
        };
        st.out_buf = serde_json::to_vec(&payload).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Pointer to the UTF-8 JSON buffer produced by `ef_take_*`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_out_ptr() -> *const u8 {
    with_state(|st| st.out_buf.as_ptr())
}

/// Returns control to `Front` after a browser game session exits.
#[unsafe(no_mangle)]
pub extern "C" fn ef_back_from_game(err_ptr: *const u8, err_len: usize) {
    let err = read_str(err_ptr, err_len);
    with_state(|st| {
        st.cancel_touch();
        st.loading = None;
        st.menu_open = false;
        st.game = None;
        let ended = if err.is_empty() {
            Ended::Quit
        } else {
            Ended::Failed(err.to_owned())
        };
        st.front.ended(ended);
        st.front.mark_changed();
    });
}

/// A picture that the page unpacked: four bytes for each dot.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_image_rgba(
    key_ptr: *const u8,
    key_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    width: u32,
    height: u32,
) {
    let file = read_str(key_ptr, key_len).to_owned();
    let rgba = read_bytes(data_ptr, data_len).to_vec();
    with_state(|st| st.remote.teller.pixels(file, rgba, (width, height)));
}

/// A picture that was asked for does not come, as it is not on the screen any more.
#[unsafe(no_mangle)]
pub extern "C" fn ef_image_not_now(key_ptr: *const u8, key_len: usize) {
    let file = read_str(key_ptr, key_len).to_owned();
    with_state(|st| st.remote.teller.not_now(file));
}

/// The files of pictures that are to be shown, as a JSON list, or nothing.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_wanted_images() -> usize {
    with_state(|st| {
        let files = st.remote.pictures.take();
        if files.is_empty() {
            return 0;
        }
        st.out_buf = serde_json::to_vec(&files).unwrap_or_default();
        st.out_buf.len()
    })
}

/// A picture that was asked for: the bytes of its file, or none.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_image(
    key_ptr: *const u8,
    key_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) {
    let file = read_str(key_ptr, key_len).to_owned();
    let bytes = read_bytes(data_ptr, data_len);
    with_state(|st| {
        st.remote
            .teller
            .picture(file, (!bytes.is_empty()).then_some(bytes))
    });
}
