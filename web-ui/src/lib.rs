//! Zero-bindgen `wasm32-unknown-unknown` host bridge for the real emuforge `frontend::home::Home`.

use std::cell::RefCell;
use std::path::PathBuf;

use forge_app::shell::{Button, DisplayMetrics, Ended, Point, View};
use frontend::home::{Home, Layout};
use frontend::identify::Identity;
use frontend::library::{Entry, Library};
use frontend::meta::Meta;
use frontend::theme::{ThemeMode, UiStyle};
use serde::{Deserialize, Serialize};

struct WebState {
    home: Home,
    size: (u32, u32),
    scale: f32,
    touch: bool,
    rgba: Vec<u8>,
    out_buf: Vec<u8>,
    game_map: std::collections::HashMap<String, String>,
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

/// Initializes the real emuforge `Home` view at `(width, height)`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_init(width: u32, height: u32, scale: f32, touch: u32) {
    let lib = Library::from_entries(Vec::new());
    let empty = vec![
        "No games found on emuserver yet.".into(),
        "Add system folders (nes, snes, gb, gba, md, ...) under your server's ROMs directory,".into(),
        "then click Rescan in the top bar.".into(),
    ];
    let is_touch = touch != 0;
    let mut home = Home::new(lib, empty, is_touch, None).with_meta(Meta::in_memory());
    home.set_gpu_accelerated(false);
    home.display_metrics(DisplayMetrics {
        scale: scale.max(1.0),
        insets: [0.0; 4],
        touch: is_touch,
        dark_mode: Some(true),
    });
    if is_touch {
        home.set_layout(Layout::Tiles);
    }
    let size = (width.max(320), height.max(240));
    let rgba = vec![0u8; size.0 as usize * size.1 as usize * 4];
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(WebState {
            home,
            size,
            scale: scale.max(1.0),
            touch: is_touch,
            rgba,
            out_buf: Vec::new(),
            game_map: std::collections::HashMap::new(),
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
        st.home.display_metrics(DisplayMetrics {
            scale: st.scale,
            insets: [0.0; 4],
            touch: st.touch,
            dark_mode: Some(st.home.theme_spec().mode != Some(ThemeMode::Light)),
        });
        st.home.mark_changed();
    });
}

/// Replaces the set of emulator IDs that have a playable `.wasm` core on `emuserver`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_available_cores(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    if let Ok(ids) = serde_json::from_str::<Vec<String>>(raw) {
        frontend::cores::set_wasm_available(ids);
        with_state(|st| st.home.mark_changed());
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
}

/// Replaces the library entries from `emuserver`'s `/api/games` JSON response.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_games(ptr: *const u8, len: usize) {
    let raw = read_str(ptr, len);
    let Ok(items) = serde_json::from_str::<Vec<ApiGame>>(raw) else {
        return;
    };
    with_state(|st| {
        st.game_map.clear();
        let mut entries = Vec::with_capacity(items.len());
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
        st.home.set_remote_entries(entries);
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
        let mut spec = st.home.theme_spec().clone();
        spec.style = style;
        st.home.set_theme_spec(spec);
        st.home.mark_changed();
    });
}

/// Switches between dark (`1`) and light (`0`) themes.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_dark(dark: u32) {
    with_state(|st| {
        let mut spec = st.home.theme_spec().clone();
        spec.mode = if dark != 0 { Some(ThemeMode::Dark) } else { Some(ThemeMode::Light) };
        st.home.set_theme_spec(spec);
        st.home.mark_changed();
    });
}

/// Switches the layout (`"list"`, `"tiles"`, `"showcase"`, `"compact"`).
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_layout(ptr: *const u8, len: usize) {
    let name = read_str(ptr, len);
    if let Some(layout) = Layout::parse(name) {
        with_state(|st| {
            st.home.set_layout(layout);
            st.home.mark_changed();
        });
    }
}

/// Returns `1` if the frontend needs redrawing.
#[unsafe(no_mangle)]
pub extern "C" fn ef_changed() -> u32 {
    with_state(|st| u32::from(st.home.changed()))
}

/// Renders the `Home` view into the internal RGBA buffer and returns its pointer.
#[unsafe(no_mangle)]
pub extern "C" fn ef_draw() -> *const u8 {
    with_state(|st| {
        st.home.draw(&mut st.rgba, st.size);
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
        let _ = st.home.press(btn);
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
        let _ = st.home.point((x, y), p);
    });
}

/// Delivers vertical scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll(by: f64) {
    with_state(|st| {
        let _ = st.home.scroll(by);
    });
}

/// Delivers horizontal scroll delta in pixels.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_x(ox: f64, oy: f64, by: f64) {
    with_state(|st| {
        let _ = st.home.scroll_x((ox, oy), by);
    });
}

/// Notifies the view that a touch drag ended.
#[unsafe(no_mangle)]
pub extern "C" fn ef_scroll_end() {
    with_state(|st| st.home.scroll_end());
}

/// Returns `1` when the view is actively capturing text input (e.g. search bar).
#[unsafe(no_mangle)]
pub extern "C" fn ef_typing() -> u32 {
    with_state(|st| u32::from(st.home.typing()))
}

/// Delivers typed text while searching.
#[unsafe(no_mangle)]
pub extern "C" fn ef_text(ptr: *const u8, len: usize) {
    let text = read_str(ptr, len);
    with_state(|st| {
        let _ = st.home.text(text);
    });
}

/// Opens search (`/` or Ctrl+F).
#[unsafe(no_mangle)]
pub extern "C" fn ef_find() {
    with_state(|st| {
        let _ = st.home.find();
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
        let Some((sys_idx, emulator_id, path, title)) = st.home.take_pending_launch() else {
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

/// Pointer to the UTF-8 JSON buffer produced by `ef_take_launch` or `ef_take_wanted_images`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_out_ptr() -> *const u8 {
    with_state(|st| st.out_buf.as_ptr())
}

/// Returns control to `Home` after a browser game session exits.
#[unsafe(no_mangle)]
pub extern "C" fn ef_back_from_game(err_ptr: *const u8, err_len: usize) {
    let err = read_str(err_ptr, err_len);
    with_state(|st| {
        let ended = if err.is_empty() {
            Ended::Quit
        } else {
            Ended::Failed(err.to_owned())
        };
        st.home.ended(ended);
        st.home.mark_changed();
    });
}

/// Drains artwork keys requested by visible frames as a JSON string array.
#[unsafe(no_mangle)]
pub extern "C" fn ef_take_wanted_images() -> usize {
    with_state(|st| {
        let Some(meta) = st.home.meta_mut() else {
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

/// Injects decoded image bytes (PNG) for an artwork key requested via `ef_take_wanted_images`.
#[unsafe(no_mangle)]
pub extern "C" fn ef_set_image(key_ptr: *const u8, key_len: usize, data_ptr: *const u8, data_len: usize) {
    let key = read_str(key_ptr, key_len).to_owned();
    let bytes = read_bytes(data_ptr, data_len);
    let image = (!bytes.is_empty()).then(|| frontend::draw::Image::png(bytes)).flatten();
    with_state(|st| {
        if let Some(meta) = st.home.meta_mut() {
            meta.set_image(key, image);
            st.home.mark_changed();
        }
    });
}
