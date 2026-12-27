//! 正式パック（#246）の対象の判断待ちの回答欄。サービスが保存して返した提示版だけを描き、その版の ID で
//! 答える（ライブの判断待ちの行は表示に使わない）。対象でなければ従来の欄（`fallback`）を出す。
//! 古い版・版 ID なしの断りは、提示し直して見せ直す。書きかけの答えと直前のエラーの文は [`drafts`] が
//! 欄の外に持つので、見せ直しても（判断待ちの行が届き直して欄ごと作り直されても）消えない。

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, DecisionPresentation, DecisionReason,
    DecisionReasonCode, ExplainedAnswerRequest, IdempotencyKey,
};
use leptos::prelude::*;

use crate::explained::{self, Draft, Drafts, ExplainedView, Picked, Presented};
use crate::view::answer::{EditFold, edit_fold, receipt_for};
use crate::view::small::{Memo, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};
use crate::{client, snooze};

thread_local! {
    /// 書きかけの答え。アプリが開いている間ずっと持つ（画面の Owner に属さない）。
    static DRAFTS: ArcRwSignal<Drafts> = ArcRwSignal::new(Drafts::default());
}

fn drafts() -> ArcRwSignal<Drafts> {
    DRAFTS.with(Clone::clone)
}

/// 対象から外れて従来の回答欄に替わった判断待ちの、書きかけの文とエラーの文を受け取る。エラーの文は、欄が
/// 替わる前に送った答えの失敗があとから届くこともあるので、変わったら読み直せる形で渡す。
pub(super) fn hand_over(id: &AttentionId) -> Option<(String, Memo<Option<String>>)> {
    let text = drafts().try_update(|d| d.hand_over(id)).flatten()?;
    let (all, id) = (drafts(), id.clone());
    let error = memo(move |_| all.with(|d| d.read(&id, |d| d.error.clone())));
    Some((text, error))
}

/// 引き継いだあとに従来の欄で書き足した文を、欄が作り直されても残るように書き戻す。
pub(super) fn keep_text(id: &AttentionId, text: String) {
    drafts().maybe_update(|d| d.keep_text(id, text));
}

/// 従来の欄から送り直した。引き継いだエラーの文を消す。
pub(super) fn clear_error(id: &AttentionId) {
    drafts().maybe_update(|d| d.clear_error(id));
}

/// 答え終えた。書きかけを捨てる。
pub(super) fn forget(id: &AttentionId) {
    drafts().maybe_update(|d| d.forget(id));
}

/// 見せている提示版と再送用の鍵から、送る要求を作る。送るものがなければ `None`。
type BuildRequest =
    Box<dyn FnOnce(&DecisionPresentation, IdempotencyKey) -> Option<ExplainedAnswerRequest>>;

/// 判断待ち1件の書きかけを読み書きする手がかり。
#[derive(Clone, Copy)]
struct DraftOf(StoredValue<AttentionId>);

impl DraftOf {
    /// 読んで、書きかけが変わったら描き直す。
    fn track<T>(self, read: impl FnOnce(&Draft) -> T) -> T {
        self.0.with_value(|id| drafts().with(|d| d.read(id, read)))
    }

    /// 読むだけ（変わっても描き直さない）。
    fn read<T>(self, read: impl FnOnce(&Draft) -> T) -> T {
        self.0
            .with_value(|id| drafts().with_untracked(|d| d.read(id, read)))
    }

    fn edit(self, edit: impl FnOnce(&mut Draft)) {
        // 書き換える中身ごとに同じ手順が作り直されないよう、手順は1つにする（WASM の大きさ）。
        let mut edit = Some(edit);
        self.edit_dyn(&mut |draft| {
            if let Some(edit) = edit.take() {
                edit(draft);
            }
        });
    }

    fn edit_dyn(self, edit: &mut dyn FnMut(&mut Draft)) {
        let id = self.0.get_value();
        drafts().update(|d| edit(d.edit(&id)));
    }
}

/// 提示版を取り、対象なら提示版の回答欄、対象外なら `fallback` の従来の欄を出す。
///
/// `card` のときは、カード全体（種類の札・選択の札・材料不足の札・問い・期限・材料・回答欄）を同じ提示版から
/// 描く。提示版を取るまでと取得失敗のあいだは、ライブの判断待ちの行を何も描かない（ライブ表示へ戻さない）。
#[component]
pub fn ExplainedGate(
    item: AttentionItem,
    fallback: ChildrenFn,
    #[prop(optional)] card: bool,
) -> impl IntoView {
    let id = item.id.clone();
    let kind = item.kind;
    let item = StoredValue::new(item);
    let kind_label = item.with_value(|item| super::attention::display(item).kind_label);
    // 提示のやり直しのたびに増やす。増えると提示版を取り直す。
    let round = RwSignal::new(0_u32);
    let state = RwSignal::new(None::<Presented>);
    effect({
        let id = id.clone();
        move |_| {
            round.track();
            let id = id.clone();
            spawn_local(async move {
                let outcome = explained::classify(client::fetch_presentation(&id).await);
                state.try_set(Some(outcome));
            });
        }
    });
    let wrap = move |body: AnyView| -> AnyView {
        if card {
            view! { <article class="card attention-card">{body}</article> }.into_any()
        } else {
            body
        }
    };
    move || {
        match state.get() {
        None => wrap(view! { <p class="weak" role="status">"提示を取っています…"</p> }.into_any()),
        Some(Presented::Ordinary) => fallback().into_any(),
        Some(Presented::Failed(message)) => wrap(
            view! {
                <p class="notice notice-error" role="alert">{message}</p>
                <button type="button" on:click=click_fn(move |_| { state.set(None); round.update(|r| *r += 1) })>
                    "もう一度提示する"
                </button>
            }
            .into_any(),
        ),
        Some(Presented::Strict(presentation)) => wrap(
            view! {
                <ExplainedAnswer
                    item=item
                    presentation=*presentation
                    refresh=Callback::new(move |()| { state.set(None); round.update(|r| *r += 1) })
                    header=card.then(|| (kind, kind_label.clone()))
                />
            }
            .into_any(),
        ),
    }
    }
}

#[component]
fn ExplainedAnswer(
    /// 「修正して承認」を出すかだけに使う（問い・選択肢・推奨は提示版から描く）。
    item: StoredValue<AttentionItem>,
    presentation: DecisionPresentation,
    refresh: Callback<()>,
    /// カード全体を描くとき（種類・種類の名前）。提示版から種類の札と問いを描く。
    header: Option<(AttentionKind, String)>,
) -> impl IntoView {
    let view_model: ExplainedView = explained::view_of(&presentation);
    let can_edit = item.with_value(|item| explained::offers_edit(item, &view_model));
    let presentation = StoredValue::new(presentation);
    let shown = StoredValue::new(view_model.clone());
    let id = StoredValue::new(item.with_value(|item| item.id.clone()));
    let draft = DraftOf(id);
    let reason_code = draft.read(|d| d.reason_code);
    // 打つたびに知らせを読み上げ直さないよう、変わったときだけ描く。
    let error = memo(move |_| draft.track(|d| d.error.clone()));
    let done = RwSignal::new(false);

    // `content` は送る内容の印。同じ版への同じ内容の再送には同じ鍵（二重に答えない）。
    let send = move |content: String, build: BuildRequest| {
        let request = presentation.with_value(|p| {
            let mut key = None;
            draft.edit(|d| key = Some(d.key_for(&p.presentation_id, &content, client::new_key)));
            build(p, key?)
        });
        let Some(request) = request else { return };
        draft.edit(|d| {
            d.sending = true;
            d.error = None;
        });
        // 送っている間に欄が作り直されることがあるので、結果は欄の外の書きかけに書く。
        let id = id.get_value();
        super::attention::answer_started(&id, false);
        spawn_local(async move {
            let result = client::explained_answer(&id, &request).await;
            let failed = |message: String| {
                drafts().maybe_update(|d| d.fail(&id, message));
            };
            if result.is_err() {
                super::attention::answer_stopped(&id);
            }
            match result {
                Ok(item) => {
                    done.try_set(true);
                    // 書きかけもここで捨てる。
                    receipt_for(&item);
                }
                Err(failure) if explained::needs_re_presentation(&failure) => {
                    failed(
                        "提示が更新されました。内容を見直して、もう一度答えてください。書いた文は残してあります。"
                            .to_owned(),
                    );
                    refresh.try_run(());
                }
                Err(failure) => failed(failure.to_string()),
            }
        });
    };

    let locked = move || draft.track(|d| d.sending) || done.get();
    let selected = move |d: &Draft| shown.with_value(|view| d.selected_keys(view));
    let options = view_model
        .options
        .iter()
        .map(|option| {
            let key = option.key.clone();
            let label = option.label.clone();
            let mark = if option.recommended {
                "（推奨）"
            } else {
                ""
            };
            let option = option.clone();
            let is_on = {
                let key = key.clone();
                move || {
                    shown.with_value(|view| draft.track(|d| d.selected_keys(view).contains(&key)))
                }
            };
            view! {
                <button
                    type="button"
                    class="choice"
                    data-key=key
                    aria-pressed=move || is_on().to_string()
                    disabled=locked
                    on:click=click_fn(move |_| {
                        shown.with_value(|view| draft.edit(|d| d.toggle(&option, view)));
                    })
                >
                    {format!("{label}{mark}")}
                </button>
            }
        })
        .collect_view();
    let details = [
        ("リスク", view_model.risk.clone()),
        ("戻し方", view_model.reversibility.clone()),
        ("推奨の根拠", view_model.recommendation_basis.clone()),
        ("前提", view_model.premise.clone()),
    ]
    .into_iter()
    .filter_map(|(name, value)| {
        value.map(|value| view! { <p class="weak"><strong>{name}"："</strong>{value}</p> })
    })
    .collect_view();
    let materials = view_model
        .materials
        .iter()
        .map(|m| {
            view! {
                <li>{format!("{}（{}・{}・{}）：{}", m.kind, m.origin, m.version, m.status, m.excerpt)}</li>
            }
        })
        .collect_view();
    let deadline = view_model.deadline.map(|at| {
        view! { <p class="weak"><strong>"期限："</strong>{snooze::when_label(at, now(), utc_offset_secs())}</p> }
    });
    let head = header.map(|(kind, label)| {
        let choice = (!view_model.options.is_empty()).then(|| {
            view! { <span class="chip">{if view_model.multi_select { "複数選択" } else { "1つ選択" }}</span> }
        });
        view! {
            <div class="attention-kind">
                <span class="kind-name">{label}</span>
                {choice}
            </div>
            {super::attention::ask_view(kind, view_model.ask.clone(), "attention-ask")}
        }
    });
    let missing = (!view_model.missing.is_empty())
        .then(|| view! { <p class="weak">{format!("材料が足りない項目：{}", view_model.missing.join("、"))}</p> });
    let edit = can_edit.then(|| {
        edit_view(
            draft,
            shown,
            Signal::derive(locked),
            Callback::new(move |(option_key, edits): (String, String)| {
                send(
                    format!("edit:{option_key}:{}", edits.trim()),
                    Box::new(move |p, key| explained::edited_request(p, &option_key, &edits, key)),
                );
            }),
        )
    });

    view! {
        <div class="answer-explained" data-presentation=view_model.presentation_id.clone()>
            {head.is_none().then(|| {
                let kind = item.with_value(|item| item.kind);
                super::attention::ask_view(kind, view_model.ask.clone(), "attention-ask")
            })}
            {head}
            {deadline}
            {details}
            {missing}
            <ul class="materials">{materials}</ul>
            <div class="choices">{options}</div>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || locked() || draft.track(selected).is_empty()
                    on:click=click_fn(move |_| {
                        let keys = draft.read(selected);
                        send(
                            format!("choice:{}", keys.join(",")),
                            Box::new(move |p, key| explained::choice_request(p, &keys, None, key)),
                        );
                    })
                >
                    "この案で回答する"
                </button>
            </div>
            {edit}
            <textarea
                class="draft-text"
                rows="3"
                placeholder="文章で答える"
                aria-label="文章で答える"
                prop:value=move || draft.track(|d| d.text.clone())
                on:input=change_fn(move |ev| {
                    draft.edit(|d| d.text = event_target_value(&ev));
                })
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    disabled=move || locked() || draft.track(|d| d.text.trim().is_empty())
                    on:click=click_fn(move |_| {
                        let body = draft.read(|d| d.text.clone());
                        send(
                            format!("text:{}", body.trim()),
                            Box::new(move |p, key| explained::text_request(p, &body, key)),
                        );
                    })
                >
                    "文章で回答する"
                </button>
            </div>
            <div class="answer-dismiss">
                <select
                    aria-label="見送る理由"
                    on:change=change_fn(move |ev| {
                        let picked = event_target_value(&ev);
                        if let Some((code, ..)) = REASONS.iter().find(|(_, value, _)| *value == picked) {
                            draft.edit(|d| d.reason_code = *code);
                        }
                    })
                >
                    {REASONS
                        .iter()
                        .map(|(code, value, label)| view! {
                            <option value=*value selected=*code == reason_code>{*label}</option>
                        })
                        .collect_view()}
                </select>
                <input
                    type="text"
                    aria-label="見送る理由の説明"
                    prop:value=move || draft.track(|d| d.reason_text.clone())
                    on:input=change_fn(move |ev| {
                        draft.edit(|d| d.reason_text = event_target_value(&ev));
                    })
                />
                <button
                    type="button"
                    disabled=locked
                    on:click=click_fn(move |_| {
                        let note = draft.read(|d| d.reason_text.clone());
                        let reason = DecisionReason {
                            code: draft.read(|d| d.reason_code),
                            text: (!note.trim().is_empty()).then(|| note.trim().to_owned()),
                        };
                        send(
                            format!("dismiss:{:?}:{}", reason.code, note.trim()),
                            Box::new(move |p, key| explained::dismiss_request(p, reason, key)),
                        );
                    })
                >
                    "見送る"
                </button>
            </div>
            {move || done.get().then(|| view! { <p class="hint" role="status">"回答しました。"</p> })}
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </div>
    }
}

/// 見送る理由の選択肢：コード、値、名前。
const REASONS: [(DecisionReasonCode, &str, &str); 5] = [
    (
        DecisionReasonCode::InsufficientEvidence,
        "insufficient_evidence",
        "根拠不足",
    ),
    (
        DecisionReasonCode::RiskTooHigh,
        "risk_too_high",
        "リスク過大",
    ),
    (
        DecisionReasonCode::LowPriority,
        "low_priority",
        "優先度不足",
    ),
    (
        DecisionReasonCode::Undisclosed,
        "undisclosed",
        "理由は非開示",
    ),
    (DecisionReasonCode::Other, "other", "その他（説明を書く）"),
];

/// 修正して承認：提示版の案を選び、直してほしいことを添えて送る。折りたたみは従来の回答欄と同じもの。
fn edit_view(
    draft: DraftOf,
    shown: StoredValue<ExplainedView>,
    locked: Signal<bool>,
    send: Callback<(String, String)>,
) -> AnyView {
    // 直す案の位置。取り直して選んだ案がなくなっていれば `None`。
    let picked = Signal::derive(move || {
        shown.with_value(|view| {
            let key = draft.track(|d| d.edit_target(view).map(|option| option.key.clone()))?;
            (0_u32..)
                .zip(&view.options)
                .find_map(|(index, option)| (option.key == key).then_some(index))
        })
    });
    edit_fold(EditFold {
        labels: shown.with_value(|view| view.options.iter().map(|o| o.label.clone()).collect()),
        // 書きかけがあれば、見せ直したあとも開いておく。
        open: draft.read(|d| !d.edits.trim().is_empty()),
        picked,
        pick: Callback::new(move |index: u32| {
            let picked = shown.with_value(|view| view.options.get(index as usize).map(Picked::of));
            draft.edit(|d| d.edit_pick = picked);
        }),
        edits: Signal::derive(move || draft.track(|d| d.edits.clone())),
        write: Callback::new(move |text: String| {
            shown.with_value(|view| draft.edit(|d| d.write_edits(text, view)));
        }),
        locked,
        send: Callback::new(move |()| {
            let target = shown.with_value(|view| {
                draft.read(|d| {
                    d.edit_target(view)
                        .map(|o| (o.key.clone(), d.edits.clone()))
                })
            });
            if let Some(target) = target {
                send.try_run(target);
            }
        }),
    })
}
