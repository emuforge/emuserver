//! Native-styled in-canvas `LoadingView` and `PauseView` rendered using `frontend`'s exact
//! `Canvas`, `Text`, `Theme`, and hit-testing primitives (zero HTML/CSS overlay menus).

use forge_app::shell::Button;
use frontend::draw::{Canvas, Face, Rect, Rgba, Text};
use frontend::theme::Theme;
use serde::{Deserialize, Serialize};

/// Live loading screen payload pushed by `app.js` while downloading core, ROM, and saves.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LoadingState {
    pub title: String,
    pub system: String,
    pub emulator_id: String,
    pub phase: String,
    pub progress: f32,
    #[serde(default)]
    pub detail: String,
}

/// The card of the loading screen, and how large its parts are.
fn loading_card(size: (u32, u32)) -> (Rect, f32) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let u = (h / 720.0).clamp(0.75, 1.8);
    let cw = (w * 0.62).clamp(320.0 * u, 680.0 * u).min(w - 16.0);
    let ch = 220.0 * u;
    (Rect::new((w - cw) * 0.5, (h - ch) * 0.5, cw, ch), u)
}

/// Where its Cancel button is.
pub fn loading_cancel(size: (u32, u32)) -> Rect {
    let (card, u) = loading_card(size);
    Rect::new(card.x + (card.w - 160.0 * u) * 0.5, card.y + card.h + 34.0 * u, 160.0 * u, 46.0 * u)
}

/// Renders the themed ROM/core download loading screen directly onto the full-viewport canvas.
pub fn draw_loading(
    rgba: &mut [u8],
    size: (u32, u32),
    text: &mut Text,
    theme: &Theme,
    state: &LoadingState,
) {
    let mut canvas = Canvas::new(rgba, size);
    let c = &theme.colours;
    let w = size.0 as f32;
    let h = size.1 as f32;
    let (card, u) = loading_card(size);
    let (cw, ch) = (card.w, card.h);

    // Rich themed background matching the active shell.
    canvas.fill(Rect::new(0.0, 0.0, w, h), c.background);
    let mut glow = c.accent;
    glow.3 = 38;
    canvas.rounded(
        Rect::new(card.x - 18.0 * u, card.y - 18.0 * u, card.w + 36.0 * u, card.h + 36.0 * u),
        28.0 * u,
        glow,
    );
    canvas.rounded(card, 16.0 * u, c.panel);
    canvas.outline(card, 16.0 * u, (1.5 * u).max(1.0), c.high);

    let cancel = loading_cancel(size);
    canvas.rounded(cancel, 12.0 * u, c.raised);
    canvas.outline(cancel, 12.0 * u, (1.5 * u).max(1.0), c.high);
    let at = (cancel.x + cancel.w * 0.5, cancel.y + cancel.h * 0.5 + 5.5 * u);
    text.draw_centred(&mut canvas, at, "Cancel", 15.0 * u, Face::Bold, c.text);

    let pad = 28.0 * u;
    let badge_txt = format!("{}  /  {}", state.system.to_ascii_uppercase(), state.emulator_id);
    let bw = (text.width(&badge_txt, 11.5 * u, Face::Mono) + 20.0 * u).min(cw - pad * 2.0);
    let badge = Rect::new(card.x + pad, card.y + pad, bw, 24.0 * u);
    let mut bbg = c.accent;
    bbg.3 = 48;
    canvas.rounded(badge, 6.0 * u, bbg);
    text.draw_centred(
        &mut canvas,
        (badge.x + badge.w * 0.5, badge.y + badge.h * 0.5 + 4.0 * u),
        &badge_txt,
        11.5 * u,
        Face::Mono,
        c.accent,
    );

    let tfit = text.fit(&state.title, 26.0 * u, Face::Bold, cw - pad * 2.0);
    text.draw(&mut canvas, (card.x + pad, card.y + pad + 62.0 * u), &tfit, 26.0 * u, Face::Bold, c.text);

    let pfit = text.fit(&state.phase, 14.0 * u, Face::Regular, cw - pad * 2.0 - 90.0 * u);
    text.draw(&mut canvas, (card.x + pad, card.y + ch - 68.0 * u), &pfit, 14.0 * u, Face::Regular, c.dim);
    let pct = (state.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
    let pct_str = format!("{pct}%");
    let pw = text.width(&pct_str, 13.5 * u, Face::Mono);
    text.draw(
        &mut canvas,
        (card.x + cw - pad - pw, card.y + ch - 68.0 * u),
        &pct_str,
        13.5 * u,
        Face::Mono,
        c.text,
    );

    let bar = Rect::new(card.x + pad, card.y + ch - 52.0 * u, cw - pad * 2.0, 12.0 * u);
    canvas.rounded(bar, 6.0 * u, c.raised);
    let fill_w = (bar.w * state.progress.clamp(0.02, 1.0)).max(12.0 * u);
    canvas.rounded(Rect::new(bar.x, bar.y, fill_w, bar.h), 6.0 * u, c.accent);

    if !state.detail.is_empty() {
        let dfit = text.fit(&state.detail, 12.0 * u, Face::Mono, cw - pad * 2.0);
        text.draw(&mut canvas, (card.x + pad, card.y + ch - 20.0 * u), &dfit, 12.0 * u, Face::Mono, c.dim);
    }
}

/// One live setting reported by `emuforge-wasm` (`core.hello.settings` / `call("settings")`).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CoreSetting {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub default: serde_json::Value,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub at_reset: bool,
}

/// One server-stored save state version shown inside the real canvas Pause Menu.
#[derive(Clone, Debug, Deserialize)]
pub struct StateItem {
    pub id: i64,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub device: String,
}

/// One of the discs of the game that is played.
#[derive(Clone, Debug, Deserialize)]
pub struct DiscItem {
    pub game_id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseTab {
    Main,
    States,
    Discs,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseHit {
    Resume,
    Tab(PauseTab),
    SaveState,
    SaveBattery,
    FastForward,
    Screenshot,
    Reset,
    Quit,
    Disc(usize),
    LoadState(i64),
    DeleteState(i64),
    StepSetting(usize, i32),
}

/// Full in-canvas Pause Menu state mirroring `frontend::game_menu::InGame`.
pub struct PauseMenu {
    pub open: bool,
    pub title: String,
    pub subtitle: String,
    pub tab: PauseTab,
    pub fast_forward: bool,
    pub settings: Vec<CoreSetting>,
    pub states: Vec<StateItem>,
    /// The game's discs, if it has more than one, and the one in the drive.
    pub discs: Vec<DiscItem>,
    pub disc: String,
    pub scroll: f32,
    pub max_scroll: f32,
    follows: bool,
    pub selected: usize,
    pub hover_rect: Option<Rect>,
    pub hits: Vec<(Rect, PauseHit)>,
    pub actions: Vec<String>,
    pub toast: Option<String>,
    pub shortcuts_footer: String,
    pub dirty: bool,
}

impl Default for PauseMenu {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            subtitle: String::new(),
            tab: PauseTab::Main,
            fast_forward: false,
            settings: Vec::new(),
            states: Vec::new(),
            discs: Vec::new(),
            disc: String::new(),
            scroll: 0.0,
            max_scroll: 0.0,
            follows: false,
            selected: 0,
            hover_rect: None,
            hits: Vec::new(),
            actions: Vec::new(),
            toast: None,
            shortcuts_footer: String::new(),
            dirty: false,
        }
    }
}

impl PauseMenu {
    pub fn open_for(&mut self, title: String, subtitle: String, fast_forward: bool) {
        self.open = true;
        self.title = title;
        self.subtitle = subtitle;
        self.fast_forward = fast_forward;
        self.tab = PauseTab::Main;
        self.scroll = 0.0;
        self.selected = 0;
        self.hover_rect = None;
        self.toast = None;
        self.dirty = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hover_rect = None;
        self.dirty = true;
    }

    pub fn hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let next_hit = at.and_then(|(x, y)| {
            let p = (x as f32, y as f32);
            self.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(_, h)| *h)
        });
        let matched_rect = at.and_then(|(x, y)| {
            let p = (x as f32, y as f32);
            self.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(r, _)| *r)
        });
        let prev_sel = self.selected;
        if let Some(hit) = next_hit {
            match (self.tab, hit) {
                (PauseTab::Main, PauseHit::Resume) => self.selected = 0,
                (PauseTab::Main, PauseHit::SaveState) => self.selected = 1,
                (PauseTab::Main, PauseHit::SaveBattery) => self.selected = 2,
                (PauseTab::Main, PauseHit::FastForward) => self.selected = 3,
                (PauseTab::Main, PauseHit::Screenshot) => self.selected = 4,
                (PauseTab::Main, PauseHit::Reset) => self.selected = 5,
                (PauseTab::Main, PauseHit::Quit) => self.selected = 6,
                (PauseTab::Discs, PauseHit::Disc(i)) => self.selected = i,
                (PauseTab::Settings, PauseHit::StepSetting(i, _)) => self.selected = i,
                _ => {}
            }
        }
        if self.selected != prev_sel {
            self.dirty = true;
        }
        self.hover_rect = matched_rect;
        matched_rect.is_some()
    }

    /// After a press, the row that is chosen is in sight.
    fn follow_selected(&mut self, step: f32, height: f32) {
        if std::mem::take(&mut self.follows) {
            let top = self.selected as f32 * step;
            self.scroll = self.scroll.clamp((top + step - height).max(0.0), top.max(0.0));
        }
    }

    pub fn scroll_by(&mut self, dy: f32) {
        let next = (self.scroll + dy).clamp(0.0, self.max_scroll);
        if (next - self.scroll).abs() > 0.1 {
            self.scroll = next;
            self.dirty = true;
        }
    }

    /// The tabs that this game has, with their names.
    fn tabs(&self) -> Vec<(PauseTab, &'static str)> {
        let mut tabs = vec![(PauseTab::Main, "Game"), (PauseTab::States, "Save States")];
        if self.discs.len() > 1 {
            tabs.push((PauseTab::Discs, "Change Disc"));
        }
        tabs.push((PauseTab::Settings, "Core Settings"));
        tabs
    }

    fn emit(&mut self, val: serde_json::Value) {
        self.actions.push(val.to_string());
        self.dirty = true;
    }

    fn trigger(&mut self, hit: PauseHit) {
        match hit {
            PauseHit::Resume => self.emit(serde_json::json!({"action": "resume"})),
            PauseHit::Tab(t) => {
                self.tab = t;
                self.scroll = 0.0;
                self.selected = 0;
                if t == PauseTab::States {
                    self.emit(serde_json::json!({"action": "refresh_states"}));
                }
                self.dirty = true;
            }
            PauseHit::SaveState => {
                self.emit(serde_json::json!({"action": "save_state"}));
                self.toast = Some("Saving state...".into());
            }
            PauseHit::SaveBattery => {
                self.emit(serde_json::json!({"action": "save_battery"}));
                self.toast = Some("Saving battery RAM...".into());
            }
            PauseHit::FastForward => {
                self.fast_forward = !self.fast_forward;
                self.emit(serde_json::json!({"action": "fast_forward", "on": self.fast_forward}));
            }
            PauseHit::Screenshot => {
                self.emit(serde_json::json!({"action": "screenshot"}));
                self.toast = Some("Screenshot saved".into());
            }
            PauseHit::Reset => {
                self.emit(serde_json::json!({"action": "reset"}));
            }
            PauseHit::Quit => {
                self.emit(serde_json::json!({"action": "quit"}));
            }
            PauseHit::Disc(at) => {
                if let Some(disc) = self.discs.get(at).cloned() {
                    if disc.game_id == self.disc {
                        self.emit(serde_json::json!({"action": "resume"}));
                    } else {
                        self.toast = Some(format!("Getting {}...", disc.name));
                        self.emit(serde_json::json!({
                            "action": "disc", "game_id": disc.game_id, "name": disc.name,
                        }));
                    }
                }
            }
            PauseHit::LoadState(id) => {
                self.emit(serde_json::json!({"action": "load_state", "id": id}));
            }
            PauseHit::DeleteState(id) => {
                self.emit(serde_json::json!({"action": "delete_state", "id": id}));
            }
            PauseHit::StepSetting(idx, dir) => {
                if let Some(s) = self.settings.get_mut(idx) {
                    let cur = s.value.as_ref().unwrap_or(&s.default).clone();
                    let next = match s.kind.as_str() {
                        "toggle" => serde_json::Value::Bool(!cur.as_bool().unwrap_or(false)),
                        "choice" if !s.choices.is_empty() => {
                            let cur_s = cur.as_str().unwrap_or("");
                            let pos = s.choices.iter().position(|c| c == cur_s).unwrap_or(0) as isize;
                            let ni = (pos + dir as isize).rem_euclid(s.choices.len() as isize) as usize;
                            serde_json::Value::String(s.choices[ni].clone())
                        }
                        "range" => {
                            let min = s.min.unwrap_or(0.0);
                            let max = s.max.unwrap_or(100.0);
                            let step = s.step.unwrap_or(1.0);
                            let v = cur.as_f64().unwrap_or(min) + step * f64::from(dir);
                            let clamped = v.clamp(min, max);
                            serde_json::json!(clamped.round() as i64)
                        }
                        _ => cur,
                    };
                    s.value = Some(next.clone());
                    let id = s.id.clone();
                    let owner = s.owner.clone();
                    self.emit(serde_json::json!({
                        "action": "set_setting",
                        "setting": id,
                        "owner": owner,
                        "value": next,
                    }));
                }
            }
        }
    }

    pub fn point(&mut self, at: (f64, f64)) {
        let p = (at.0 as f32, at.1 as f32);
        if let Some((_, hit)) = self.hits.iter().rev().find(|(r, _)| r.contains(p)).copied() {
            self.trigger(hit);
        }
    }

    pub fn press(&mut self, button: Button) {
        let tabs: Vec<PauseTab> = self.tabs().into_iter().map(|(tab, _)| tab).collect();
        match button {
            Button::East | Button::Start => self.emit(serde_json::json!({"action": "resume"})),
            Button::L1 => {
                let i = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
                self.trigger(PauseHit::Tab(tabs[(i + tabs.len() - 1) % tabs.len()]));
            }
            Button::R1 => {
                let i = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
                self.trigger(PauseHit::Tab(tabs[(i + 1) % tabs.len()]));
            }
            Button::Up => {
                let len = self.item_count();
                if len > 0 {
                    self.selected = (self.selected + len - 1) % len;
                    self.follows = true;
                    self.dirty = true;
                }
            }
            Button::Down => {
                let len = self.item_count();
                if len > 0 {
                    self.selected = (self.selected + 1) % len;
                    self.follows = true;
                    self.dirty = true;
                }
            }
            Button::Left if self.tab == PauseTab::Settings => {
                self.trigger(PauseHit::StepSetting(self.selected, -1));
            }
            Button::Right if self.tab == PauseTab::Settings => {
                self.trigger(PauseHit::StepSetting(self.selected, 1));
            }
            Button::South => match self.tab {
                PauseTab::Main => {
                    let hit = match self.selected {
                        0 => PauseHit::Resume,
                        1 => PauseHit::SaveState,
                        2 => PauseHit::SaveBattery,
                        3 => PauseHit::FastForward,
                        4 => PauseHit::Screenshot,
                        5 => PauseHit::Reset,
                        _ => PauseHit::Quit,
                    };
                    self.trigger(hit);
                }
                PauseTab::States => {
                    if self.selected == 0 {
                        self.trigger(PauseHit::SaveState);
                    } else if let Some(st) = self.states.get(self.selected - 1) {
                        self.trigger(PauseHit::LoadState(st.id));
                    }
                }
                PauseTab::Discs => self.trigger(PauseHit::Disc(self.selected)),
                PauseTab::Settings => {
                    if self.selected < self.settings.len() {
                        self.trigger(PauseHit::StepSetting(self.selected, 1));
                    }
                }
            },
            _ => {}
        }
    }

    fn item_count(&self) -> usize {
        match self.tab {
            PauseTab::Main => 7,
            PauseTab::States => 1 + self.states.len(),
            PauseTab::Discs => self.discs.len(),
            PauseTab::Settings => self.settings.len(),
        }
    }

    pub fn draw(&mut self, rgba: &mut [u8], size: (u32, u32), text: &mut Text, theme: &Theme) {
        self.hits.clear();
        let mut canvas = Canvas::new(rgba, size);
        let c = &theme.colours;
        let w = size.0 as f32;
        let h = size.1 as f32;
        let u = (h / 720.0).clamp(0.75, 1.8);

        // Backdrop (solid themed dim so the pause menu reads cleanly over the paused frame).
        canvas.fill(Rect::new(0.0, 0.0, w, h), Rgba(c.background.0, c.background.1, c.background.2, 215));

        let pw = (w * 0.82).clamp(480.0 * u, 920.0 * u);
        let ph = (h * 0.82).clamp(360.0 * u, 620.0 * u);
        let panel = Rect::new((w - pw) * 0.5, (h - ph) * 0.5, pw, ph);
        canvas.rounded(panel, 16.0 * u, c.panel);
        canvas.outline(panel, 16.0 * u, (1.5 * u).max(1.0), c.high);

        // Header bar
        let pad = 22.0 * u;
        let tfit = text.fit(&self.title, 22.0 * u, Face::Bold, pw - 220.0 * u);
        text.draw(&mut canvas, (panel.x + pad, panel.y + 38.0 * u), &tfit, 22.0 * u, Face::Bold, c.text);
        if !self.subtitle.is_empty() {
            text.draw(
                &mut canvas,
                (panel.x + pad, panel.y + 58.0 * u),
                &self.subtitle,
                12.5 * u,
                Face::Mono,
                c.dim,
            );
        }
        let resume_r = Rect::new(panel.x + panel.w - pad - 116.0 * u, panel.y + 20.0 * u, 116.0 * u, 36.0 * u);
        canvas.rounded(resume_r, 9.0 * u, c.accent);
        text.draw_centred(
            &mut canvas,
            (resume_r.x + resume_r.w * 0.5, resume_r.y + resume_r.h * 0.5 + 4.5 * u),
            "Resume",
            13.5 * u,
            Face::Bold,
            c.on_accent,
        );
        self.hits.push((resume_r, PauseHit::Resume));

        // Sidebar rail (matches FORGE-01 / DECK InGame!)
        let rail_w = 200.0 * u;
        let body_y = panel.y + 78.0 * u;
        let body_h = panel.h - 114.0 * u;
        canvas.fill(Rect::new(panel.x, body_y - 1.0, panel.w, 1.0), c.high);

        for (i, (tab, label)) in self.tabs().into_iter().enumerate() {
            let r = Rect::new(panel.x + 14.0 * u, body_y + 14.0 * u + i as f32 * 48.0 * u, rail_w - 28.0 * u, 40.0 * u);
            let active = self.tab == tab;
            canvas.rounded(r, 9.0 * u, if active { c.accent } else { c.raised });
            text.draw(
                &mut canvas,
                (r.x + 16.0 * u, r.y + 25.0 * u),
                label,
                14.0 * u,
                Face::Bold,
                if active { c.on_accent } else { c.text },
            );
            self.hits.push((r, PauseHit::Tab(tab)));
        }

        // Main detail pane
        let pane = Rect::new(panel.x + rail_w + 8.0 * u, body_y + 14.0 * u, panel.w - rail_w - pad - 8.0 * u, body_h - 14.0 * u);
        canvas.fill(Rect::new(panel.x + rail_w - 4.0 * u, body_y, 1.0, body_h), c.high);
        let pane_hits_start = self.hits.len();
        canvas.clip(pane);

        match self.tab {
            PauseTab::Main => {
                let actions = [
                    (PauseHit::Resume, "Resume Game", "Return immediately to gameplay", false),
                    (PauseHit::SaveState, "Save State", "In the next free slot, for every device", false),
                    (PauseHit::SaveBattery, "Save Battery RAM", "Upload current SRAM / EEPROM / Flash save", false),
                    (
                        PauseHit::FastForward,
                        if self.fast_forward { "Fast Forward: 2x (On)" } else { "Fast Forward: 1x (Off)" },
                        "Run emulation at double speed (audio muted while fast)",
                        false,
                    ),
                    (PauseHit::Screenshot, "Take Screenshot", "Download the current frame as PNG", false),
                    (PauseHit::Reset, "Reset Console", "Soft-reset the running emulator core", false),
                    (PauseHit::Quit, "Quit to Library", "Auto-save dirty battery RAM and return to emuforge", true),
                ];
                let row_h = 52.0 * u;
                let gap = 8.0 * u;
                self.max_scroll = (actions.len() as f32 * (row_h + gap) - pane.h).max(0.0);
                self.follow_selected(row_h + gap, pane.h);
                    let mut y = pane.y - self.scroll.clamp(0.0, self.max_scroll);
                for (i, (hit, title, sub, danger)) in actions.into_iter().enumerate() {
                    let r = Rect::new(pane.x, y, pane.w, row_h);
                    let sel = self.selected == i;
                    canvas.rounded(r, 10.0 * u, if sel { c.high } else { c.raised });
                    if sel {
                        canvas.outline(r, 10.0 * u, (1.5 * u).max(1.0), c.accent);
                    }
                    let tc = if danger { Rgba(255, 128, 128, 255) } else { c.text };
                    text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 23.0 * u), title, 14.5 * u, Face::Bold, tc);
                    text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 41.0 * u), sub, 11.5 * u, Face::Regular, c.dim);
                    self.hits.push((r, hit));
                    y += row_h + gap;
                }
            }
            PauseTab::Discs => {
                let (row_h, gap) = (52.0 * u, 8.0 * u);
                self.max_scroll = (self.discs.len() as f32 * (row_h + gap) - pane.h).max(0.0);
                self.follow_selected(row_h + gap, pane.h);
                    let mut y = pane.y - self.scroll.clamp(0.0, self.max_scroll);
                for (i, disc) in self.discs.iter().enumerate() {
                    let r = Rect::new(pane.x, y, pane.w, row_h);
                    let sel = self.selected == i;
                    canvas.rounded(r, 10.0 * u, if sel { c.high } else { c.raised });
                    if sel {
                        canvas.outline(r, 10.0 * u, (1.5 * u).max(1.0), c.accent);
                    }
                    let says = if disc.game_id == self.disc {
                        "In the drive"
                    } else {
                        "Put it in the drive"
                    };
                    let name = (r.x + 16.0 * u, r.y + 23.0 * u);
                    text.draw(&mut canvas, name, &disc.name, 14.5 * u, Face::Bold, c.text);
                    let under = (r.x + 16.0 * u, r.y + 41.0 * u);
                    text.draw(&mut canvas, under, says, 11.5 * u, Face::Regular, c.dim);
                    self.hits.push((r, PauseHit::Disc(i)));
                    y += row_h + gap;
                }
            }
            PauseTab::States => {
                let row_h = 52.0 * u;
                let gap = 8.0 * u;
                let total = 1 + self.states.len();
                self.max_scroll = (total as f32 * (row_h + gap) - pane.h).max(0.0);
                self.follow_selected(row_h + gap, pane.h);
                    let mut y = pane.y - self.scroll.clamp(0.0, self.max_scroll);
                let create = Rect::new(pane.x, y, pane.w, row_h);
                canvas.rounded(create, 10.0 * u, c.accent);
                text.draw_centred(
                    &mut canvas,
                    (create.x + create.w * 0.5, create.y + create.h * 0.5 + 5.0 * u),
                    "+ New Save State",
                    14.0 * u,
                    Face::Bold,
                    c.on_accent,
                );
                self.hits.push((create, PauseHit::SaveState));
                y += row_h + gap;

                if self.states.is_empty() {
                    text.draw(
                        &mut canvas,
                        (pane.x + 8.0 * u, y + 26.0 * u),
                        "There is no save state of this game yet.",
                        13.0 * u,
                        Face::Regular,
                        c.dim,
                    );
                } else {
                    for (i, st) in self.states.iter().enumerate() {
                        let r = Rect::new(pane.x, y, pane.w, row_h);
                        let sel = self.selected == i + 1;
                        canvas.rounded(r, 10.0 * u, if sel { c.high } else { c.raised });
                        let slot = frontend::remote::slot_of(&st.note);
                        let label = slot.map_or_else(|| "Beside the slots".into(), |n| format!("Slot {n}"));
                        text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 23.0 * u), &label, 14.0 * u, Face::Bold, c.text);
                        let now = forge_app::clock::unix_secs() as i64;
                        let note = format!("{} \u{b7} {}", frontend::save_picker::when(st.at, now), st.device);
                        text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 41.0 * u), &note, 11.5 * u, Face::Regular, c.dim);
                        let del = Rect::new(r.x + r.w - 86.0 * u, r.y + 9.0 * u, 74.0 * u, r.h - 18.0 * u);
                        canvas.rounded(del, 7.0 * u, c.panel);
                        text.draw_centred(
                            &mut canvas,
                            (del.x + del.w * 0.5, del.y + del.h * 0.5 + 4.0 * u),
                            "Delete",
                            12.0 * u,
                            Face::Bold,
                            Rgba(255, 130, 130, 255),
                        );
                        self.hits.push((del, PauseHit::DeleteState(st.id)));
                        let load = Rect::new(del.x - 86.0 * u, r.y + 9.0 * u, 78.0 * u, r.h - 18.0 * u);
                        canvas.rounded(load, 7.0 * u, c.accent);
                        text.draw_centred(
                            &mut canvas,
                            (load.x + load.w * 0.5, load.y + load.h * 0.5 + 4.0 * u),
                            "Load",
                            12.0 * u,
                            Face::Bold,
                            c.on_accent,
                        );
                        self.hits.push((load, PauseHit::LoadState(st.id)));
                        y += row_h + gap;
                    }
                }
            }
            PauseTab::Settings => {
                if self.settings.is_empty() {
                    self.max_scroll = 0.0;
                    text.draw(
                        &mut canvas,
                        (pane.x + 8.0 * u, pane.y + 28.0 * u),
                        "No live settings reported by this core.",
                        13.5 * u,
                        Face::Regular,
                        c.dim,
                    );
                } else {
                    let row_h = 54.0 * u;
                    let gap = 8.0 * u;
                    self.max_scroll = (self.settings.len() as f32 * (row_h + gap) - pane.h).max(0.0);
                    self.follow_selected(row_h + gap, pane.h);
                    let mut y = pane.y - self.scroll.clamp(0.0, self.max_scroll);
                    for (i, s) in self.settings.iter().enumerate() {
                        let r = Rect::new(pane.x, y, pane.w, row_h);
                        let sel = self.selected == i;
                        canvas.rounded(r, 10.0 * u, if sel { c.high } else { c.raised });
                        if sel {
                            canvas.outline(r, 10.0 * u, (1.5 * u).max(1.0), c.accent);
                        }
                        let title = if s.name.is_empty() { &s.id } else { &s.name };
                        let tfit = text.fit(title, 14.0 * u, Face::Bold, r.w - 200.0 * u);
                        text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 23.0 * u), &tfit, 14.0 * u, Face::Bold, c.text);
                        let meta = if s.at_reset {
                            "takes effect after reset"
                        } else if s.owner == "app" {
                            "display & audio"
                        } else if s.owner.is_empty() {
                            "core"
                        } else {
                            &s.owner
                        };
                        text.draw(&mut canvas, (r.x + 16.0 * u, r.y + 42.0 * u), meta, 11.5 * u, Face::Regular, c.dim);
                        let cur = s.value.as_ref().unwrap_or(&s.default);
                        let val_str = match cur {
                            serde_json::Value::Bool(b) => if *b { "On".into() } else { "Off".into() },
                            serde_json::Value::String(v) => v.clone(),
                            serde_json::Value::Number(n) => n.to_string(),
                            _ => cur.to_string(),
                        };
                        let pill = Rect::new(r.x + r.w - 170.0 * u, r.y + 10.0 * u, 156.0 * u, r.h - 20.0 * u);
                        canvas.rounded(pill, 8.0 * u, c.panel);
                        canvas.outline(pill, 8.0 * u, 1.0 * u, c.high);
                        let vfit = text.fit(&val_str, 12.5 * u, Face::Mono, pill.w - 42.0 * u);
                        text.draw_centred(
                            &mut canvas,
                            (pill.x + 14.0 * u, pill.y + pill.h * 0.5 + 4.5 * u),
                            "<",
                            12.0 * u,
                            Face::Mono,
                            c.dim,
                        );
                        text.draw_centred(
                            &mut canvas,
                            (pill.x + pill.w - 14.0 * u, pill.y + pill.h * 0.5 + 4.5 * u),
                            ">",
                            12.0 * u,
                            Face::Mono,
                            c.dim,
                        );
                        text.draw_centred(
                            &mut canvas,
                            (pill.x + pill.w * 0.5, pill.y + pill.h * 0.5 + 4.5 * u),
                            &vfit,
                            12.5 * u,
                            Face::Mono,
                            c.accent,
                        );
                        self.hits.push((pill, PauseHit::StepSetting(i, 1)));
                        self.hits.push((Rect::new(pill.x, pill.y, pill.w * 0.35, pill.h), PauseHit::StepSetting(i, -1)));
                        y += row_h + gap;
                    }
                }
            }
        }
        canvas.unclip();
        let py0 = pane.y;
        let py1 = pane.y + pane.h;
        let mut idx = pane_hits_start;
        while idx < self.hits.len() {
            let r = &mut self.hits[idx].0;
            let y0 = r.y.max(py0);
            let y1 = (r.y + r.h).min(py1);
            if y1 <= y0 {
                self.hits.remove(idx);
            } else {
                r.y = y0;
                r.h = y1 - y0;
                idx += 1;
            }
        }

        // Footer prompt strip (live shortcuts from Hotkeys)
        let fy = panel.y + panel.h - 22.0 * u;
        let fallback = "Guide / Esc Menu  |  Select+R1 Save  |  Select+L1 Load  |  Select+Start Quit";
        let msg = self.toast.as_deref().unwrap_or_else(|| {
            if self.shortcuts_footer.is_empty() { fallback } else { &self.shortcuts_footer }
        });
        let mfit = text.fit(msg, 11.0 * u, Face::Regular, panel.w - pad * 2.0);
        text.draw(&mut canvas, (panel.x + pad, fy), &mfit, 11.0 * u, Face::Regular, if self.toast.is_some() { c.accent } else { c.dim });
        self.dirty = false;
    }
}
