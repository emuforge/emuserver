//! Zero-bindgen `wasm32-unknown-unknown` host bridge for the complete emuforge `Front` view,
//! the native-styled `LoadingView`, and the full in-canvas `PauseMenu` (live core settings,
//! versioned server save states, battery RAM, reset, screenshot, fast-forward, quit).

mod overlay;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;

use forge_app::hotkeys::{HotkeyAction, HotkeyTracker, Hotkeys};
use forge_app::shell::{Button, DisplayMetrics, DragPhase, Ended, PadSnapshot, Point, View};
use frontend::draw::{Image, Text};
use frontend::front::Front;
use frontend::home::{Home, Layout};
use frontend::identify::Identity;
use frontend::library::{Entry, Library};
use frontend::meta::record::{Credit, Sourced};
use frontend::meta::{Facts, Meta};
use frontend::settings::Settings;
use frontend::setup::{ServerInfo, ServerKeyInfo, ServerProfileSummary};
use frontend::theme::{ThemeMode, UiStyle};
use overlay::{CoreSetting, LoadingState, PauseMenu, StateItem};
use serde::{Deserialize, Serialize};

struct WebState {
    front: Front,
    loading: Option<LoadingState>,
    pause: PauseMenu,
    hotkeys: Hotkeys,
    hotkey_tracker: HotkeyTracker,
    ui_text: Text,
    size: (u32, u32),
    scale: f32,
    touch: bool,
    rgba: Vec<u8>,
    out_buf: Vec<u8>,
    game_map: HashMap<String, String>,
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

fn decode_image(bytes: &[u8]) -> Option<Image> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Image::png(bytes);
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        let mut decoder = zune_jpeg::JpegDecoder::new(bytes);
        let pixels = decoder.decode().ok()?;
        let info = decoder.info()?;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        let expected = (w as usize).checked_mul(h as usize)?;
        let rgba = if pixels.len() == expected * 3 {
            let mut out = Vec::with_capacity(expected * 4);
            for px in pixels.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        } else if pixels.len() == expected * 4 {
            pixels
        } else if pixels.len() == expected {
            let mut out = Vec::with_capacity(expected * 4);
            for &g in &pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        } else {
            return None;
        };
        return Some(Image::new(rgba, (w, h)));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
        let (w, h) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let buf_len = decoder.output_buffer_size()?;
        let mut buf = vec![0u8; buf_len];
        decoder.read_image(&mut buf).ok()?;
        let rgba = if has_alpha {
            buf
        } else {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in buf.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        };
        return Some(Image::new(rgba, (w, h)));
    }
    None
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

/// Initializes the full emuforge `Front` view in `emuserver` mode.
#[unsafe(no_mangle)]
pub extern "C" fn ef_init(width: u32, height: u32, scale: f32, touch: u32) {
    let lib = Library::from_entries(Vec::new());
    let empty = vec![
        "No games found on emuserver yet.".into(),
        "Open Settings -> Server to add read-only ROM folders or rescan.".into(),
    ];
    let is_touch = touch != 0;
    let home = Home::new(lib, empty, is_touch, None).with_meta(Meta::in_memory());
    let mut settings = Settings::default();
    if is_touch {
        settings.view = Layout::Tiles;
    }
    let mut front = Front::new(home, settings, PathBuf::new(), false);
    front.server_mode = true;
    front.set_gpu_accelerated(false);
    front.display_metrics(DisplayMetrics {
        scale: scale.max(1.0),
        insets: [0.0; 4],
        touch: is_touch,
        dark_mode: Some(true),
    });
    let size = (width.max(320), height.max(240));
    let rgba = vec![0u8; size.0 as usize * size.1 as usize * 4];
    let hotkeys = Hotkeys::default();
    let mut pause = PauseMenu::default();
    pause.shortcuts_footer = format_shortcut_footer(&hotkeys);
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(WebState {
            front,
            loading: None,
            pause,
            hotkeys,
            hotkey_tracker: HotkeyTracker::default(),
            ui_text: Text::new(),
            size,
            scale: scale.max(1.0),
            touch: is_touch,
            rgba,
            out_buf: Vec::new(),
            game_map: HashMap::new(),
        });
    });
}

/// Updates viewport dimensions, scale factor, and touch mode.
#[unsafe(no_mangle)]
pub extern "C" fn ef_resize(width: u32, height: u32, scale: f32, touch: u32) {
    with_state(|st| {
        st.size = (width.max(320), height.max(240));
        st.scale = scale.max(1.0);
        st.touch = touch != 0;
        let needed = st.size.0 as usize * st.size.1 as usize * 4;
        if st.rgba.len() != needed {
            st.rgba.resize(needed, 0);
        }
        let dark = st.front.home.theme_spec().mode != Some(ThemeMode::Light);
        st.front.display_metrics(DisplayMetrics {
            scale: st.scale,
            insets: [0.0; 4],
            touch: st.touch,
            dark_mode: Some(dark),
        });
        st.front.mark_changed();
        if st.pause.open {
            st.pause.dirty = true;
        }
    });
}

#[derive(Deserialize)]
struct ApiProfileJson {
    id: String,
    name: String,
    #[serde(default)]
    is_admin: bool,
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
    scrape_status: Option<String>,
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
        st.front.set_server_info(ServerInfo {
            version: raw.version,
            public_url: raw.public_url,
            current_profile: raw.current_profile,
            current_profile_name: raw.current_profile_name,
            is_admin: raw.is_admin,
            games: raw.games,
            cores: raw.cores,
            folders: raw.folders,
            profiles: raw
                .profiles
                .into_iter()
                .map(|p| ServerProfileSummary {
                    id: p.id,
                    name: p.name,
                    is_admin: p.is_admin,
                })
                .collect(),
            keys: raw
                .keys
                .into_iter()
                .map(|k| ServerKeyInfo {
                    id: k.id,
                    name: k.name,
                    prefix: k.prefix,
                    profile: k.profile,
                    client: k.client,
                    created_at: k.created_at,
                    last_used: k.last_used,
                    expires_at: k.expires_at,
                    state: if k.state.is_empty() { "active".into() } else { k.state },
                })
                .collect(),
            last_created_key: raw.last_created_key,
            last_created_qr: raw.last_created_qr,
            last_created_browser_url: raw.last_created_browser_url,
            last_created_key_name: raw.last_created_key_name,
            last_created_key_profile: raw.last_created_key_profile,
            scrape_status: raw.scrape_status,
            has_igdb: raw.has_igdb,
            has_sgdb: raw.has_sgdb,
            cache_entries: raw.cache_entries,
            cache_bytes: raw.cache_bytes,
            cache_cores_bytes: raw.cache_cores_bytes,
            cache_roms_bytes: raw.cache_roms_bytes,
            cache_art_bytes: raw.cache_art_bytes,
        });
    });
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
        st.front.home.set_layout(parsed.view);
        st.front.home.set_theme_spec(parsed.theme.clone());
        st.front.home.set_provider(parsed.provider);
        st.front.home.set_arcade(parsed.arcade_provider, parsed.arcade_art);
        st.front.home.set_regions(parsed.regions.clone());
        st.front.home.set_favorites(parsed.favorites.clone());
        st.front.home.search_limit_to_tab = parsed.search_limit_to_tab;
        st.front.home.mobile_mode = parsed.mobile_mode;
        st.front.home.ports = parsed.port_tunings();
        st.front.mark_changed();
    });
}

fn format_shortcut_footer(hk: &Hotkeys) -> String {
    frontend::controllers::live_shortcut_summary(hk)
        .into_iter()
        .map(|(lbl, combo)| format!("{lbl}: {combo}"))
        .collect::<Vec<_>>()
        .join("   |   ")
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
        st.hotkeys = parsed.clone();
        st.pause.shortcuts_footer = format_shortcut_footer(&parsed);
        st.front.set_hotkeys_text(raw);
        st.pause.dirty = true;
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
        st.pause.shortcuts_footer = format_shortcut_footer(&parsed);
        st.pause.dirty = true;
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
        let poll = st.hotkey_tracker.poll_masks(&st.hotkeys, masks, forge_app::clock::Instant::now());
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
        let action: Option<&'static str> = if alt != 0 && (code == "Enter" || code == "NumpadEnter") {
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

/// Applies the result of a remote IGDB or SteamGridDB credential test into Settings -> Metadata.
#[unsafe(no_mangle)]
pub extern "C" fn ef_apply_meta_test(
    provider_ptr: *const u8,
    provider_len: usize,
    ok: u32,
    msg_ptr: *const u8,
    msg_len: usize,
) {
    let provider = read_str(provider_ptr, provider_len);
    let msg = read_str(msg_ptr, msg_len).to_owned();
    let res = if ok != 0 { Ok(msg) } else { Err(msg) };
    with_state(|st| match provider {
        "igdb" => st.front.apply_igdb_test(res),
        "sgdb" => st.front.apply_sgdb_test(res),
        _ => {}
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
        if st.pause.open {
            u32::from(st.pause.hover(Some((x, y))))
        } else {
            u32::from(st.front.hover(Some((x, y))))
        }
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
    with_state(|st| st.front.pads(&snaps));
}

/// Clears hover highlight when the pointer leaves the canvas.
#[unsafe(no_mangle)]
pub extern "C" fn ef_hover_leave() {
    with_state(|st| {
        let _ = st.pause.hover(None);
        let _ = st.front.hover(None);
    });
}

/// Replaces available `.wasm` core IDs.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_available_cores(ptr: *const u8, len: usize) {
    if let Ok(ids) = serde_json::from_str::<Vec<String>>(read_str(ptr, len)) {
        frontend::cores::set_wasm_available(ids);
        with_state(|st| st.front.mark_changed());
    }
}

#[derive(Deserialize)]
struct ApiGame {
    id: String,
    system: String,
    #[allow(dead_code)]
    emulator_id: String,
    title: String,
    tags: String,
    filename: String,
    size: u64,
    modified: i64,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    year: Option<String>,
    #[serde(default)]
    developer: Option<String>,
    #[serde(default)]
    genre: Option<String>,
    #[serde(default)]
    box_art: Option<String>,
    #[serde(default)]
    hero: Option<String>,
    #[serde(default)]
    logo: Option<String>,
    #[serde(default)]
    plays: u32,
    #[serde(default)]
    played: Option<i64>,
}

/// Replaces library entries and cached metadata/artwork keys from `/api/games`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_games(ptr: *const u8, len: usize) {
    let Ok(items) = serde_json::from_str::<Vec<ApiGame>>(read_str(ptr, len)) else {
        return;
    };
    with_state(|st| {
        st.game_map.clear();
        let mut entries = Vec::with_capacity(items.len());
        let mut meta_updates = Vec::new();
        for g in items {
            let Some(sys_idx) = frontend::system(&g.system) else {
                continue;
            };
            let virtual_path = format!("/server/{}/{}", g.id, g.filename);
            st.game_map.insert(virtual_path.clone(), g.id.clone());
            let mut label = g.title.clone();
            if !g.tags.is_empty() {
                label.push(' ');
                label.push_str(&g.tags);
            }
            let has_meta = g.description.is_some()
                || g.year.is_some()
                || g.developer.is_some()
                || g.genre.is_some()
                || g.box_art.is_some()
                || g.hero.is_some()
                || g.logo.is_some();
            if has_meta {
                fn src<T>(value: T) -> Sourced<T> {
                    Sourced {
                        value,
                        provider: "emuserver".into(),
                        credit: Credit {
                            name: "emuserver".into(),
                            link: String::new(),
                            terms: "server cache".into(),
                        },
                        how: frontend::meta::How::Name,
                    }
                }
                let facts = Facts {
                    title: Some(src(g.title.clone())),
                    description: g.description.map(src),
                    year: g.year.and_then(|y| y.parse::<u16>().ok()).map(src),
                    developer: g.developer.map(src),
                    genres: g
                        .genre
                        .map(|s| src(s.split(',').map(|x| x.trim().to_owned()).collect())),
                    ..Facts::default()
                };
                meta_updates.push((
                    sys_idx,
                    g.id.clone(),
                    facts,
                    g.box_art.clone(),
                    g.box_art,
                    g.hero,
                    g.logo,
                ));
            }
            entries.push(Entry {
                system: sys_idx,
                path: PathBuf::from(virtual_path),
                size: g.size,
                modified: g.modified,
                identity: Some(Identity {
                    id: g.id,
                    label: Some(label),
                    ..Identity::default()
                }),
                failed: None,
                title: None,
                plays: g.plays,
                played: g.played,
            });
        }
        if let Some(meta) = st.front.home.meta_mut() {
            for (sys_idx, id, facts, box_art, grid, hero, logo) in meta_updates {
                meta.set_entry_meta(sys_idx, id, facts, box_art, grid, hero, logo);
            }
        }
        st.front.home.set_remote_entries(entries);
        st.front.mark_changed();
    });
}

/// Switches the active UI shell (`"deck"`, `"kart"`, `"folio"`, `"forge01"`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_shell(ptr: *const u8, len: usize) {
    let style = match read_str(ptr, len) {
        "kart" => UiStyle::Kart,
        "folio" => UiStyle::Folio,
        "forge01" => UiStyle::Forge01,
        _ => UiStyle::Deck,
    };
    with_state(|st| {
        let mut spec = st.front.settings.theme.clone();
        spec.style = style;
        st.front.settings.theme = spec.clone();
        st.front.home.set_theme_spec(spec);
        st.front.mark_changed();
    });
}

/// Switches between dark (`1`) and light (`0`) themes.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_dark(dark: u32) {
    with_state(|st| {
        let mut spec = st.front.settings.theme.clone();
        spec.mode = if dark != 0 { Some(ThemeMode::Dark) } else { Some(ThemeMode::Light) };
        st.front.settings.theme = spec.clone();
        st.front.home.set_theme_spec(spec);
        st.front.mark_changed();
    });
}

/// Shows or updates the in-canvas ROM/core download loading screen.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_loading(ptr: *const u8, len: usize) {
    if let Ok(state) = serde_json::from_str::<LoadingState>(read_str(ptr, len)) {
        with_state(|st| {
            st.loading = Some(state);
        });
    }
}

/// Clears the in-canvas loading screen.
#[unsafe(no_mangle)]
pub extern "C" fn ef_clear_loading() {
    with_state(|st| {
        st.loading = None;
        st.front.mark_changed();
    });
}

/// Opens the real in-canvas Pause Menu (`JSON { title, subtitle, fast_forward }`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_open(ptr: *const u8, len: usize) {
    #[derive(Deserialize)]
    struct OpenReq {
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        fast_forward: bool,
    }
    if let Ok(req) = serde_json::from_str::<OpenReq>(read_str(ptr, len)) {
        with_state(|st| st.pause.open_for(req.title, req.subtitle, req.fast_forward));
    }
}

/// Closes the in-canvas Pause Menu.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_close() {
    with_state(|st| st.pause.close());
}

/// Updates live core settings inside the Pause Menu from `core.hello.settings` / `call("settings")`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_set_settings(ptr: *const u8, len: usize) {
    if let Ok(settings) = serde_json::from_str::<Vec<CoreSetting>>(read_str(ptr, len)) {
        with_state(|st| {
            st.pause.settings = settings;
            st.pause.dirty = true;
        });
    }
}

/// Updates server save states inside the Pause Menu.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_set_states(ptr: *const u8, len: usize) {
    if let Ok(states) = serde_json::from_str::<Vec<StateItem>>(read_str(ptr, len)) {
        with_state(|st| {
            st.pause.states = states;
            st.pause.dirty = true;
        });
    }
}

/// Updates the status toast shown at the bottom of the Pause Menu.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_toast(ptr: *const u8, len: usize) {
    let msg = read_str(ptr, len).to_owned();
    with_state(|st| {
        st.pause.toast = (!msg.is_empty()).then_some(msg);
        st.pause.dirty = true;
    });
}

/// Drains queued JSON actions from the Pause Menu.
#[unsafe(no_mangle)]
pub extern "C" fn ef_pause_take_actions() -> usize {
    with_state(|st| {
        if st.pause.actions.is_empty() {
            return 0;
        }
        let actions = std::mem::take(&mut st.pause.actions);
        st.out_buf = serde_json::to_vec(&actions).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Returns `1` if the active canvas view (`PauseMenu`, `LoadingView`, or `Front`) needs redraw.
#[unsafe(no_mangle)]
pub extern "C" fn ef_changed() -> u32 {
    with_state(|st| {
        if st.loading.is_some() {
            1
        } else if st.pause.open {
            u32::from(st.pause.dirty)
        } else {
            u32::from(st.front.changed())
        }
    })
}

/// Renders whichever view is active (`LoadingView` > `PauseMenu` > `Front`) into RGBA.
#[unsafe(no_mangle)]
pub extern "C" fn ef_draw() -> *const u8 {
    with_state(|st| {
        let theme = st.front.home.active_theme();
        if let Some(loading) = &st.loading {
            overlay::draw_loading(&mut st.rgba, st.size, &mut st.ui_text, &theme, loading);
        } else if st.pause.open {
            // Clear to transparent so the paused `#game-canvas` shows through the dimmed backdrop.
            st.rgba.fill(0);
            st.pause.draw(&mut st.rgba, st.size, &mut st.ui_text, &theme);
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

/// Delivers a standard gamepad/keyboard navigation button press (`0..14`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_press(code: u32) {
    let Some(btn) = btn_from_code(code) else { return };
    with_state(|st| {
        if st.pause.open {
            st.pause.press(btn);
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
        if st.pause.open {
            st.pause.point((x, y));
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
        if st.pause.open {
            0
        } else {
            u32::from(st.front.drag(p, (x, y)))
        }
    })
}

/// Delivers vertical scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll(by: f64) {
    with_state(|st| {
        if st.pause.open {
            st.pause.scroll_by(by as f32);
        } else {
            let _ = st.front.scroll(by);
        }
    });
}

/// Delivers horizontal scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_x(ox: f64, oy: f64, by: f64) {
    with_state(|st| {
        if !st.pause.open {
            let _ = st.front.scroll_x((ox, oy), by);
        }
    });
}

/// Notifies the view that a touch drag ended.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_end() {
    with_state(|st| st.front.scroll_end());
}

/// Returns `1` when Settings -> Controllers is actively capturing a key or gamepad button.
#[unsafe(no_mangle)]
pub extern "C" fn ef_capturing() -> u32 {
    with_state(|st| if st.pause.open { 0 } else { u32::from(st.front.capturing_input()) })
}

/// Delivers a captured keyboard key name (e.g. `"F5"`, `"KeyP"`) during interactive rebinding.
#[unsafe(no_mangle)]
pub extern "C" fn ef_captured_key(ptr: *const u8, len: usize) {
    let key = read_str(ptr, len);
    with_state(|st| {
        if !st.pause.open {
            let _ = st.front.captured_key(key);
        }
    });
}

/// Delivers a captured gamepad token name (e.g. `"north"`, `"r1"`, `"l3"`) during rebinding.
#[unsafe(no_mangle)]
pub extern "C" fn ef_captured_pad(ptr: *const u8, len: usize) {
    let pad = read_str(ptr, len);
    with_state(|st| {
        if !st.pause.open {
            let _ = st.front.captured_pad(pad);
        }
    });
}

/// Returns `1` when the view is actively capturing text input.
#[unsafe(no_mangle)]
pub extern "C" fn ef_typing() -> u32 {
    with_state(|st| if st.pause.open { 0 } else { u32::from(st.front.typing()) })
}

/// Delivers typed text while searching or editing fields in Settings.
#[unsafe(no_mangle)]
pub extern "C" fn ef_text(ptr: *const u8, len: usize) {
    let text = read_str(ptr, len);
    with_state(|st| {
        if !st.pause.open {
            let _ = st.front.text(text);
        }
    });
}

/// Opens search (`/` or Ctrl+F).
#[unsafe(no_mangle)]
pub extern "C" fn ef_find() {
    with_state(|st| {
        if !st.pause.open {
            let _ = st.front.find();
        }
    });
}

#[derive(Serialize)]
struct LaunchPayload {
    game_id: String,
    system: String,
    emulator_id: String,
    title: String,
}

/// Checks if the user pressed Play on a game.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_launch() -> usize {
    with_state(|st| {
        let Some((sys_idx, emulator_id, path, title)) = st.front.home.take_pending_launch() else {
            return 0;
        };
        let game_id = st.game_map.get(&path).cloned().unwrap_or_default();
        let system = frontend::SYSTEMS
            .get(sys_idx)
            .map_or("", |s| s.folder)
            .to_owned();
        let payload = LaunchPayload { game_id, system, emulator_id, title };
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
        st.loading = None;
        st.pause.close();
        let ended = if err.is_empty() {
            Ended::Quit
        } else {
            Ended::Failed(err.to_owned())
        };
        st.front.ended(ended);
        st.front.mark_changed();
    });
}

/// Drains artwork keys requested by visible frames.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_wanted_images() -> usize {
    with_state(|st| {
        let Some(meta) = st.front.home.meta_mut() else {
            return 0;
        };
        let keys = meta.take_wanted_images();
        if keys.is_empty() {
            return 0;
        }
        st.out_buf = serde_json::to_vec(&keys).unwrap_or_default();
        st.out_buf.len()
    })
}

/// Injects decoded artwork bytes (PNG, JPEG, or WebP) for a requested key.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_image(key_ptr: *const u8, key_len: usize, data_ptr: *const u8, data_len: usize) {
    let key = read_str(key_ptr, key_len).to_owned();
    let bytes = read_bytes(data_ptr, data_len);
    let image = (!bytes.is_empty()).then(|| decode_image(bytes)).flatten();
    with_state(|st| {
        if let Some(meta) = st.front.home.meta_mut() {
            meta.set_image(key, image);
            st.front.mark_changed();
        }
    });
}
