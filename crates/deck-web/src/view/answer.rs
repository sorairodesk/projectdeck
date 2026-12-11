//! 判断待ち1件の中身と、回答の欄。渡した判断待ちだけで動くので、一覧の外の画面にも置ける。
//!
//! 閉じた判断待ちは出来事で一覧から消える。ここは送るだけで、手元の状態は書き換えない。

use deck_api::{
    AllowAnswer, AnswerRequest, AttentionAnswer, AttentionId, AttentionItem, AttentionKind,
    ChoiceAnswer, DenyAnswer, DismissAnswer, PermissionRequest, TextAnswer,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::answer::{self, SentAnswer};
use crate::client;

/// 送信の状態。送っている間と、答え終えたあとは、ボタンを押せない。
#[derive(Clone, Copy)]
struct Sending {
    id: StoredValue<AttentionId>,
    sent: StoredValue<SentAnswer>,
    busy: RwSignal<bool>,
    done: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl Sending {
    fn locked(self) -> bool {
        self.busy.get() || self.done.get()
    }

    fn send(self, answer: AttentionAnswer) {
        let Some(idempotency_key) = self
            .sent
            .try_update_value(|sent| sent.key_for(&answer, client::new_key))
        else {
            return;
        };
        let request = AnswerRequest {
            answer,
            idempotency_key,
        };
        let id = self.id.get_value();
        self.busy.set(true);
        self.error.set(None);
        spawn_local(async move {
            // 送っている間に画面から消えることがある（出来事が先に届いた場合）。
            match client::answer_attention(&id, &request).await {
                Ok(_) => drop(self.done.try_set(true)),
                Err(failure) => drop(self.error.try_set(Some(failure.to_string()))),
            }
            self.busy.try_set(false);
        });
    }
}

#[component]
pub fn AnswerPanel(item: AttentionItem) -> impl IntoView {
    let sending = Sending {
        id: StoredValue::new(item.id.clone()),
        sent: StoredValue::new(SentAnswer::default()),
        busy: RwSignal::new(false),
        done: RwSignal::new(false),
        error: RwSignal::new(None),
    };
    let body = match &item.permission {
        Some(request) if item.kind == AttentionKind::Permission => {
            view! { <PermissionAnswer item=item.clone() request=request.clone() sending=sending /> }
                .into_any()
        }
        _ => view! { <ReplyAnswer item=item sending=sending /> }.into_any(),
    };
    view! {
        <div class="answer">
            {body}
            {move || sending.done.get().then(|| view! { <p class="hint" role="status">"回答しました。"</p> })}
            {move || sending.error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </div>
    }
}

/// 権限の確認。内容がすべて出ているときだけ許可できる。
#[component]
fn PermissionAnswer(
    item: AttentionItem,
    request: PermissionRequest,
    sending: Sending,
) -> impl IntoView {
    let full = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    let remember = RwSignal::new(false);
    let reason = RwSignal::new(String::new());

    let can_remember = item.display.as_ref().is_some_and(|d| d.can_remember);
    let shown = item
        .display
        .and_then(|display| display.permission_input)
        .unwrap_or_else(|| request.input_preview.clone());
    let source = StoredValue::new(item.session.zip(request.block_id.clone()));
    let tool = format!("ツール：{}", request.tool_name);
    let blocked = request
        .blocked_path
        .as_ref()
        .map(|path| format!("止められたパス：{path}"));
    let request = StoredValue::new(request);
    let allowed = Memo::new(move |_| {
        full.with(|full| request.with_value(|r| answer::can_allow(r, full.as_deref())))
    });

    let load = move |_| {
        let Some((session, block)) = source.get_value() else {
            return;
        };
        loading.set(true);
        sending.error.set(None);
        spawn_local(async move {
            match client::fetch_block(&session, &block).await {
                // 応答を待つ間に画面を移っていたら、片付いた値は読まない（下の枝へ進み、`try_set` は何もしない）。
                Ok(body)
                    if request.try_with_value(|r| r.is_full_input(&body.text)) == Some(true) =>
                {
                    drop(full.try_set(Some(body.text)));
                }
                Ok(_) => drop(
                    sending
                        .error
                        .try_set(Some("全文が取れませんでした。".into())),
                ),
                Err(failure) => drop(sending.error.try_set(Some(failure.to_string()))),
            }
            loading.try_set(false);
        });
    };

    view! {
        <p class="weak">{tool}</p>
        <pre class="preview">{move || full.get().unwrap_or_else(|| shown.clone())}</pre>
        {blocked.map(|text| view! { <p class="weak">{text}</p> })}
        {move || {
            (!allowed.get()).then(|| {
                if source.with_value(Option::is_some) {
                    view! {
                        <p class="notice notice-amber">"内容が省略されています。全文を読み込むと許可できます。"</p>
                        <div class="actions">
                            <button type="button" disabled=move || loading.get() on:click=load>
                                "全文を読み込む"
                            </button>
                        </div>
                    }
                    .into_any()
                } else {
                    view! {
                        <p class="notice notice-amber">
                            "内容が省略されていて全文を取れないため、ここでは許可できません。"
                        </p>
                    }
                    .into_any()
                }
            })
        }}
        {can_remember.then(|| {
            view! {
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || remember.get()
                        on:change=move |ev| remember.set(event_target_checked(&ev))
                    />
                    "このセッションでは以後も許可する"
                </label>
            }
        })}
        <textarea
            class="draft-text"
            rows="2"
            placeholder="拒否する理由（任意）"
            aria-label="拒否する理由"
            prop:value=move || reason.get()
            on:input=move |ev| reason.set(event_target_value(&ev))
        ></textarea>
        <div class="actions">
            <button
                type="button"
                class="primary"
                disabled=move || sending.locked() || !allowed.get()
                on:click=move |_| {
                    sending.send(AttentionAnswer::Allow(AllowAnswer {
                        remember: remember.get_untracked(),
                    }))
                }
            >
                "許可"
            </button>
            <button
                type="button"
                disabled=move || sending.locked()
                on:click=move |_| {
                    sending.send(AttentionAnswer::Deny(DenyAnswer {
                        message: reason.get_untracked().trim().to_owned(),
                    }))
                }
            >
                "拒否"
            </button>
        </div>
    }
}

/// 権限の確認でない判断待ち。選択肢、文章、取り下げで答える。
#[component]
fn ReplyAnswer(item: AttentionItem, sending: Sending) -> impl IntoView {
    let selected = RwSignal::new(answer::initial_selection(&item));
    let text = RwSignal::new(String::new());
    let multi = item.multi_select;
    let recommended = item.recommended;
    let choices = (!item.options.is_empty()).then(|| {
        let options = (0_u32..)
            .zip(item.options)
            .map(|(index, option)| {
                let on = move || selected.with(|s| s.contains(&index));
                view! {
                    <button
                        type="button"
                        class="option"
                        class:on=on
                        role=if multi { "checkbox" } else { "radio" }
                        aria-checked=move || on().to_string()
                        on:click=move |_| selected.update(|s| answer::toggle(s, index, multi))
                    >
                        <span class="option-box" class:multi=multi aria-hidden="true"></span>
                        <span>{option}</span>
                        {(recommended == Some(index)).then(|| view! { <span class="chip">"推奨"</span> })}
                    </button>
                }
            })
            .collect_view();
        view! {
            {options}
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || sending.locked() || selected.with(Vec::is_empty)
                    on:click=move |_| {
                        sending.send(AttentionAnswer::Choice(ChoiceAnswer {
                            indexes: selected.get_untracked(),
                        }))
                    }
                >
                    "回答する"
                </button>
            </div>
        }
    });
    view! {
        {choices}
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
                disabled=move || sending.locked() || text.with(|t| t.trim().is_empty())
                on:click=move |_| {
                    sending.send(AttentionAnswer::Text(TextAnswer {
                        text: text.get_untracked().trim().to_owned(),
                    }))
                }
            >
                "文章で回答する"
            </button>
            <button
                type="button"
                disabled=move || sending.locked()
                on:click=move |_| {
                    sending.send(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
                }
            >
                "取り下げ"
            </button>
        </div>
    }
}
