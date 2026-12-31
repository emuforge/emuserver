//! **The game that the page's worker runs**, as the app's own menu sees it: a session that mirrors
//! it ([`forge_app::mirror`]), and what the menu does to it as actions, which the page carries to
//! the worker and the server.

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use forge_app::control::{Control, Itself, Target, shown};
use forge_app::mirror::{self, Game};
use forge_app::names::{KeyCode, PadAxis, PadButton, PadRead};
use forge_app::picture::place_of;
use forge_app::session::{FarSlot, Owner, ResetHow, Session};
use forge_app::standalone::{Axis, Controls, Input};
use forge_app::touch_controls::{
    DirtyRegion, OverlayUpdate, TouchLayout, TouchOverlayRenderer, TouchPadState, ViewportLayout,
    canonical_system, compute_viewport_for, console_theme,
};
use frontend::controllers::spec_for_system;
use frontend::core_settings::{ProfileData, parse_setting_now_value};
use serde::Deserialize;
use serde_json::{Value, json};

/// Bit flags returned by [`Running::touch_event`].
pub const TOUCH_OPEN_MENU: u32 = 1 << 0;
pub const TOUCH_INPUT_CHANGED: u32 = 1 << 1;
pub const TOUCH_LAYOUT_CHANGED: u32 = 1 << 2;
pub const TOUCH_DISABLED: u32 = 1 << 3;

/// Fits a picture inside optional top-left sub-bounds `[x, y, w, h]` (from `ViewportLayout`),
/// returning an OpenGL bottom-left `[x, y, w, h]` placement matching `forge-app::place`.
fn place_in_bounds(
    window: (u32, u32),
    bounds: Option<[i32; 4]>,
    size: (u32, u32),
    shape: Option<f64>,
    integer: bool,
) -> [i32; 4] {
    let Some(bounds) = bounds else {
        return place_of(window, size, shape, integer);
    };
    let bw = bounds[2].max(1) as u32;
    let bh = bounds[3].max(1) as u32;
    let [lx, ly, pw, ph] = place_of((bw, bh), size, shape, integer);
    let top_y = bounds[1] + (bh as i32 - ly - ph);
    let bottom_y = window.1 as i32 - top_y - ph;
    [bounds[0] + lx, bottom_y, pw, ph]
}

/// The game that is running.
pub struct Running {
    hello: Value,
    #[allow(dead_code)]
    system: String,
    session: Session,
    controls: Controls,
    /// The sticks that the game reads: its system's, until it says so itself.
    axes: &'static [Axis],
    /// What the player mapped, as a file.
    mapped: String,
    slots: Vec<(i64, FarSlot)>,
    /// Its save, of which only the size matters here.
    save: Vec<u8>,
    size: (u32, u32),
    slot: usize,
    frame: u64,
    /// Per-system / per-game on-screen touch controller layout and live multi-touch state.
    touch_layout: TouchLayout,
    touch_pad: TouchPadState,
    touch_vp: Option<ViewportLayout>,
    touch_renderer: TouchOverlayRenderer,
    /// Keeps dirty-rect RGBA buffers alive until the next overlay update so JS can read them.
    touch_regions: Vec<DirtyRegion>,
    /// Whether the page currently has the touch overlay drawn on screen.
    touch_shown: bool,
    /// Whether on-screen touch controls are active (auto-hidden when a physical gamepad is used).
    using_touch: bool,
    /// Tracks whether `touch_pad.tapped()` sent a pointer event so its end sends a clean release.
    touch_tap_active: bool,
    /// Optional controller hint reported by the core's `info` payload.
    controller_hint: Option<String>,
    /// What the menu did, for the page to do.
    pub actions: Vec<Value>,
}

/// What is told of it when the menu opens.
#[derive(Deserialize)]
pub struct Opening {
    #[serde(default)]
    slot: usize,
    #[serde(default)]
    save: usize,
    #[serde(default)]
    size: (u32, u32),
    #[serde(default)]
    frame: u64,
}

/// A state that the server has in a slot.
#[derive(Deserialize)]
pub struct KeptSlot {
    /// The server's number of it.
    pub id: i64,
    /// Its slot.
    pub slot: usize,
    /// When it was saved, in seconds since 1970.
    pub at: u64,
}

/// What a page knows of a gamepad.
#[derive(Deserialize)]
pub struct Pad {
    buttons: u32,
    sticks: [f32; 4],
    triggers: [f32; 2],
}

impl PadRead for Pad {
    fn is_pressed(&self, button: PadButton) -> bool {
        use PadButton::*;
        let order = [
            DPadUp, DPadDown, DPadLeft, DPadRight, South, East, West, North, LeftTrigger,
            RightTrigger, LeftTrigger2, RightTrigger2, Start, Select, LeftThumb, RightThumb, Mode,
        ];
        order.iter().position(|b| *b == button).is_some_and(|bit| self.buttons >> bit & 1 != 0)
    }

    fn value(&self, axis: PadAxis) -> f32 {
        self.sticks[match axis {
            PadAxis::LeftStickX => 0,
            PadAxis::LeftStickY => 1,
            PadAxis::RightStickX => 2,
            PadAxis::RightStickY => 3,
        }]
    }

    fn pressure(&self, button: PadButton) -> f32 {
        match button {
            PadButton::LeftTrigger2 => self.triggers[0],
            PadButton::RightTrigger2 => self.triggers[1],
            other => f32::from(u8::from(self.is_pressed(other))),
        }
    }
}

/// What is held now: the keys by a browser's names, and each gamepad.
#[derive(Deserialize)]
pub struct HeldNow {
    keys: Vec<String>,
    pads: Vec<Pad>,
}

impl Running {
    /// The game that a core with this `hello` is about to run.
    pub fn new(hello: Value, game: &Game, system: &str, _streamed: bool) -> Result<Self, String> {
        let session = mirror::open(&hello, game, &[])?;
        let emulator = session.emulator();
        let axes = spec_for_system(system).axes;
        let controls = Controls::new(emulator.name, emulator.buttons, axes);
        let touch_layout = TouchLayout::default_for(canonical_system(emulator.name));
        Ok(Self {
            hello,
            system: system.to_owned(),
            session,
            controls,
            axes,
            mapped: String::new(),
            slots: Vec::new(),
            save: Vec::new(),
            size: (0, 0),
            slot: 0,
            frame: 0,
            touch_layout,
            touch_pad: TouchPadState::default(),
            touch_vp: None,
            touch_renderer: TouchOverlayRenderer::default(),
            touch_regions: Vec::new(),
            touch_shown: false,
            using_touch: false,
            touch_tap_active: false,
            controller_hint: None,
            actions: Vec::new(),
        })
    }

    /// Takes what the player chose for this game. Gives the values of the core's settings that differ
    /// from its own, and all of the page's.
    pub fn choose(
        &mut self,
        profile: &ProfileData,
        controls: Option<&str>,
        touch: TouchLayout,
        using_touch: bool,
    ) -> Value {
        let (mut core, mut page) = (serde_json::Map::new(), serde_json::Map::new());
        for mut now in self.session.settings() {
            let text = profile.settings.get(now.id);
            let chosen = text.and_then(|text| parse_setting_now_value(now.values, text));
            if let Some(value) = chosen {
                self.session.set(now.index, value);
                now.value = value;
            }
            let value = shown(now.values, now.value);
            if now.owner == Owner::App {
                page.insert(now.id.into(), value);
            } else if chosen.is_some() {
                core.insert(now.id.into(), value);
            }
        }
        self.set_controls_text(controls.unwrap_or_default());
        self.touch_layout = touch;
        self.using_touch = using_touch;
        self.touch_vp = None;
        self.touch_renderer.invalidate();
        self.touch_pad.clear();
        self.touch_pad.mark_dirty();
        json!({ "core": core, "page": page })
    }

    /// It runs now, and this is what its core says of it.
    pub fn runs(&mut self, game: &Game, info: &Value) -> Result<(), String> {
        if let Some(axes) = mirror::axes(info) {
            self.axes = axes;
            let mapped = std::mem::take(&mut self.mapped);
            self.set_controls_text(&mapped);
        }
        self.controller_hint = info["controller"].as_str().map(str::to_owned);
        if let Some(square) = info["square"].as_f64()
            && square.is_finite()
            && square > 0.2
            && square < 5.0
        {
            self.touch_layout.fit(square as f32);
        }
        self.touch_layout.follow(self.controller_hint.as_deref());
        let values: Vec<_> = (self.session.settings().iter())
            .map(|now| (now.id.to_owned(), shown(now.values, now.value)))
            .collect();
        self.session = mirror::open(&self.hello, game, &values)?;
        self.touch_vp = None;
        self.touch_renderer.invalidate();
        self.touch_pad.mark_dirty();
        self.show_slots();
        Ok(())
    }

    /// Keeps the in-game menu's `fullscreen` app setting aligned with the browser window's live
    /// fullscreen state without emitting a redundant action back to the page.
    pub fn sync_fullscreen(&mut self, on: bool) -> bool {
        let target = i32::from(on);
        let Some(setting) = self
            .session
            .settings()
            .into_iter()
            .find(|s| s.owner == Owner::App && s.id == "fullscreen")
        else {
            return false;
        };
        if setting.value == target {
            return false;
        }
        self.session.set(setting.index, target);
        true
    }

    /// Effective display aspect ratio (matching the app's `aspect` setting, core aspect, or theme).
    fn aspect_and_integer(&self, core: f64, square: f64) -> (Option<f64>, bool) {
        let settings = self.session.settings();
        let now = |id: &str| settings.iter().find(|s| s.id == id);
        let integer = now("integer_scale").is_some_and(|s| s.value != 0);
        let chosen = now("aspect").filter(|s| s.value != s.default);
        let chosen = chosen.map(|s| shown(s.values, s.value));
        let shape = match chosen.as_ref().and_then(Value::as_str) {
            None => Some(core),
            Some("4:3") => Some(4.0 / 3.0),
            Some("16:9") => Some(16.0 / 9.0),
            Some("Console") => Some(square),
            Some(_) => None,
        };
        (shape, integer)
    }

    /// Whether on-screen touch controls should currently be shown over the game.
    pub fn touch_visible(&self, menu_open: bool) -> bool {
        !menu_open && self.touch_layout.enabled && self.using_touch
    }

    /// Computes and caches the active touch viewport layout when touch controls are visible.
    fn sync_touch_vp(
        &mut self,
        window: (u32, u32),
        insets: [f32; 4],
        core: f64,
        square: f64,
        menu_open: bool,
    ) -> Option<ViewportLayout> {
        let (shape, _) = self.aspect_and_integer(core, square);
        let aspect = match shape {
            Some(s) if s.is_finite() && s > 0.2 && s < 5.0 => s as f32,
            _ => console_theme(&self.touch_layout.system).aspect,
        };
        if self.touch_layout.fit(aspect) {
            self.touch_pad.clear();
            self.touch_pad.mark_dirty();
            self.touch_renderer.invalidate();
        }
        if !self.touch_visible(menu_open) || window.0 == 0 || window.1 == 0 {
            self.touch_vp = None;
            return None;
        }
        let vp = compute_viewport_for(window, insets, aspect, &self.touch_layout);
        if self.touch_vp != Some(vp) {
            self.touch_vp = Some(vp);
            self.touch_pad.mark_dirty();
        }
        Some(vp)
    }

    /// Where the game's picture is in the window: its left and bottom edges, and its size. `core` is
    /// the shape that the core gives it until the player chooses one, and `square` the one with dots
    /// that are as wide as they are high.
    pub fn place(
        &mut self,
        window: (u32, u32),
        size: (u32, u32),
        core: f64,
        square: f64,
        insets: [f32; 4],
        menu_open: bool,
    ) -> [i32; 4] {
        let (shape, integer) = self.aspect_and_integer(core, square);
        let bounds =
            self.sync_touch_vp(window, insets, core, square, menu_open).and_then(|vp| vp.game_bounds);
        place_in_bounds(window, bounds, size, shape, integer)
    }

    /// Updates the live controller hint reported by the running core (e.g. PS1 switching to
    /// DualShock mid-game) and returns `true` if the touch layout changed.
    pub fn set_controller_hint(&mut self, hint: Option<&str>) -> bool {
        let next = hint.map(str::to_owned);
        if self.controller_hint == next {
            return false;
        }
        self.controller_hint = next;
        if self.touch_layout.follow(self.controller_hint.as_deref()) {
            self.touch_pad.clear();
            self.touch_vp = None;
            self.touch_renderer.invalidate();
            self.touch_pad.mark_dirty();
            return true;
        }
        false
    }

    /// Handles a multi-touch pointer event (`phase`: 0=Down, 1=Move, 2=Up, 3=Cancel) over the
    /// running game, returning [`TOUCH_*`] flags.
    pub fn touch_event(
        &mut self,
        phase: u32,
        id: i32,
        pos: (f32, f32),
        window: (u32, u32),
        insets: [f32; 4],
        (core, square): (f64, f64),
    ) -> u32 {
        if !self.touch_layout.enabled {
            return TOUCH_DISABLED;
        }
        if !self.using_touch {
            if phase == 0 {
                self.using_touch = true;
                self.touch_vp = None;
                self.touch_renderer.invalidate();
                self.touch_pad.mark_dirty();
                let _ = self.sync_touch_vp(window, insets, core, square, false);
                return TOUCH_LAYOUT_CHANGED;
            }
            return 0;
        }
        let Some(vp) = self.sync_touch_vp(window, insets, core, square, false) else {
            return 0;
        };
        match phase {
            0 => {
                if self.touch_pad.pointer_down(id, pos, &self.touch_layout, &vp) {
                    self.touch_pad.clear();
                    TOUCH_OPEN_MENU | TOUCH_INPUT_CHANGED
                } else {
                    TOUCH_INPUT_CHANGED
                }
            }
            1 => {
                self.touch_pad.pointer_move(id, pos, &self.touch_layout, &vp);
                TOUCH_INPUT_CHANGED
            }
            2 => {
                self.touch_pad.pointer_up(id, &self.touch_layout, &vp);
                TOUCH_INPUT_CHANGED
            }
            _ => {
                self.touch_pad.clear();
                TOUCH_INPUT_CHANGED
            }
        }
    }

    /// Clears all held touch fingers (when pausing, switching tabs, or quitting).
    pub fn clear_touch(&mut self) {
        self.touch_pad.clear();
        self.touch_tap_active = false;
    }

    /// Polls one frame of direct picture taps outside touch controls (DS touchscreen, light guns,
    /// arcade paddles). Returns `None` when idle so normal frames do zero work.
    pub fn poll_touch_tap(&mut self, game_size: (u32, u32)) -> Option<Value> {
        if let Some(((x, y), pressed)) = self.touch_pad.tapped() {
            self.touch_tap_active = true;
            let (w, h) = (game_size.0 as f32, game_size.1 as f32);
            return Some(json!({
                "dot": [(x * w) as i32, (y * h) as i32],
                "pressed": pressed,
            }));
        }
        if self.touch_tap_active {
            self.touch_tap_active = false;
            return Some(json!({ "dot": null, "pressed": false }));
        }
        None
    }

    /// Computes an incremental or full touch overlay RGBA update for the page's `#touch-canvas`.
    /// Returns `None` when nothing visually changed.
    pub fn update_touch_overlay(
        &mut self,
        window: (u32, u32),
        insets: [f32; 4],
        core: f64,
        square: f64,
        menu_open: bool,
        force: bool,
    ) -> Option<Value> {
        let Some(vp) = self.sync_touch_vp(window, insets, core, square, menu_open) else {
            self.touch_regions.clear();
            if self.touch_shown || force {
                self.touch_shown = false;
                self.touch_renderer.invalidate();
                return Some(json!({ "visible": false }));
            }
            return None;
        };
        if force || !self.touch_shown {
            self.touch_renderer.invalidate();
            self.touch_pad.mark_dirty();
        }
        if !self.touch_pad.take_dirty() && self.touch_shown {
            return None;
        }
        self.touch_regions.clear();
        match self.touch_renderer.update(&self.touch_layout, &vp, &self.touch_pad) {
            OverlayUpdate::None => None,
            OverlayUpdate::Full(rgba, (w, h)) => {
                self.touch_shown = true;
                Some(json!({
                    "visible": true,
                    "full": true,
                    "w": w,
                    "h": h,
                    "ptr": rgba.as_ptr() as usize,
                    "len": rgba.len(),
                }))
            }
            OverlayUpdate::Regions(regions) => {
                self.touch_shown = true;
                self.touch_regions = regions;
                let list: Vec<Value> = self
                    .touch_regions
                    .iter()
                    .map(|r| {
                        json!({
                            "x": r.x,
                            "y": r.y,
                            "w": r.width,
                            "h": r.height,
                            "ptr": r.rgba.as_ptr() as usize,
                            "len": r.rgba.len(),
                        })
                    })
                    .collect();
                Some(json!({
                    "visible": true,
                    "full": false,
                    "w": vp.window.0,
                    "h": vp.window.1,
                    "regions": list,
                }))
            }
        }
    }

    pub fn opens(&mut self, with: &Opening) {
        self.save = vec![0; with.save];
        (self.size, self.slot, self.frame) = (with.size, with.slot, with.frame);
    }

    fn show_slots(&mut self) {
        self.session.show_slots(self.slots.iter().map(|(_, slot)| slot.clone()).collect());
    }

    /// These are the states that the server has. Those whose picture is not here are given back.
    pub fn slots_are(&mut self, kept: Vec<KeptSlot>) -> Vec<i64> {
        let before = std::mem::take(&mut self.slots);
        self.slots = (kept.iter())
            .map(|now| {
                let known = before.iter().find(|(id, _)| *id == now.id);
                let picture = known.and_then(|(_, slot)| slot.picture.clone());
                let saved = UNIX_EPOCH + Duration::from_secs(now.at);
                (now.id, FarSlot { slot: now.slot, saved, picture })
            })
            .collect();
        self.show_slots();
        (self.slots.iter()).filter(|(_, s)| s.picture.is_none()).map(|(id, _)| *id).collect()
    }

    pub fn slot_picture_is(&mut self, id: i64, size: (u32, u32), rgba: Vec<u8>) {
        if let Some((_, slot)) = self.slots.iter_mut().find(|(known, _)| *known == id) {
            slot.picture = Some((size, rgba));
        }
        self.show_slots();
    }

    /// What each player holds: keyboard + touch controls merge into player 0 alongside gamepads.
    /// Also returns each player's analog trigger pressures `[L2, R2]`.
    pub fn players(&mut self, held: &HeldNow) -> Vec<(Input, [f32; 2])> {
        // Auto-hide touch controls when a physical gamepad is actively pressed, matching Android.
        let pad_active = held.pads.iter().any(|p| {
            p.buttons != 0
                || p.sticks.iter().any(|&v| v.abs() > 0.35)
                || p.triggers.iter().any(|&v| v > 0.25)
        });
        if self.using_touch && pad_active {
            self.using_touch = false;
            self.touch_pad.clear();
            self.touch_vp = None;
            self.touch_renderer.invalidate();
            self.act("touch_changed", json!({}));
        }

        let keys: Vec<KeyCode> =
            held.keys.iter().filter_map(|name| Controls::key_named(name)).collect();
        let mut players: Vec<(Input, [f32; 2])> = held
            .pads
            .iter()
            .take(4)
            .map(|pad| (self.controls.gamepad(pad), pad.triggers))
            .collect();
        if players.is_empty() {
            players.push((Input::default(), [0.0, 0.0]));
        }
        players[0].0 = players[0].0.with(self.controls.keyboard(&keys));
        if self.touch_layout.enabled && self.using_touch {
            players[0].0 = players[0].0.with(self.controls.gamepad(&self.touch_pad));
            for (bit, button) in self.session.emulator().buttons.iter().enumerate() {
                if self.touch_pad.holds(button.name) {
                    players[0].0.buttons |= 1 << bit;
                }
            }
            players[0].1[0] = players[0].1[0].max(self.touch_pad.pressure(PadButton::LeftTrigger2));
            players[0].1[1] = players[0].1[1].max(self.touch_pad.pressure(PadButton::RightTrigger2));
        }
        players
    }

    fn act(&mut self, action: &str, with: Value) {
        let mut all = json!({ "action": action });
        if let (Value::Object(all), Value::Object(with)) = (&mut all, with) {
            all.extend(with);
        }
        self.actions.push(all);
    }
}

impl Control for Running {
    fn session(&self) -> &Session {
        &self.session
    }

    fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    fn has_app_settings(&self) -> bool {
        true
    }

    fn paused(&self) -> bool {
        true
    }

    fn frame(&self) -> u64 {
        self.frame
    }

    fn slot(&self) -> usize {
        self.slot
    }

    fn pause(&mut self, _paused: bool) {}

    fn set(&mut self, setting: usize, value: i32) {
        self.session.set(setting, value);
        let Some(now) = self.session.settings().into_iter().find(|s| s.index == setting) else {
            return;
        };
        let owner = if now.owner == Owner::App { "app" } else { "core" };
        self.act("set", json!({"id": now.id, "owner": owner, "value": shown(now.values, now.value)}));
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        let Target::Slot(slot) = to else { return Err("a page has slots only".into()) };
        self.slot = *slot;
        self.act("save_slot", json!({ "slot": slot }));
        Ok(())
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        let Target::Slot(slot) = from else { return Err("a page has slots only".into()) };
        self.slot = *slot;
        self.act("load_slot", json!({ "slot": slot }));
        Ok(false)
    }

    fn delete_slot(&mut self, slot: usize) -> Result<(), String> {
        self.slots.retain(|(_, kept)| kept.slot != slot);
        self.show_slots();
        self.act("delete_slot", json!({ "slot": slot }));
        Ok(())
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        self.act("reset", json!({ "hard": hard }));
        Ok(if hard { ResetHow::Power } else { ResetHow::Button })
    }

    fn default_controls(&mut self) {
        self.set_controls_text("");
    }

    fn set_controls_text(&mut self, text: &str) {
        let emulator = self.session.emulator();
        let defaults = Controls::new(emulator.name, emulator.buttons, self.axes);
        text.clone_into(&mut self.mapped);
        self.controls = defaults.clone().read(text).unwrap_or(defaults);
    }

    fn set_touch_layout(&mut self, layout: Option<TouchLayout>) {
        if let Some(mut next) = layout {
            next.follow(self.controller_hint.as_deref());
            self.touch_layout = next;
        } else {
            let sys = canonical_system(self.session.emulator().name);
            let mut next = TouchLayout::default_for(sys);
            next.follow(self.controller_hint.as_deref());
            self.touch_layout = next;
        }
        self.touch_vp = None;
        self.touch_renderer.invalidate();
        self.touch_pad.clear();
        self.touch_pad.mark_dirty();
        self.act("touch_changed", json!({}));
    }

    fn save_data(&self) -> Option<&[u8]> {
        (!self.save.is_empty()).then_some(&self.save)
    }

    fn say(&mut self, text: &str) {
        self.act("say", json!({ "text": text }));
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        (self.size, Vec::new())
    }

    fn does_itself(&mut self, what: Itself) -> bool {
        match what {
            Itself::Screenshot => self.act("screenshot", json!({})),
            Itself::KeepSave if self.save.is_empty() => return false,
            Itself::KeepSave => self.act("keep_save", json!({})),
            Itself::ExportSave if self.save.is_empty() => return false,
            Itself::ExportSave => self.act("export_save", json!({})),
            Itself::Open(url) => self.act("open", json!({ "url": url })),
        }
        true
    }

    fn quit(&mut self) {
        self.act("quit", json!({}));
    }
}

/// The disc that the menu put in, as the page knows it, and the place of the one before.
pub fn disc_action(path: &Path, before: usize) -> Option<Value> {
    let id = frontend::remote::id_of(path)?;
    Some(json!({ "action": "disc", "game_id": id, "before": before }))
}
