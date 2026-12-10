//! Issue と PR の閲覧。要件と PR を左右に並べて読む。GitHub への書き込みはしない。

use deck_api::{PrDetail, PrFile, PrState, StateSnapshot, Timestamp, WorkDetail, WorkRef};
use egui::{Align, CursorIcon, Layout, RichText, ScrollArea, Sense, Stroke, Ui, UiBuilder};

use super::deck::column_name;
use super::theme::{Tone, palette};
use super::tokens::{space, text, width};
use super::widgets::{card, chip, clock, dot, notice, plate, priority_chip, tags, weak};
use super::{Action, ViewState, markdown};
use crate::model::Model;

/// 作業を選ぶ一覧の幅の上限。
const LIST_MAX: f32 = width::READ;
/// 左右に並べる最小の幅。これより狭ければ縦に積む。
const TWO_COLUMNS: f32 = 760.0;
/// 1ファイルの差分で描く行の上限。超えた分は省いたと表示する。
const MAX_DIFF_LINES: usize = 1500;

pub fn show(
    ui: &mut Ui,
    model: &Model,
    state: &mut ViewState,
    now: Timestamp,
    utc_offset: i64,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    let Some(work) = state.work.clone() else {
        pick(ui, model.snapshot.as_ref(), actions);
        return;
    };
    if ui.button("← 作業の一覧へ").clicked() {
        actions.push(Action::CloseWork);
    }
    let slot = model.details.get(&work);
    if let Some(error) = slot.and_then(|s| s.error.as_deref()) {
        notice(
            ui,
            &format!("詳細を取得できません：{error}"),
            p.red,
            p.red_bg,
        );
    }
    let Some(detail) = slot.and_then(|s| s.data.as_ref()) else {
        if slot.is_some_and(|s| s.request.is_some()) {
            ui.horizontal(|ui| {
                ui.spinner();
                weak(ui, "取得中…");
            });
        } else if ui.button("取得する").clicked() {
            actions.push(Action::Open(work.clone()));
        }
        return;
    };
    if slot.is_some_and(|s| s.request.is_some()) {
        weak(ui, "取得中…（前回の内容を表示しています）");
    }

    if ui.available_width() >= TWO_COLUMNS {
        let left = (ui.available_width() - 14.0) / 2.2;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.allocate_ui_with_layout(egui::vec2(left, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left);
                issue(ui, detail, &work, now, utc_offset);
            });
            ui.vertical(|ui| pr_panel(ui, detail.pr.as_ref(), state, actions));
        });
    } else {
        issue(ui, detail, &work, now, utc_offset);
        pr_panel(ui, detail.pr.as_ref(), state, actions);
    }
}

/// 読む作業を選ぶ一覧。企画ごとの見出しの下に、列の色の付いた細いプレートを並べる。
fn pick(ui: &mut Ui, snapshot: Option<&StateSnapshot>, actions: &mut Vec<Action>) {
    let p = palette(ui);
    weak(ui, "読む作業を選んでください。");
    let Some(snapshot) = snapshot else {
        return;
    };
    ui.set_max_width(LIST_MAX);
    for project in &snapshot.projects {
        let mut works = snapshot
            .works
            .iter()
            .filter(|w| w.work.project == project.id)
            .peekable();
        if works.peek().is_none() {
            continue;
        }
        ui.add_space(space::S4);
        ui.label(RichText::new(&project.name).size(text::LG).color(p.ink));
        for summary in works {
            let tone = Tone::column(p, summary.column);
            let response = ui
                .push_id(&summary.work, |ui| {
                    ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
                        plate(tone, 0.45, 8).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                dot(ui, tone.accent, 9.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("#{}", summary.work.issue.0))
                                            .small()
                                            .color(tone.accent),
                                    )
                                    .selectable(false)
                                    .extend(),
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(&summary.title).color(p.ink))
                                        .selectable(false)
                                        .wrap(),
                                );
                            });
                        });
                    })
                    .response
                })
                .inner
                .on_hover_cursor(CursorIcon::PointingHand);
            if response.clicked() {
                actions.push(Action::Open(summary.work.clone()));
            }
        }
    }
}

fn issue(ui: &mut Ui, detail: &WorkDetail, work: &WorkRef, now: Timestamp, utc_offset: i64) {
    let p = palette(ui);
    let summary = &detail.summary;
    let tone = Tone::column(p, summary.column);
    card(p)
        .stroke(Stroke::new(1.5, tone.accent.gamma_multiply(0.65)))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("要件 #{}", work.issue.0))
                    .heading()
                    .color(p.ink),
            );
            ui.add(
                egui::Label::new(RichText::new(&summary.title).size(text::LG).color(p.ink)).wrap(),
            );
            ui.horizontal_wrapped(|ui| {
                dot(ui, tone.accent, 10.0);
                ui.label(RichText::new(column_name(summary.column)).color(tone.accent));
                priority_chip(ui, summary.priority);
                tags(ui, &summary.tags, usize::MAX);
            });
            weak(
                ui,
                format!(
                    "{}/{}・GitHub から {} 取得",
                    work.repo.owner,
                    work.repo.name,
                    clock(detail.fetched_at, now, utc_offset)
                ),
            );
            ui.separator();
            markdown::show(ui, &detail.body_markdown);
        });
}

fn pr_state_name(state: PrState) -> &'static str {
    match state {
        PrState::Draft => "Draft",
        PrState::Open => "Open",
        PrState::Merged => "Merged",
        PrState::Closed => "Closed",
    }
}

fn pr_panel(ui: &mut Ui, pr: Option<&PrDetail>, state: &mut ViewState, actions: &mut Vec<Action>) {
    let p = palette(ui);
    card(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(detail) = pr else {
            weak(ui, "この作業の PR はまだありません。");
            return;
        };
        ui.label(
            RichText::new(format!("PR #{}", detail.pr.number))
                .heading()
                .color(p.ink),
        );
        ui.add(egui::Label::new(RichText::new(&detail.title).size(text::LG).color(p.ink)).wrap());
        let (added, removed) = detail.files.iter().fold((0u64, 0u64), |(a, d), f| {
            (a + u64::from(f.additions), d + u64::from(f.deletions))
        });
        ui.horizontal_wrapped(|ui| {
            chip(ui, pr_state_name(detail.pr.state));
            let head = detail
                .pr
                .head_sha
                .as_deref()
                .map_or_else(String::new, |sha| {
                    format!("head {}・", sha.chars().take(7).collect::<String>())
                });
            weak(
                ui,
                format!("{head}{} ファイル　+{added} −{removed}", detail.files.len()),
            );
            if ui.link("GitHub で開く").clicked() {
                actions.push(Action::OpenUrl(detail.pr.url.clone()));
            }
        });
        ui.separator();
        markdown::show(ui, &detail.body_markdown);
        ui.add_space(space::S4);
        if detail.files.is_empty() {
            return;
        }
        state.file = state.file.min(detail.files.len() - 1);
        for (index, file) in detail.files.iter().enumerate() {
            let text = format!("{}　+{} −{}", file.path, file.additions, file.deletions);
            let button =
                egui::Button::selectable(state.file == index, RichText::new(text).monospace())
                    .wrap()
                    .min_size(egui::vec2(ui.available_width(), 24.0));
            if ui.add(button).clicked() {
                state.file = index;
            }
        }
        diff(ui, &detail.files[state.file]);
    });
}

fn diff(ui: &mut Ui, file: &PrFile) {
    let p = palette(ui);
    ui.add_space(space::S2);
    if let Some(patch) = &file.patch {
        ScrollArea::horizontal()
            .id_salt(("diff", &file.path))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for line in patch.lines().take(MAX_DIFF_LINES) {
                    let (fg, bg) = match line.chars().next() {
                        Some('+') => (p.green, p.green_bg),
                        Some('-') => (p.red, p.red_bg),
                        Some('@') => (p.ink3, p.surface),
                        _ => (p.ink, p.surface),
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(line)
                                .monospace()
                                .color(fg)
                                .background_color(bg),
                        )
                        .extend(),
                    );
                }
                if patch.lines().count() > MAX_DIFF_LINES {
                    weak(
                        ui,
                        "長い差分の残りは省いています。GitHub で確かめてください。",
                    );
                }
            });
    }
    if file.truncation.is_some() {
        weak(
            ui,
            "この差分はサービスが省略しています。GitHub で確かめてください。",
        );
    } else if file.patch.is_none() {
        weak(ui, "このファイルの差分はありません。");
    }
}
