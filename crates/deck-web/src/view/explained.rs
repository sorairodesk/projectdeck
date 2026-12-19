//! 正式パック（#246）の対象の判断待ちの回答欄。サービスが保存して返した提示版だけを描き、その版の ID で
//! 答える（ライブの判断待ちの行は表示に使わない）。対象でなければ従来の欄（`fallback`）を出す。
//! 古い版・版 ID なしの断りは、提示し直して見せ直す。

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, DecisionPresentation, DecisionReason,
    DecisionReasonCode,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::explained::{self, ExplainedView, Presented};
use crate::view::time::{now, utc_offset_secs};
use crate::{client, snooze, view::answer::receipt_for};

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
    let kind_label = super::attention::display(&item).kind_label;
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
                    id=id.clone()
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
    id: AttentionId,
    presentation: DecisionPresentation,
    refresh: Callback<()>,
    /// カード全体を描くとき（種類・種類の名前）。提示版から種類の札と問いを描く。
    header: Option<(AttentionKind, String)>,
) -> impl IntoView {
    let view_model: ExplainedView = explained::view_of(&presentation);
    let presentation = StoredValue::new(presentation);
    let selected = RwSignal::new(Vec::<String>::new());
    let text = RwSignal::new(String::new());
    let reason_text = RwSignal::new(String::new());
    let reason_code = RwSignal::new(DecisionReasonCode::InsufficientEvidence);
    let busy = RwSignal::new(false);
    let done = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 同じ内容の再送には同じ鍵（二重に答えない）。内容が変わったら新しい鍵。
    let sent = StoredValue::new(None::<(String, deck_api::IdempotencyKey)>);
    let id = StoredValue::new(id);

    let send = move |request: Option<deck_api::ExplainedAnswerRequest>| {
        let Some(request) = request else { return };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match client::explained_answer(&id.get_value(), &request).await {
                Ok(item) => {
                    receipt_for(&item);
                    done.try_set(true);
                }
                Err(failure) if explained::needs_re_presentation(&failure) => {
                    error.try_set(Some(
                        "提示が更新されました。内容を見直して、もう一度答えてください。".to_owned(),
                    ));
                    refresh.run(());
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };
    let key_for = move |label: String| {
        sent.try_update_value(|slot| match slot {
            Some((previous, key)) if *previous == label => key.clone(),
            _ => {
                let key = client::new_key();
                *slot = Some((label, key.clone()));
                key
            }
        })
        .unwrap_or_else(client::new_key)
    };

    let multi = view_model.multi_select;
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
            let pick_key = key.clone();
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
                    on:click=move |_| selected.update(|s| {
                        if s.contains(&pick_key) {
                            s.retain(|k| k != &pick_key);
                        } else if multi {
                            s.push(pick_key.clone());
                        } else {
                            *s = vec![pick_key.clone()];
                        }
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
    let locked = move || busy.get() || done.get();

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
                        let key = key_for(format!("choice:{}", keys.join(",")));
                        send(presentation.with_value(|p| explained::choice_request(p, &keys, None, key)))
                    }
                >
                    "この案で回答する"
                </button>
            </div>
            <textarea
                class="draft-text"
                rows="3"
                placeholder="文章で答える"
                aria-label="文章で答える"
                prop:value=move || text.get()
                on:input=move |ev| text.set(event_target_value(&ev))
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    disabled=move || locked() || text.with(|t| t.trim().is_empty())
                    on:click=move |_| {
                        let body = text.get_untracked();
                        let key = key_for(format!("text:{}", body.trim()));
                        send(presentation.with_value(|p| explained::text_request(p, &body, key)))
                    }
                >
                    "文章で回答する"
                </button>
            </div>
            <div class="answer-dismiss">
                <select
                    aria-label="見送る理由"
                    on:change=move |ev| reason_code.set(match event_target_value(&ev).as_str() {
                        "risk_too_high" => DecisionReasonCode::RiskTooHigh,
                        "low_priority" => DecisionReasonCode::LowPriority,
                        "other" => DecisionReasonCode::Other,
                        "undisclosed" => DecisionReasonCode::Undisclosed,
                        _ => DecisionReasonCode::InsufficientEvidence,
                    })
                >
                    <option value="insufficient_evidence">"根拠不足"</option>
                    <option value="risk_too_high">"リスク過大"</option>
                    <option value="low_priority">"優先度不足"</option>
                    <option value="undisclosed">"理由は非開示"</option>
                    <option value="other">"その他（説明を書く）"</option>
                </select>
                <input
                    type="text"
                    aria-label="見送る理由の説明"
                    prop:value=move || reason_text.get()
                    on:input=move |ev| reason_text.set(event_target_value(&ev))
                />
                <button
                    type="button"
                    disabled=locked
                    on:click=move |_| {
                        let note = reason_text.get_untracked();
                        let reason = DecisionReason {
                            code: reason_code.get_untracked(),
                            text: (!note.trim().is_empty()).then(|| note.trim().to_owned()),
                        };
                        let key = key_for(format!("dismiss:{:?}:{}", reason.code, note.trim()));
                        send(presentation.with_value(|p| explained::dismiss_request(p, reason, key)))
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
