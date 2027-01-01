//! 判断待ちへの回答。左で選び、右で答える。会話の画面は Web に作らない。

use deck_api::{
    AllowAnswer, AttentionAnswer, AttentionId, AttentionItem, AttentionKind, ChoiceAnswer,
    DenyAnswer, DismissAnswer, StateSnapshot, TextAnswer, Timestamp,
};
use egui::{Align, CursorIcon, Layout, RichText, Sense, Stroke, TextEdit, Ui, UiBuilder};

use super::theme::{Tone, palette};
use super::tokens::{space, text, width};
use super::widgets::{ago, card, chip, column_heading, notice, plate, primary_button, weak};
use super::{Action, Draft, ViewState};
use crate::model::Model;

const TWO_COLUMNS: f32 = 760.0;
const LIST_WIDTH: f32 = width::LIST;

pub fn kind_name(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Permission => "権限の確認",
        AttentionKind::Decision => "決めてほしいこと",
        AttentionKind::Question => "質問",
        AttentionKind::ReviewRequest => "レビューの依頼",
        AttentionKind::Blocked => "止まっていること",
    }
}

/// どの作業の判断待ちか（企画名と Issue 番号）。
fn origin(snapshot: &StateSnapshot, item: &AttentionItem) -> String {
    let Some(work) = &item.work else {
        return String::new();
    };
    let project = snapshot
        .projects
        .iter()
        .find(|project| project.id == work.project)
        .map_or(work.project.0.as_str(), |project| &project.name);
    format!("・{project} #{}", work.issue.0)
}

pub fn show(
    ui: &mut Ui,
    model: &Model,
    state: &mut ViewState,
    now: Timestamp,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    if let Some(ask) = &model.last_answered {
        notice(ui, &format!("回答を送りました：{ask}"), p.green, p.green_bg);
    }
    let Some(snapshot) = &model.snapshot else {
        return;
    };
    if snapshot.attention.is_empty() {
        ui.label("判断待ちはありません。");
        return;
    }
    // 最初に開いたときだけ先頭を選ぶ。選んでいたものが閉じたあとは自動で次を選ばない。
    // 次が権限の確認だと、二度押しで意図せず許可してしまうためである。
    let selected: AttentionId = state
        .attention
        .get_or_insert_with(|| snapshot.attention[0].id.clone())
        .clone();
    let item = snapshot.attention.iter().find(|a| a.id == selected);

    let list = |ui: &mut Ui, actions: &mut Vec<Action>| {
        let tone = Tone::waiting(p);
        column_heading(ui, "判断待ち", snapshot.attention.len(), tone);
        for entry in &snapshot.attention {
            let frame = if entry.id == selected {
                plate(tone, 1.0, 12).stroke(Stroke::new(2.0, tone.accent))
            } else {
                plate(tone, 0.45, 12)
            };
            let response = ui
                .push_id(&entry.id, |ui| {
                    ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
                        frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            weak(
                                ui,
                                format!(
                                    "{}{}・{}",
                                    kind_name(entry.kind),
                                    origin(snapshot, entry),
                                    ago(entry.created_at, now)
                                ),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&entry.ask).size(text::MD).color(p.ink),
                                )
                                .selectable(false)
                                .wrap(),
                            );
                        });
                    })
                    .response
                })
                .inner
                .on_hover_cursor(CursorIcon::PointingHand);
            if response.clicked() {
                actions.push(Action::SelectAttention(entry.id.clone()));
            }
        }
    };

    if ui.available_width() >= TWO_COLUMNS {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            ui.allocate_ui_with_layout(
                egui::vec2(LIST_WIDTH, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(LIST_WIDTH);
                    list(ui, actions);
                },
            );
            ui.vertical(|ui| {
                ui.set_max_width(580.0);
                detail(ui, model, state, item, actions);
            });
        });
    } else {
        list(ui, actions);
        ui.add_space(space::S4);
        detail(ui, model, state, item, actions);
    }
}

fn detail(
    ui: &mut Ui,
    model: &Model,
    state: &mut ViewState,
    item: Option<&AttentionItem>,
    actions: &mut Vec<Action>,
) {
    match item {
        Some(item) => {
            let draft = state.drafts.entry(item.id.clone()).or_default();
            answer_panel(ui, model, draft, item, actions);
        }
        None => weak(ui, "次の判断待ちを一覧から選んでください。"),
    }
}

/// 右寄せの1行。高さは部品の分だけにする。
fn right_aligned_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let size = egui::vec2(ui.available_width(), 32.0);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), add);
}

fn answer_panel(
    ui: &mut Ui,
    model: &Model,
    draft: &mut Draft,
    item: &AttentionItem,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    let slot = model.answers.get(&item.id);
    let sending = slot.is_some_and(|s| s.request.is_some());
    let enabled = !sending && !model.is_offline();
    let send = |actions: &mut Vec<Action>, answer| {
        actions.push(Action::Answer(item.id.clone(), answer));
    };
    card(p)
        .stroke(Stroke::new(
            1.5,
            Tone::waiting(p).accent.gamma_multiply(0.85),
        ))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(kind_name(item.kind))
                        .size(text::LG)
                        .color(Tone::waiting(p).accent),
                );
                if !item.options.is_empty() {
                    chip(
                        ui,
                        if item.multi_select {
                            "複数選択"
                        } else {
                            "1つ選択"
                        },
                    );
                }
            });
            ui.add(egui::Label::new(RichText::new(&item.ask).size(text::MD).color(p.ink)).wrap());
            ui.add_space(space::S2);

            if item.kind == AttentionKind::Permission {
                permission(ui, draft, item, enabled, actions);
            } else {
                let use_text = item.options.is_empty() || draft.text_mode;
                if use_text {
                    ui.add(
                        TextEdit::multiline(&mut draft.text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(3)
                            .hint_text("回答を書く"),
                    );
                } else {
                    options(ui, draft, item);
                }
                ui.add_space(space::S3);
                right_aligned_row(ui, |ui| {
                    if use_text {
                        let ready = enabled && !draft.text.trim().is_empty();
                        if primary_button(ui, ready, "回答を送る").clicked() {
                            send(
                                actions,
                                AttentionAnswer::Text(TextAnswer {
                                    text: draft.text.trim().to_owned(),
                                }),
                            );
                        }
                    } else {
                        let ready = enabled && !draft.choices.is_empty();
                        let label = if draft.choices.iter().copied().eq(item.recommended) {
                            "この案で回答"
                        } else {
                            "回答を送る"
                        };
                        if primary_button(ui, ready, label).clicked() {
                            send(
                                actions,
                                AttentionAnswer::Choice(ChoiceAnswer {
                                    indexes: draft.choices.iter().copied().collect(),
                                    edits: None,
                                    reason: None,
                                }),
                            );
                        }
                    }
                    if !item.options.is_empty() {
                        let toggle = if draft.text_mode {
                            "選択肢に戻る"
                        } else {
                            "文章で答える"
                        };
                        if ui.button(toggle).clicked() {
                            draft.text_mode = !draft.text_mode;
                        }
                    }
                    if matches!(
                        item.kind,
                        AttentionKind::ReviewRequest | AttentionKind::Blocked
                    ) && ui
                        .add_enabled(enabled, egui::Button::new("取り下げる"))
                        .clicked()
                    {
                        send(
                            actions,
                            AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
                        );
                    }
                });
            }
            if sending {
                weak(ui, "送信中…");
            }
            if model.is_offline() {
                weak(ui, "オフラインのため、回答は送れません。");
            }
            if let Some(error) = slot.and_then(|s| s.error.as_deref()) {
                notice(ui, &format!("送れませんでした：{error}"), p.red, p.red_bg);
            }
        });
    weak(ui, "会話の続きは iPhone か Mac のアプリで行います。");
}

fn options(ui: &mut Ui, draft: &mut Draft, item: &AttentionItem) {
    let p = palette(ui);
    if draft.choices.is_empty()
        && !draft.touched
        && let Some(recommended) = item.recommended
    {
        draft.choices.insert(recommended);
    }
    for (index, option) in (0u32..).zip(&item.options) {
        let on = draft.choices.contains(&index);
        let (stroke, fill) = if on {
            (Stroke::new(2.0, p.green), p.green_bg)
        } else {
            (Stroke::new(1.0, p.line2), p.bg)
        };
        let response = ui
            .push_id(index, |ui| {
                ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
                    card(p).fill(fill).stroke(stroke).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
                            let radius = if item.multi_select { 3.0 } else { 7.0 };
                            ui.painter().rect_stroke(
                                rect,
                                radius,
                                Stroke::new(1.5, if on { p.ink } else { p.line2 }),
                                egui::StrokeKind::Inside,
                            );
                            if on {
                                ui.painter()
                                    .rect_filled(rect.shrink(3.5), radius - 2.0, p.ink);
                            }
                            ui.add(egui::Label::new(option).selectable(false).wrap());
                            if item.recommended == Some(index) {
                                chip(ui, "推奨");
                            }
                        });
                    });
                })
                .response
            })
            .inner
            .on_hover_cursor(CursorIcon::PointingHand);
        if response.clicked() {
            draft.touched = true;
            if item.multi_select {
                if !draft.choices.remove(&index) {
                    draft.choices.insert(index);
                }
            } else {
                draft.choices = [index].into();
            }
        }
    }
}

fn permission(
    ui: &mut Ui,
    draft: &mut Draft,
    item: &AttentionItem,
    enabled: bool,
    actions: &mut Vec<Action>,
) {
    let p = palette(ui);
    // 中身を全部見せられないときは、Web からは許可できないようにする。
    let mut complete = false;
    if let Some(request) = &item.permission {
        complete = request.truncation.is_none();
        weak(ui, format!("ツール：{}", request.tool_name));
        egui::Frame::new()
            .fill(p.fill)
            .corner_radius(6)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(&request.input_preview).monospace()).wrap());
            });
        if let Some(path) = &request.blocked_path {
            weak(ui, format!("止められたパス：{path}"));
        }
        if !complete {
            notice(
                ui,
                if request.block_id.is_some() {
                    "内容が省略されているので、ここでは許可できません。アプリで全文を確かめてください。"
                } else {
                    "内容が省略されていて全文を取れないため、許可できません。"
                },
                p.amber,
                p.amber_bg,
            );
        }
    }
    // 「以後も許可」は出さない。足される規則が API に載らず、利用者が範囲を確かめられないためである。
    ui.add(
        TextEdit::singleline(&mut draft.text)
            .desired_width(f32::INFINITY)
            .hint_text("拒否する理由（Agent に返します）"),
    );
    ui.add_space(space::S3);
    right_aligned_row(ui, |ui| {
        // 許可はポインター（クリックかタップ）だけで送る。理由の欄から Tab、Enter と押して
        // 拒否のつもりで許可しないように、キーボードでは送らない。
        if primary_button(ui, enabled && complete, "許可").clicked_by(egui::PointerButton::Primary)
        {
            actions.push(Action::Answer(
                item.id.clone(),
                AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: None,
                    edited_risk: None,
                }),
            ));
        }
        if ui
            .add_enabled(
                enabled,
                egui::Button::new("拒否").min_size(egui::vec2(100.0, 32.0)),
            )
            .clicked()
        {
            let reason = draft.text.trim();
            actions.push(Action::Answer(
                item.id.clone(),
                AttentionAnswer::Deny(DenyAnswer {
                    message: if reason.is_empty() {
                        "Web の画面で拒否しました".to_owned()
                    } else {
                        reason.to_owned()
                    },
                }),
            ));
        }
    });
}
