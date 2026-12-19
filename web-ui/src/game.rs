//! **The game that the page's worker runs**, as the app's own menu sees it: a session that mirrors
//! it ([`forge_app::mirror`]), and what the menu does to it as actions, which the page carries to
//! the worker and the server.

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use forge_app::control::{Control, Itself, Target, shown};
use forge_app::mirror::{self, Game};
use forge_app::picture::place_of;
use forge_app::names::{KeyCode, PadAxis, PadButton, PadRead};
use forge_app::session::{FarSlot, Owner, ResetHow, Session};
use forge_app::standalone::{Axis, Controls, Input};
use frontend::controllers::spec_for_system;
use frontend::core_settings::{ProfileData, parse_setting_now_value};
use serde::Deserialize;
use serde_json::{Value, json};

/// The game that is running.
pub struct Running {
    hello: Value,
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
    pub fn new(hello: Value, game: &Game, system: &str) -> Result<Self, String> {
        let session = mirror::open(&hello, game, &[])?;
        let emulator = session.emulator();
        let axes = spec_for_system(system).axes;
        let controls = Controls::new(emulator.name, emulator.buttons, axes);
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
            actions: Vec::new(),
        })
    }

    /// Takes what the player chose for this game. Gives the values of the core's settings that differ
    /// from its own, and all of the page's.
    pub fn choose(&mut self, profile: &ProfileData, controls: Option<&str>) -> Value {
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
        json!({ "core": core, "page": page })
    }

    /// It runs now, and this is what its core says of it.
    pub fn runs(&mut self, game: &Game, info: &Value) -> Result<(), String> {
        if let Some(axes) = mirror::axes(info) {
            self.axes = axes;
            let mapped = std::mem::take(&mut self.mapped);
            self.set_controls_text(&mapped);
        }
        let values: Vec<_> = (self.session.settings().iter())
            .map(|now| (now.id.to_owned(), shown(now.values, now.value)))
            .collect();
        self.session = mirror::open(&self.hello, game, &values)?;
        self.show_slots();
        Ok(())
    }

    /// Where the game's picture is in the window: its left and bottom edges, and its size. `core` is
    /// the shape that the core gives it until the player chooses one, and `square` the one with dots
    /// that are as wide as they are high.
    pub fn place(&self, window: (u32, u32), size: (u32, u32), core: f64, square: f64) -> [i32; 4] {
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
        place_of(window, size, shape, integer)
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

    /// What each player holds: the keyboard is the first one's, with the first gamepad.
    pub fn players(&self, held: &HeldNow) -> Vec<Input> {
        let keys: Vec<KeyCode> =
            held.keys.iter().filter_map(|name| Controls::key_named(name)).collect();
        let mut players: Vec<Input> =
            held.pads.iter().take(4).map(|pad| self.controls.gamepad(pad)).collect();
        if players.is_empty() {
            players.push(Input::default());
        }
        players[0] = players[0].with(self.controls.keyboard(&keys));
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
