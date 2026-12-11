//! 画面で繰り返し使う部品と、時刻の表示。

use deck_api::{Priority, Tag, Timestamp};
use egui::{
    Button, Color32, CornerRadius, FontId, Frame, Margin, RichText, Role, Sense, Shape, Stroke,
    StrokeKind, Ui, WidgetInfo,
};

use super::theme::{Palette, Tone, palette};
use super::tokens::{border, mix, radius, size, space, text};

/// 中身を読むための板。
pub fn card(p: Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(border::HAIR, p.line))
        .corner_radius(CornerRadius::same(radius::CARD as u8))
        .inner_margin(Margin::same(space::S5 as i8))
}

/// 色の付いたプレート。`strength` は枠の色の濃さ。
pub fn plate(tone: Tone, strength: f32, margin: i8) -> Frame {
    Frame::new()
        .fill(tone.fill)
        .stroke(Stroke::new(
            border::PLATE,
            tone.accent.gamma_multiply(strength),
        ))
        .corner_radius(CornerRadius::same(radius::CARD as u8))
        .inner_margin(Margin::same(margin))
}

/// 色の丸。
pub fn dot(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    ui.painter().circle_filled(rect.center(), size / 2.0, color);
}

/// 列の見出し。色の丸と大きい名前と件数、その下に色の線。
pub fn column_heading(ui: &mut Ui, name: &str, count: usize, tone: Tone) {
    let p = palette(ui);
    ui.horizontal(|ui| {
        dot(ui, tone.accent, size::DOT_LG);
        ui.add(egui::Label::new(RichText::new(name).size(text::LG).color(tone.accent)).extend());
        ui.label(
            RichText::new(count.to_string())
                .size(text::SM)
                .color(p.ink3),
        );
    });
    let (line, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), border::ACCENT),
        Sense::hover(),
    );
    ui.painter().rect_filled(
        line,
        border::PLATE,
        tone.accent.gamma_multiply(mix::BORDER_SOFT),
    );
    ui.add_space(space::S2);
}

/// タグの色。API はラベルの色を持たないので、名前から選ぶ。
fn tag_color(p: Palette, name: &str) -> Color32 {
    let colors = [p.info, p.teal, p.violet, p.orange];
    if name.starts_with("needs:") {
        return p.amber;
    }
    if name.starts_with("priority:") {
        return p.red;
    }
    let sum: usize = name.bytes().map(usize::from).sum();
    colors[sum % colors.len()]
}

/// 色の付いた小さい文字のタグ。列と同じ意味の `kanban:` と、チップで出す `priority:` は省く。
pub fn tags(ui: &mut Ui, tags: &[Tag], limit: usize) {
    let p = palette(ui);
    for tag in tags
        .iter()
        .map(|tag| tag.0.as_str())
        .filter(|t| !t.starts_with("kanban:") && !t.starts_with("priority:"))
        .take(limit)
    {
        ui.add(
            egui::Label::new(RichText::new(tag).size(text::XS).color(tag_color(p, tag)))
                .selectable(false),
        );
    }
}

/// 状態のバッジ。色の丸と短い言葉を、暗い下地に置く。右寄せの行でも丸が左になる。
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    let p = palette(ui);
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), FontId::proportional(text::XS), color);
    let size = egui::vec2(galley.size().x + 25.0, size::BADGE);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    let painter = ui.painter();
    painter.rect_filled(rect, radius::CHIP, p.sunken);
    painter.circle_filled(egui::pos2(rect.left() + 10.0, rect.center().y), 3.5, color);
    let at = egui::pos2(rect.left() + 18.0, rect.center().y - galley.size().y / 2.0);
    painter.galley(at, galley, color);
}

#[derive(Debug, Clone, Copy)]
pub enum EntryIcon {
    Requirements,
    Pr,
}

/// カードの下の入口の絵（旧版と同じ線画）。押す操作はカード全体が受ける。
pub fn entry_icon(ui: &mut Ui, kind: EntryIcon, enabled: bool, label: &str) {
    let p = palette(ui);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(size::ENTRY, size::CONTROL), Sense::hover());
    let accent = match kind {
        EntryIcon::Requirements => p.link,
        EntryIcon::Pr => p.violet,
    };
    let color = if enabled {
        accent
    } else {
        p.ink3.gamma_multiply(0.6)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        radius::CONTROL,
        p.sunken,
        Stroke::NONE,
        StrokeKind::Inside,
    );
    let stroke = Stroke::new(1.6, color);
    let at = |x: f32, y: f32| {
        egui::pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let line = |a: (f32, f32), b: (f32, f32)| {
        painter.line_segment([at(a.0, a.1), at(b.0, b.1)], stroke);
    };
    match kind {
        EntryIcon::Requirements => {
            painter.add(Shape::closed_line(
                vec![
                    at(0.29, 0.18),
                    at(0.61, 0.18),
                    at(0.74, 0.33),
                    at(0.74, 0.83),
                    at(0.29, 0.83),
                ],
                stroke,
            ));
            line((0.39, 0.43), (0.63, 0.43));
            line((0.39, 0.57), (0.63, 0.57));
            line((0.39, 0.71), (0.56, 0.71));
        }
        EntryIcon::Pr => {
            line((0.34, 0.29), (0.34, 0.7));
            line((0.68, 0.7), (0.68, 0.46));
            line((0.68, 0.46), (0.48, 0.29));
            for (x, y) in [(0.34, 0.23), (0.34, 0.77), (0.68, 0.77)] {
                painter.circle_stroke(at(x, y), 2.6, stroke);
            }
            line((0.48, 0.29), (0.49, 0.48));
            line((0.48, 0.29), (0.65, 0.28));
        }
    }
    response.on_hover_text(label);
}

/// 枠付きの小さい札。行の高さまで伸びないように、文字の大きさに合わせて描く。
fn chip_with(ui: &mut Ui, text: &str, fg: Color32, bg: Color32, line: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(text::XS), fg);
    let size = galley.size() + egui::vec2(10.0, 2.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    ui.painter().rect(
        rect,
        radius::CHIP,
        bg,
        Stroke::new(border::HAIR, line),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
}

pub fn chip(ui: &mut Ui, text: &str) {
    let p = palette(ui);
    chip_with(ui, text, p.ink2, p.surface, p.line2);
}

pub fn priority_chip(ui: &mut Ui, priority: Option<Priority>) {
    if let Some(priority) = priority {
        chip(
            ui,
            match priority {
                Priority::P1 => "P1",
                Priority::P2 => "P2",
                Priority::P3 => "P3",
            },
        );
    }
}

pub fn weak(ui: &mut Ui, text: impl Into<String>) {
    let color = palette(ui).ink3;
    ui.label(RichText::new(text).small().color(color));
}

pub fn primary_button(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    let p = palette(ui);
    ui.add_enabled(
        enabled,
        Button::new(RichText::new(text).color(p.on_select))
            .fill(p.select)
            .min_size(egui::vec2(size::BUTTON_MIN, size::CONTROL)),
    )
}

/// 失敗などを知らせる帯。
pub fn notice(ui: &mut Ui, text: &str, fg: egui::Color32, bg: egui::Color32) {
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(radius::CARD as u8))
        .inner_margin(Margin::symmetric(space::S5 as i8, space::S4 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(text::SM).color(fg));
        });
}

/// 表示する地域の時刻。今日なら `9:38`、前の日なら `昨日 9:38`。
pub fn clock(at: Timestamp, now: Timestamp, utc_offset_secs: i64) -> String {
    let local = at.unix_secs() + utc_offset_secs;
    let days = (now.unix_secs() + utc_offset_secs).div_euclid(86_400) - local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let time = format!("{}:{:02}", secs / 3600, secs % 3600 / 60);
    match days {
        0 => time,
        1 => format!("昨日 {time}"),
        _ => format!("{days}日前 {time}"),
    }
}

pub fn ago(at: Timestamp, now: Timestamp) -> String {
    match at.secs_until(now) {
        s if s < 60 => "たった今".to_owned(),
        s if s < 3600 => format!("{}分前", s / 60),
        s if s < 86_400 => format!("{}時間前", s / 3600),
        s => format!("{}日前", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_uses_the_local_day() {
        let at = |s| Timestamp::parse_rfc3339(s).unwrap();
        let jst = 9 * 3600;
        assert_eq!(
            clock(at("2026-12-01T00:38:00Z"), at("2026-12-01T01:00:00Z"), jst),
            "9:38"
        );
        assert_eq!(
            clock(at("2026-11-30T14:00:00Z"), at("2026-12-01T01:00:00Z"), jst),
            "昨日 23:00"
        );
        assert_eq!(
            ago(at("2026-12-01T00:00:00Z"), at("2026-12-01T00:02:30Z")),
            "2分前"
        );
    }
}
