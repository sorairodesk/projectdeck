//! 正式パック（#246）の対象の判断待ちの回答欄。サービスが保存して返した提示版だけを描き、その版の ID で
//! 答える（ライブの判断待ちの行は表示に使わない）。対象でなければ従来の欄（`fallback`）を出す。
//! 古い版・版 ID なしの断りは、提示し直して見せ直す。書きかけの答えと直前のエラーの文は [`drafts`] が
//! 欄の外に持つので、見せ直しても（判断待ちの行が届き直して欄ごと作り直されても）消えない。

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, DecisionPresentation, DecisionReason,
    DecisionReasonCode, ExplainedAnswerRequest, IdempotencyKey,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::explained::{self, Draft, Drafts, ExplainedView, HandedOver, Picked, Presented};
use crate::view::time::{now, utc_offset_secs};
use crate::{client, snooze, view::answer::receipt_for};

thread_local! {
    /// 書きかけの答え。アプリが開いている間ずっと持つ（画面の Owner に属さない）。
    static DRAFTS: ArcRwSignal<Drafts> = ArcRwSignal::new(Drafts::default());
}

fn drafts() -> ArcRwSignal<Drafts> {
    DRAFTS.with(Clone::clone)
}

/// 対象から外れて従来の回答欄に替わった判断待ちの、書きかけの文とエラーの文を受け取る。
pub(super) fn hand_over(id: &AttentionId) -> Option<HandedOver> {
    drafts().try_update(|d| d.hand_over(id)).flatten()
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
    /// 読んで、変わったら描き直す。ほかの判断待ちや、ほかの欄の変更では描き直さない。
    fn memo<T: Clone + PartialEq + Send + Sync + 'static>(
        self,
        read: impl Fn(&Draft) -> T + Send + Sync + 'static,
    ) -> Memo<T> {
        let id = self.0.get_value();
        let all = drafts();
        Memo::new(move |_| all.with(|d| d.read(&id, &read)))
    }

    fn read<T>(self, read: impl FnOnce(&Draft) -> T) -> T {
        self.0
            .with_value(|id| drafts().with_untracked(|d| d.read(id, read)))
    }

    fn edit<T>(self, edit: impl FnOnce(&mut Draft) -> T) -> Option<T> {
        let id = self.0.get_value();
        drafts().try_update(|d| d.edit(&id, edit))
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
    Effect::new({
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
                <button type="button" on:click=move |_| { state.set(None); round.update(|r| *r += 1) }>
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
    let selected = draft.memo(move |d| {
        shown
            .try_with_value(|view| d.selected_keys(view))
            .unwrap_or_default()
    });
    let text = draft.memo(|d| d.text.clone());
    let reason_text = draft.memo(|d| d.reason_text.clone());
    let reason_code = draft.read(|d| d.reason_code);
    let busy = draft.memo(|d| d.sending);
    let error = draft.memo(|d| d.error.clone());
    let done = RwSignal::new(false);

    // `content` は送る内容の印。同じ版への同じ内容の再送には同じ鍵（二重に答えない）。
    let send = move |content: String, build: BuildRequest| {
        let request = presentation.with_value(|p| {
            let key = draft.edit(|d| d.key_for(&p.presentation_id, &content, client::new_key))?;
            build(p, key)
        });
        let Some(request) = request else { return };
        draft.edit(|d| {
            d.sending = true;
            d.error = None;
        });
        // 送っている間に欄が作り直されることがあるので、結果は欄の外の書きかけに書く。
        let id = id.get_value();
        spawn_local(async move {
            let result = client::explained_answer(&id, &request).await;
            let failed = |message: String| {
                drafts().update(|d| {
                    d.edit(&id, |d| {
                        d.sending = false;
                        d.error = Some(message);
                    });
                });
            };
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
                move || selected.with(|s| s.contains(&key))
            };
            view! {
                <button
                    type="button"
                    class="choice"
                    data-key=key
                    aria-pressed=move || is_on().to_string()
                    disabled=move || busy.get() || done.get()
                    on:click=move |_| {
                        shown.with_value(|view| draft.edit(|d| d.toggle(&option, view)));
                    }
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
    let locked = move || busy.get() || done.get();
    let edit = can_edit.then(|| {
        edit_view(
            draft,
            shown,
            locked,
            move |option_key: String, edits: String| {
                send(
                    format!("edit:{option_key}:{}", edits.trim()),
                    Box::new(move |p, key| explained::edited_request(p, &option_key, &edits, key)),
                );
            },
        )
    });

    view! {
        <div class="answer-explained" data-presentation=view_model.presentation_id.clone()>
            {head.is_none().then(|| view! { <p class="ask">{view_model.ask.clone()}</p> })}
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
                    disabled=move || locked() || selected.with(Vec::is_empty)
                    on:click=move |_| {
                        let keys = selected.get_untracked();
                        send(
                            format!("choice:{}", keys.join(",")),
                            Box::new(move |p, key| explained::choice_request(p, &keys, None, key)),
                        );
                    }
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
                prop:value=move || text.get()
                on:input=move |ev| {
                    draft.edit(|d| d.text = event_target_value(&ev));
                }
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    disabled=move || locked() || text.with(|t| t.trim().is_empty())
                    on:click=move |_| {
                        let body = text.get_untracked();
                        send(
                            format!("text:{}", body.trim()),
                            Box::new(move |p, key| explained::text_request(p, &body, key)),
                        );
                    }
                >
                    "文章で回答する"
                </button>
            </div>
            <div class="answer-dismiss">
                <select
                    aria-label="見送る理由"
                    on:change=move |ev| {
                        let picked = event_target_value(&ev);
                        if let Some((code, ..)) = REASONS.iter().find(|(_, value, _)| *value == picked) {
                            draft.edit(|d| d.reason_code = *code);
                        }
                    }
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
                    prop:value=move || reason_text.get()
                    on:input=move |ev| {
                        draft.edit(|d| d.reason_text = event_target_value(&ev));
                    }
                />
                <button
                    type="button"
                    disabled=locked
                    on:click=move |_| {
                        let note = reason_text.get_untracked();
                        let reason = DecisionReason {
                            code: draft.read(|d| d.reason_code),
                            text: (!note.trim().is_empty()).then(|| note.trim().to_owned()),
                        };
                        send(
                            format!("dismiss:{:?}:{}", reason.code, note.trim()),
                            Box::new(move |p, key| explained::dismiss_request(p, reason, key)),
                        );
                    }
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

/// 修正して承認：提示版の案を選び、直してほしいことを添えて送る。見た目と文は従来の回答欄
/// （`view::answer` の「修正して承認する」）と同じにする。
fn edit_view(
    draft: DraftOf,
    shown: StoredValue<ExplainedView>,
    locked: impl Fn() -> bool + Copy + Send + Sync + 'static,
    send: impl Fn(String, String) + Send + Sync + 'static,
) -> AnyView {
    // 直す案（キーと名前）。取り直して選んだ案がなくなっていれば `None`。
    let target = draft.memo(move |d| {
        shown
            .try_with_value(|view| d.edit_target(view).map(Picked::of))
            .flatten()
    });
    let edits = draft.memo(|d| d.edits.clone());
    // 書きかけがあれば、見せ直したあとも開いておく。
    let open = draft.read(|d| !d.edits.trim().is_empty());
    let options = shown.with_value(|view| view.options.clone());
    view! {
        <details class="fold answer-edit" data-ui="answer-edit" open=open>
            <summary>"修正して承認する"</summary>
            <p class="weak">"案を選び、直してほしいことを添えて答えます。相手は出し直さずに、選んだ案をそのとおり直して進めます。"</p>
            <select
                aria-label="直す案"
                prop:value=move || target.get().map(|picked| picked.key).unwrap_or_default()
                on:change=move |ev| {
                    let key = event_target_value(&ev);
                    let picked = shown.with_value(|view| {
                        view.options.iter().find(|option| option.key == key).map(Picked::of)
                    });
                    if picked.is_some() {
                        draft.edit(|d| d.edit_pick = picked);
                    }
                }
            >
                {move || target.with(Option::is_none).then(|| view! {
                    <option value="" selected=true disabled=true>"案を選び直してください"</option>
                })}
                {options
                    .into_iter()
                    .map(|option| {
                        let key = option.key.clone();
                        let on = move || target.with(|t| t.as_ref().is_some_and(|t| t.key == key));
                        view! { <option value=option.key selected=on>{option.label}</option> }
                    })
                    .collect_view()}
            </select>
            <textarea
                class="draft-text"
                rows="3"
                placeholder="直してほしいこと（例：題を短くする）"
                aria-label="直してほしいこと"
                prop:value=move || edits.get()
                on:input=move |ev| {
                    let text = event_target_value(&ev);
                    shown.with_value(|view| draft.edit(|d| d.write_edits(text, view)));
                }
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || {
                        locked() || target.with(Option::is_none) || edits.with(|t| t.trim().is_empty())
                    }
                    on:click=move |_| {
                        if let Some(picked) = target.get_untracked() {
                            send(picked.key, edits.get_untracked());
                        }
                    }
                >
                    {move || match target.get() {
                        Some(picked) => format!("「{}」に直してほしいことを添えて回答", picked.label),
                        None => "案を選び直してください".to_owned(),
                    }}
                </button>
            </div>
        </details>
    }
    .into_any()
}
