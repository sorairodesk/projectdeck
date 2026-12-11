//! Issue と PR の本文の簡単な表示。見出し、箇条書き、コードの囲み、段落だけを扱う。
//! 表やリンクは書かれた文字のまま出す。

use egui::{CornerRadius, Frame, Margin, RichText, Ui};

use super::theme::palette;
use super::tokens::{radius, space, text};

#[derive(Debug, PartialEq)]
pub enum Line<'a> {
    Heading(&'a str),
    Bullet(usize, String),
    Code(String),
    Text(String),
}

/// 強調とコードの記号を外す。
fn plain(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}

pub fn parse(source: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut code: Option<String> = None;
    for line in source.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(body) => lines.push(Line::Code(body)),
                None => code = Some(String::new()),
            }
            continue;
        }
        if let Some(body) = &mut code {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(line);
            continue;
        }
        let trimmed = line.trim_start();
        let depth = (line.len() - trimmed.len()) / 2;
        if trimmed.is_empty() {
            continue;
        } else if trimmed.starts_with('#') {
            lines.push(Line::Heading(trimmed.trim_start_matches('#').trim()));
        } else if let Some(item) = ["- [ ] ", "- [x] ", "- ", "* "]
            .iter()
            .find_map(|mark| Some((*mark, trimmed.strip_prefix(mark)?)))
        {
            let box_mark = match item.0 {
                "- [ ] " => "□ ",
                "- [x] " => "■ ",
                _ => "・",
            };
            lines.push(Line::Bullet(depth, format!("{box_mark}{}", plain(item.1))));
        } else {
            lines.push(Line::Text(plain(trimmed)));
        }
    }
    if let Some(body) = code {
        lines.push(Line::Code(body));
    }
    lines
}

pub fn show(ui: &mut Ui, source: &str) {
    let p = palette(ui);
    for line in parse(source) {
        match line {
            Line::Heading(text) => {
                ui.add_space(space::S4);
                ui.label(RichText::new(plain(text)).size(text::XL).color(p.ink));
            }
            Line::Bullet(depth, text) => {
                ui.horizontal_top(|ui| {
                    ui.add_space(space::S2 + space::S6 * depth as f32);
                    ui.add(egui::Label::new(text).wrap());
                });
            }
            Line::Code(body) => {
                Frame::new()
                    .fill(p.fill)
                    .corner_radius(CornerRadius::same(radius::CONTROL as u8))
                    .inner_margin(Margin::same(space::S4 as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(body).monospace()).wrap());
                    });
            }
            Line::Text(text) => {
                ui.add(egui::Label::new(text).wrap());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_headings_bullets_code_and_text() {
        let source = "## 目的\n\n本文の**強調**\n- 一つ\n  - [ ] 二つ\n```\nlet a = 1;\n```";
        assert_eq!(
            parse(source),
            vec![
                Line::Heading("目的"),
                Line::Text("本文の強調".into()),
                Line::Bullet(0, "・一つ".into()),
                Line::Bullet(1, "□ 二つ".into()),
                Line::Code("let a = 1;".into()),
            ]
        );
    }
}
