//! 配色と文字の大きさ。値は `design/tokens.json` から生成した `tokens.rs` を使う。
//! 既定は暗い配色で、`?theme=light` のときだけ明るい配色にする。

use deck_api::{Column, SessionState};
use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Theme, Visuals};

use super::tokens::{self, border, radius, size, space, text};

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub bar: Color32,
    pub surface: Color32,
    pub ink: Color32,
    pub ink2: Color32,
    pub ink3: Color32,
    pub line: Color32,
    pub line2: Color32,
    pub fill: Color32,
    /// 入力欄とバッジの下地。
    pub sunken: Color32,
    /// 選んでいるものと主ボタン。
    pub select: Color32,
    pub on_select: Color32,
    pub amber_bg: Color32,
    pub amber: Color32,
    pub amber_line: Color32,
    pub red: Color32,
    pub red_bg: Color32,
    pub green: Color32,
    pub green_bg: Color32,
    pub hover: Color32,
    pub link: Color32,
    pub info: Color32,
    pub info_bg: Color32,
    pub violet: Color32,
    pub violet_bg: Color32,
    pub idle: Color32,
    pub idle_bg: Color32,
    pub neutral_bg: Color32,
    pub teal: Color32,
    pub orange: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// 色は `design/tokens.json` から生成した `tokens` の値を使う。
const fn from_tokens(dark: bool, c: &tokens::Colors) -> Palette {
    Palette {
        dark,
        bg: hex(c.surface_page),
        bar: hex(c.surface_bar),
        surface: hex(c.surface_panel),
        ink: hex(c.ink),
        ink2: hex(c.ink_muted),
        ink3: hex(c.ink_subtle),
        line: hex(c.line),
        line2: hex(c.line_strong),
        fill: hex(c.surface_control),
        sunken: hex(c.surface_sunken),
        hover: hex(c.surface_hover),
        link: hex(c.link),
        select: hex(c.accent),
        on_select: hex(c.on_accent),
        amber_bg: hex(c.warn_fill),
        amber: hex(c.warn),
        amber_line: hex(c.warn_line),
        red: hex(c.danger),
        red_bg: hex(c.danger_fill),
        green: hex(c.ok),
        green_bg: hex(c.ok_fill),
        info: hex(c.info),
        info_bg: hex(c.info_fill),
        violet: hex(c.violet),
        violet_bg: hex(c.violet_fill),
        idle: hex(c.idle),
        idle_bg: hex(c.idle_fill),
        neutral_bg: hex(c.neutral_fill),
        teal: hex(c.teal),
        orange: hex(c.orange),
    }
}

pub const LIGHT: Palette = from_tokens(false, &tokens::LIGHT);
pub const DARK: Palette = from_tokens(true, &tokens::DARK);

pub fn palette(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode { DARK } else { LIGHT }
}

/// プレートや見出しに付ける色。`accent` は枠と文字、`fill` は下地。
#[derive(Debug, Clone, Copy)]
pub struct Tone {
    pub accent: Color32,
    pub fill: Color32,
}

impl Tone {
    const fn new(accent: Color32, fill: Color32) -> Self {
        Self { accent, fill }
    }

    /// 列の色。企画のプレートと、列の見出し、Issue 番号に使う。
    pub fn column(p: Palette, column: Column) -> Self {
        match column {
            Column::Idea | Column::Preview => Self::new(p.violet, p.violet_bg),
            Column::Todo => Self::new(p.info, p.info_bg),
            Column::InProgress => Self::waiting(p),
            Column::Done => Self::new(p.green, p.green_bg),
        }
    }

    /// Claude の状態の色。作業のプレートに使う。観測がないか古いときは `None`。
    pub fn session(p: Palette, state: Option<SessionState>) -> Self {
        match state {
            Some(SessionState::Working) => Self::new(p.green, p.green_bg),
            Some(SessionState::WaitingPermission | SessionState::WaitingInput) => Self::waiting(p),
            Some(SessionState::Done) => Self::new(p.info, p.info_bg),
            Some(SessionState::Failed) => Self::new(p.red, p.red_bg),
            Some(SessionState::Queued | SessionState::Idle | SessionState::Interrupted) => {
                Self::new(p.idle, p.idle_bg)
            }
            Some(SessionState::Unknown) | None => Self::new(p.ink3, p.neutral_bg),
        }
    }

    /// 利用者の判断を待っているもの。
    pub fn waiting(p: Palette) -> Self {
        Self::new(p.amber, p.amber_bg)
    }
}

fn visuals(p: Palette, mut v: Visuals) -> Visuals {
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.extreme_bg_color = p.sunken;
    v.code_bg_color = p.fill;
    v.faint_bg_color = p.fill;
    v.hyperlink_color = p.link;
    v.warn_fg_color = p.amber;
    v.error_fg_color = p.red;
    v.selection.bg_fill = p.select;
    v.selection.stroke = Stroke::new(border::PLATE, p.on_select);
    let widgets = &mut v.widgets;
    widgets.noninteractive.fg_stroke.color = p.ink;
    widgets.noninteractive.bg_stroke.color = p.line;
    for (w, fill, line) in [
        (&mut widgets.inactive, p.fill, Color32::TRANSPARENT),
        (&mut widgets.hovered, p.hover, p.ink3),
        (&mut widgets.active, p.hover, p.ink),
        (&mut widgets.open, p.hover, p.line2),
    ] {
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.bg_stroke = Stroke::new(border::HAIR, line);
        w.fg_stroke.color = p.ink;
        w.corner_radius = CornerRadius::same(radius::CONTROL as u8);
        w.expansion = 0.0;
    }
    v
}

pub fn install(ctx: &egui::Context) {
    ctx.set_visuals_of(Theme::Light, visuals(LIGHT, Visuals::light()));
    ctx.set_visuals_of(Theme::Dark, visuals(DARK, Visuals::dark()));
    ctx.set_theme(Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, text::XL, FontFamily::Proportional),
            (TextStyle::Body, text::MD, FontFamily::Proportional),
            (TextStyle::Button, text::MD, FontFamily::Proportional),
            (TextStyle::Small, text::SM, FontFamily::Proportional),
            (TextStyle::Monospace, text::SM, FontFamily::Monospace),
        ]
        .into_iter()
        .map(|(name, size, family)| (name, FontId::new(size, family)))
        .collect();
        style.spacing.item_spacing = egui::vec2(space::S4, space::S4);
        style.spacing.button_padding = egui::vec2(space::S5, space::S3);
        style.spacing.interact_size.y = size::CONTROL;
    });
}
