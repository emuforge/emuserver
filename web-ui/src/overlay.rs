//! The screen over everything while a game loads, in the look of the app's own screens.

use frontend::draw::{Canvas, Face, Rect, Text};
use frontend::theme::Theme;
use serde::Deserialize;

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
    canvas: &mut Canvas<'_>,
    size: (u32, u32),
    text: &mut Text,
    theme: &Theme,
    state: &LoadingState,
) {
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
    text.draw_centred(
        canvas,
        at,
        frontend::i18n::t("common.cancel"),
        15.0 * u,
        Face::Bold,
        c.text,
    );

    let pad = 28.0 * u;
    let badge_txt = format!("{}  /  {}", state.system.to_ascii_uppercase(), state.emulator_id);
    let bw = (text.width(&badge_txt, 11.5 * u, Face::Mono) + 20.0 * u).min(cw - pad * 2.0);
    let badge = Rect::new(card.x + pad, card.y + pad, bw, 24.0 * u);
    let mut bbg = c.accent;
    bbg.3 = 48;
    canvas.rounded(badge, 6.0 * u, bbg);
    text.draw_centred(
        canvas,
        (badge.x + badge.w * 0.5, badge.y + badge.h * 0.5 + 4.0 * u),
        &badge_txt,
        11.5 * u,
        Face::Mono,
        c.accent,
    );

    let tfit = text.fit(&state.title, 26.0 * u, Face::Bold, cw - pad * 2.0);
    text.draw(canvas, (card.x + pad, card.y + pad + 62.0 * u), &tfit, 26.0 * u, Face::Bold, c.text);

    let pfit = text.fit(&state.phase, 14.0 * u, Face::Regular, cw - pad * 2.0 - 90.0 * u);
    text.draw(canvas, (card.x + pad, card.y + ch - 68.0 * u), &pfit, 14.0 * u, Face::Regular, c.dim);
    let pct = (state.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
    let pct_str = format!("{pct}%");
    let pw = text.width(&pct_str, 13.5 * u, Face::Mono);
    text.draw(
        canvas,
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
        text.draw(canvas, (card.x + pad, card.y + ch - 20.0 * u), &dfit, 12.0 * u, Face::Mono, c.dim);
    }
}
