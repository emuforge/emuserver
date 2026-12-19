//! Zero-bindgen `wasm32-unknown-unknown` host bridge for the complete emuforge `Front` view
//! (`Home`, `Setup` Settings, Appearance, Shells, Themes, Library, Cores, Controllers, Touch
//! Controls, Hotkeys, Core Settings, Saves, and About).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;

use forge_app::shell::{Button, DisplayMetrics, DragPhase, Ended, Point, View};
use frontend::draw::Image;
use frontend::front::Front;
use frontend::home::{Home, Layout};
use frontend::identify::Identity;
use frontend::library::{Entry, Library};
use frontend::meta::record::{Credit, Sourced};
use frontend::meta::{Facts, Meta};
use frontend::settings::Settings;
use frontend::theme::{ThemeMode, UiStyle};
use serde::{Deserialize, Serialize};

struct WebState {
    front: Front,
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

/// Decodes PNG, JPEG, or WebP artwork bytes into straight-alpha RGBA `Image`.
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

/// Initializes the full emuforge `Front` view (`Home` + `Setup` Settings) at `(width, height)`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_init(width: u32, height: u32, scale: f32, touch: u32) {
    let lib = Library::from_entries(Vec::new());
    let empty = vec![
        "No games found on emuserver yet.".into(),
        "Add system folders (nes, snes, gb, gba, md, ...) under your server's ROMs directory,".into(),
        "then open Settings or press Rescan.".into(),
    ];
    let is_touch = touch != 0;
    let home = Home::new(lib, empty, is_touch, None).with_meta(Meta::in_memory());
    let mut settings = Settings::default();
    if is_touch {
        settings.view = Layout::Tiles;
    }
    let mut front = Front::new(home, settings, PathBuf::new(), false);
    front.set_gpu_accelerated(false);
    front.display_metrics(DisplayMetrics {
        scale: scale.max(1.0),
        insets: [0.0; 4],
        touch: is_touch,
        dark_mode: Some(true),
    });
    let size = (width.max(320), height.max(240));
    let rgba = vec![0u8; size.0 as usize * size.1 as usize * 4];
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(WebState {
            front,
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

/// Replaces the set of emulator IDs that have a playable `.wasm` core on `emuserver`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_available_cores(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    if let Ok(ids) = serde_json::from_str::<Vec<String>>(raw) {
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
}

/// Replaces the library entries (and cached metadata/art keys) from `emuserver`'s `/api/games`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_games(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    let Ok(items) = serde_json::from_str::<Vec<ApiGame>>(raw) else {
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
                            terms: "local catalog".into(),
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
                plays: 0,
                played: None,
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
    let name = read_str(ptr, len);
    let style = match name {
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

/// Returns `1` if `Front` needs redrawing.
#[unsafe(no_mangle)]
pub extern "C" fn ef_changed() -> u32 {
    with_state(|st| u32::from(st.front.changed()))
}

/// Renders the full `Front` view into the internal RGBA buffer and returns its pointer.
#[unsafe(no_mangle)]
pub extern "C" fn ef_draw() -> *const u8 {
    with_state(|st| {
        st.front.draw(&mut st.rgba, st.size);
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
    let btn = match code {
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
        _ => return,
    };
    with_state(|st| {
        let _ = st.front.press(btn);
    });
}

/// Delivers a pointer click/tap at `(x, y)` in canvas pixels (`how`: 0=Click, 1=Double, 2=Right, 3=Touch).
#[unsafe(no_mangle)]
pub extern "C" fn ef_point(x: f64, y: f64, how: u32) {
    let p = match how {
        1 => Point::DoubleClick,
        2 => Point::RightClick,
        3 => Point::Touch,
        _ => Point::Click,
    };
    with_state(|st| {
        let _ = st.front.point((x, y), p);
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
    with_state(|st| u32::from(st.front.drag(p, (x, y))))
}

/// Delivers vertical scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll(by: f64) {
    with_state(|st| {
        let _ = st.front.scroll(by);
    });
}

/// Delivers horizontal scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_x(ox: f64, oy: f64, by: f64) {
    with_state(|st| {
        let _ = st.front.scroll_x((ox, oy), by);
    });
}

/// Notifies the view that a touch drag ended.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_end() {
    with_state(|st| st.front.scroll_end());
}

/// Returns `1` when the view is actively capturing text input.
#[unsafe(no_mangle)]
pub extern "C" fn ef_typing() -> u32 {
    with_state(|st| u32::from(st.front.typing()))
}

/// Delivers typed text while searching or editing fields in Settings.
#[unsafe(no_mangle)]
pub extern "C" fn ef_text(ptr: *const u8, len: usize) {
    let text = read_str(ptr, len);
    with_state(|st| {
        let _ = st.front.text(text);
    });
}

/// Opens search (`/` or Ctrl+F).
#[unsafe(no_mangle)]
pub extern "C" fn ef_find() {
    with_state(|st| {
        let _ = st.front.find();
    });
}

#[derive(Serialize)]
struct LaunchPayload {
    game_id: String,
    system: String,
    emulator_id: String,
    title: String,
}

/// Checks if the user pressed Play on a game; writes JSON payload to `ef_out_ptr` and returns its byte length.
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
        let ended = if err.is_empty() {
            Ended::Quit
        } else {
            Ended::Failed(err.to_owned())
        };
        st.front.ended(ended);
        st.front.mark_changed();
    });
}

/// Drains artwork keys requested by visible frames as a JSON string array.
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
