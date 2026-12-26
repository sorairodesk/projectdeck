//! 二層 Deck。上の層は企画を Active と非アクティブに分けて並べ、企画を開くと下の層の作業の
//! カンバンになる。

use std::collections::HashMap;

use deck_api::{
    AttentionItem, Column, PrState, ProjectSummary, Provider, SessionState, StateSnapshot,
    Timestamp, WorkRef, WorkSummary,
};
use egui::{
    Align, CollapsingHeader, CursorIcon, Layout, RichText, ScrollArea, Sense, Ui, UiBuilder,
};

use super::icons::{self, Textures};
use super::theme::{Tone, palette};
use super::tokens::{space, text, width};
use super::widgets::{
    EntryIcon, badge, column_heading, dot, entry_icon, plate, priority_chip, tags, weak,
};
use super::{Action, NARROW, ViewState};
use crate::model::{IconSlot, session_for};

const COLUMN_MIN: f32 = width::COLUMN;
const GAP: f32 = space::S5;

pub fn column_name(column: Column) -> &'static str {
    match column {
        Column::Idea => "Idea",
        Column::Todo => "Todo",
        Column::InProgress => "WIP",
        Column::Preview => "Preview",
        Column::Done => "Done",
    }
}

fn open_attention<'a>(
    snapshot: &'a StateSnapshot,
    matches: impl Fn(&WorkRef) -> bool + 'a,
) -> impl Iterator<Item = &'a AttentionItem> {
    snapshot
        .attention
        .iter()
        .filter(move |a| a.work.as_ref().is_some_and(&matches))
}

/// 作業のカードに出す、会話の相手と状態。古い観測は状態を事実として出さない。
pub fn claude_label(snapshot: &StateSnapshot, work: &WorkRef, now: Timestamp) -> Option<String> {
    let session = session_for(snapshot, work)?;
    let codex = session.provider == Provider::Codex;
    let name = if codex { "Codex" } else { "Claude" };
    let fresh = session
        .freshness
        .for_display(snapshot.generated_at, now)
        .is_fresh();
    let state = match session.state {
        _ if !fresh => "未確認",
        SessionState::Queued => "順番待ち",
        SessionState::Working => "作業中",
        SessionState::WaitingPermission => "許可待ち",
        SessionState::WaitingInput => "回答待ち",
        SessionState::Idle => "次の送信待ち",
        // Codex では、ターンの中断ではなく、終わる途中。
        SessionState::Interrupted if codex => "終わらせている途中",
        SessionState::Interrupted => "中断",
        SessionState::Done => "終了",
        SessionState::Failed => "失敗",
        SessionState::Unknown => "未確認",
    };
    Some(format!("{name}・{state}"))
}

pub fn pr_label(state: PrState, number: u32) -> String {
    match state {
        PrState::Draft => format!("Draft #{number}"),
        PrState::Open => format!("PR #{number}"),
        PrState::Merged => format!("PR #{number} マージ済み"),
        PrState::Closed => format!("PR #{number} クローズ"),
    }
}

pub fn show(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    loaded: &HashMap<String, IconSlot>,
    state: &mut ViewState,
    now: Timestamp,
    actions: &mut Vec<Action>,
) {
    if snapshot.projects.is_empty() {
        weak(ui, "企画はまだありません。");
        return;
    }
    let selected = state
        .project
        .as_ref()
        .and_then(|id| snapshot.projects.iter().find(|project| project.id == *id));
    let mut icons = Icons {
        loaded,
        textures: &mut state.icons,
    };
    match selected {
        Some(project) => {
            works_header(ui, project, &mut state.show_done, &mut icons, actions);
            works_board(ui, snapshot, project, state.show_done, now, actions);
        }
        None => projects_board(ui, snapshot, &mut state.show_inactive, &mut icons, actions),
    }
}

/// 列を横に並べる。画面が狭ければ横に送り、さらに狭い画面（スマホ）では縦に積む。
fn board(ui: &mut Ui, show_done: bool, mut add: impl FnMut(&mut Ui, Column)) {
    let mut columns = vec![
        Column::Idea,
        Column::Todo,
        Column::InProgress,
        Column::Preview,
    ];
    if show_done {
        columns.push(Column::Done);
    }
    if ui.available_width() < NARROW {
        for column in columns {
            add(ui, column);
            ui.add_space(GAP);
        }
        return;
    }
    let count = columns.len() as f32;
    let width = ((ui.available_width() - GAP * (count - 1.0)) / count).max(COLUMN_MIN);
    ScrollArea::horizontal().id_salt("board").show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        ui.horizontal_top(|ui| {
            for column in columns {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        add(ui, column);
                    },
                );
            }
        });
    });
}

/// アイコンの取得の結果と、画面に出す形。
struct Icons<'a> {
    loaded: &'a HashMap<String, IconSlot>,
    textures: &'a mut Textures,
}

impl Icons<'_> {
    /// 企画のアイコンを描く。まだ取っていなければ取るように頼み、届くまでは頭文字を出す。
    fn show(
        &mut self,
        ui: &mut Ui,
        project: &ProjectSummary,
        size: f32,
        actions: &mut Vec<Action>,
    ) {
        let version = project.icon_version.as_deref();
        let slot = version.and_then(|v| self.loaded.get(v));
        if let Some(version) = version
            && slot.is_none()
        {
            actions.push(Action::LoadIcon(project.id.clone(), version.to_owned()));
        }
        let texture = version.zip(slot).and_then(|(version, slot)| {
            let bytes = slot.data.as_deref()?;
            self.textures.get(ui.ctx(), version, bytes)
        });
        icons::draw(ui, texture.as_ref(), &project.name, size);
    }
}

/// 上の層：Active の企画を並べ、非アクティブは折りたたんで下に置く。プレートを押すと、その企画の
/// 作業の層へ入る。
fn projects_board(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    show_inactive: &mut bool,
    icons: &mut Icons<'_>,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    ui.label(RichText::new("Projects").size(text::LG).color(p.ink));
    ui.add_space(space::S2);
    let (active, inactive): (Vec<&ProjectSummary>, Vec<&ProjectSummary>) =
        snapshot.projects.iter().partition(|project| project.active);
    let tone = Tone::column(p, Column::Todo);
    column_heading(ui, "Active", active.len(), tone);
    project_grid(ui, snapshot, &active, tone, icons, actions);
    if inactive.is_empty() {
        return;
    }
    ui.add_space(GAP);
    let title = format!("非アクティブ {}", inactive.len());
    let header = CollapsingHeader::new(RichText::new(title).color(p.ink2))
        .id_salt("inactive-projects")
        .open(Some(*show_inactive))
        .show(ui, |ui| {
            let tone = Tone::session(palette(ui), None);
            project_grid(ui, snapshot, &inactive, tone, icons, actions);
        });
    if header.header_response.clicked() {
        *show_inactive = !*show_inactive;
    }
}

/// 企画のプレートを、画面の幅に入る数だけ横に並べる。
fn project_grid(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    projects: &[&ProjectSummary],
    tone: Tone,
    icons: &mut Icons<'_>,
    actions: &mut Vec<Action>,
) {
    let available = ui.available_width();
    let count = (((available + GAP) / (COLUMN_MIN + GAP)) as usize).max(1);
    let width = (available - GAP * (count as f32 - 1.0)) / count as f32;
    for row in projects.chunks(count) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for project in row {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        project_plate(ui, snapshot, project, tone, icons, actions);
                    },
                );
            }
        });
        ui.add_space(space::S2);
    }
}

fn project_plate(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    project: &ProjectSummary,
    tone: Tone,
    icons: &mut Icons<'_>,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    let works = snapshot
        .works
        .iter()
        .filter(|w| w.work.project == project.id);
    let (count, prs) = works.fold((0, 0), |(count, prs), w| {
        (count + 1, prs + usize::from(w.pr.is_some()))
    });
    let waiting = open_attention(snapshot, |w| w.project == project.id).count();
    let response = ui
        .push_id(&project.id, |ui| {
            ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
                plate(tone, 0.85, 12).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        icons.show(ui, project, 40.0, actions);
                        priority_chip(ui, project.priority);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&project.name).size(text::LG).color(p.ink),
                            )
                            .selectable(false)
                            .wrap(),
                        );
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{count} 要件 · {prs} PR"))
                                .small()
                                .color(p.ink2),
                        )
                        .selectable(false),
                    );
                    if waiting > 0 {
                        ui.horizontal(|ui| {
                            dot(ui, p.amber, 10.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("判断待ち {waiting}件")).color(p.amber),
                                )
                                .selectable(false),
                            );
                        });
                    }
                    if !project.tags.is_empty() {
                        ui.horizontal_wrapped(|ui| tags(ui, &project.tags, 6));
                    }
                });
            })
            .response
        })
        .inner
        .on_hover_cursor(CursorIcon::PointingHand);
    if response.clicked() {
        actions.push(Action::SelectProject(project.id.clone()));
    }
}

/// 下の層の見出し。企画の層へ戻る入口と、Done の表示の切り替え。
fn works_header(
    ui: &mut Ui,
    project: &ProjectSummary,
    show_done: &mut bool,
    icons: &mut Icons<'_>,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        if ui.button("← Projects").clicked() {
            actions.push(Action::CloseProject);
        }
        ui.add_space(space::S2);
        icons.show(ui, project, 24.0, actions);
        ui.label(RichText::new(&project.name).size(text::XL).color(p.ink));
        priority_chip(ui, project.priority);
        ui.add_space(space::S4);
        ui.checkbox(show_done, "Done を表示");
    });
    ui.add_space(space::S2);
}

/// 下の層：開いている企画の作業を列に並べる。
fn works_board(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    project: &ProjectSummary,
    show_done: bool,
    now: Timestamp,
    actions: &mut Vec<Action>,
) {
    board(ui, show_done, |ui, column| {
        let works: Vec<&WorkSummary> = snapshot
            .works
            .iter()
            .filter(|w| w.work.project == project.id && w.column == column)
            .collect();
        let tone = Tone::column(palette(ui), column);
        column_heading(ui, column_name(column), works.len(), tone);
        for work in works {
            work_card(ui, snapshot, work, now, actions);
            ui.add_space(space::S2);
        }
    });
}

/// 観測が新しいときだけ、状態を返す。
fn fresh_state(snapshot: &StateSnapshot, work: &WorkRef, now: Timestamp) -> Option<SessionState> {
    let session = session_for(snapshot, work)?;
    session
        .freshness
        .for_display(snapshot.generated_at, now)
        .is_fresh()
        .then_some(session.state)
}

fn work_card(
    ui: &mut Ui,
    snapshot: &StateSnapshot,
    summary: &WorkSummary,
    now: Timestamp,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    let work = &summary.work;
    let waiting = open_attention(snapshot, |w| w == work).next().is_some();
    let agent = Tone::session(p, fresh_state(snapshot, work, now));
    let label = claude_label(snapshot, work, now);
    let response = ui
        .push_id(work, |ui| {
            ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
                plate(agent, 0.65, 10).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let number = Tone::column(p, summary.column).accent;
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("#{}", work.issue.0))
                                    .small()
                                    .color(number),
                            )
                            .selectable(false)
                            .extend(),
                        );
                        priority_chip(ui, summary.priority);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            badge(
                                ui,
                                label.as_deref().unwrap_or("Claude 未着手"),
                                agent.accent,
                            );
                        });
                    });
                    if waiting {
                        ui.horizontal(|ui| {
                            dot(ui, p.amber, 8.0);
                            ui.add(
                                egui::Label::new(RichText::new("判断待ち").small().color(p.amber))
                                    .selectable(false),
                            );
                        });
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&summary.title).size(text::MD).color(p.ink))
                            .selectable(false)
                            .wrap(),
                    );
                    if !summary.tags.is_empty() {
                        ui.horizontal_wrapped(|ui| tags(ui, &summary.tags, 3));
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        entry_icon(ui, EntryIcon::Requirements, true, "要件");
                        entry_icon(
                            ui,
                            EntryIcon::Pr,
                            summary.pr.is_some(),
                            if summary.pr.is_some() {
                                "関連 PR"
                            } else {
                                "PR 未紐づけ"
                            },
                        );
                        if let Some(pr) = &summary.pr {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(pr_label(pr.state, pr.number))
                                        .small()
                                        .color(p.ink2),
                                )
                                .selectable(false)
                                .truncate(),
                            );
                        }
                    });
                });
            })
            .response
        })
        .inner
        .on_hover_cursor(CursorIcon::PointingHand);
    if response.clicked() {
        actions.push(Action::Open(work.clone()));
    }
}

#[cfg(test)]
mod tests {
    use deck_api::BindingTarget;

    use super::*;

    #[test]
    fn a_card_names_who_works_on_it() {
        let now = Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap();
        let mut snapshot = crate::demo::snapshot(now);
        let BindingTarget::Work(work) = snapshot.bindings[0].target.clone() else {
            panic!("作業に紐づいていない");
        };
        let id = session_for(&snapshot, &work).unwrap().id.clone();
        let mut label = |provider, state| {
            for session in snapshot.sessions.iter_mut().filter(|s| s.id == id) {
                (session.provider, session.state) = (provider, state);
            }
            claude_label(&snapshot, &work, now).unwrap()
        };
        for (provider, state, want) in [
            (
                Provider::ClaudeCode,
                SessionState::Working,
                "Claude・作業中",
            ),
            (
                Provider::ClaudeCode,
                SessionState::Interrupted,
                "Claude・中断",
            ),
            (Provider::Codex, SessionState::Working, "Codex・作業中"),
            (
                Provider::Codex,
                SessionState::Interrupted,
                "Codex・終わらせている途中",
            ),
        ] {
            assert_eq!(label(provider, state), want);
        }
    }
}
