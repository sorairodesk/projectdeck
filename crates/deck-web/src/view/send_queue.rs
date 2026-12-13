//! 送る欄の上に出す、順番待ちの発言。
//!
//! 相手が作業中などで、サービスがまだ渡していない発言を「順番待ち」の印つきで並べる。渡す前なら、
//! 書き直しと取り消しができる。一覧はサービスから取り、送ったとき（`reload`）と、残りがあるあいだに
//! 全体の版（`rev`）が進んだとき（ターンの終わりで渡ったかもしれない）に取り直す。

use std::future::Future;

use deck_api::{
    AttachmentId, CoordinatorId, IdempotencyKey, QueuedMessage, QueuedMessageId, QueuedMessageList,
    SessionId,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::base::ClientError;
use crate::client;
use crate::outbox::{Fetches, Outbox};
use crate::sync::Shared;
use crate::view::time::local_time;

/// 順番待ちの持ち主。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueOwner {
    Session(SessionId),
    Coordinator(CoordinatorId),
}

async fn fetch(owner: &QueueOwner) -> Result<QueuedMessageList, ClientError> {
    match owner {
        QueueOwner::Session(id) => client::fetch_session_queue(id).await,
        QueueOwner::Coordinator(id) => client::fetch_coordinator_queue(id).await,
    }
}

/// 順番待ちの一覧。空なら何も出さない。
#[component]
pub fn QueuedMessages(
    shared: Shared,
    owner: Signal<Option<QueueOwner>>,
    /// 送るたびに増やす。増えたら取り直す。
    reload: RwSignal<u32>,
    /// 相手がもう受け取れない（終わったセッション、前の実行のセッション）。
    #[prop(into, default = Signal::stored(false))]
    stuck: Signal<bool>,
) -> impl IntoView {
    let items = RwSignal::new(Vec::<QueuedMessage>::new());
    let error = RwSignal::new(None::<String>);
    // 古い応答で新しい一覧を上書きしないようにする。
    let fetches = StoredValue::new(Fetches::default());
    let refetch = move || {
        // 取り消しや書き直しの応答が、画面を移ったあとに返ることがある。そのときは何もしない。
        let Some(owner) = owner.try_get_untracked() else {
            return;
        };
        let Some(owner) = owner else {
            items.try_set(Vec::new());
            return;
        };
        let Some(ticket) = fetches.try_update_value(Fetches::ask) else {
            return;
        };
        spawn_local(async move {
            let result = fetch(&owner).await;
            if fetches.try_update_value(|f| f.accept(ticket)) != Some(true) {
                return;
            }
            match result {
                Ok(list) => {
                    items.try_set(list.messages);
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("順番待ちを取れません：{failure}")));
                }
            }
        });
    };
    Effect::new(move |previous: Option<Option<QueueOwner>>| {
        let now = owner.get();
        reload.track();
        // 持ち主が替わったら、前の持ち主の一覧と、返ってきていない応答を捨てる。
        if previous.is_some_and(|before| before != now) {
            fetches.update_value(Fetches::forget);
            items.set(Vec::new());
        }
        refetch();
        now
    });
    let rev = Memo::new(move |_| shared.snapshot.with(|s| s.as_ref().map(|s| s.rev)));
    Effect::new(move |seen: Option<()>| {
        rev.track();
        if seen.is_some() && !items.with_untracked(Vec::is_empty) {
            refetch();
        }
    });

    // 順番待ちの文が渡されると、会話に新しい発言が増える。版（`rev`）が進まない渡し方でも欄から消えるよう、
    // 会話の最後の発言が変わったときも取り直す。
    let last_seq = Memo::new(move |_| {
        shared
            .chat
            .with(|c| c.messages().last().map(|m| (m.session.clone(), m.seq)))
    });
    Effect::new(move |seen: Option<()>| {
        last_seq.track();
        if seen.is_some() && !items.with_untracked(Vec::is_empty) {
            refetch();
        }
    });

    // 書き直している発言と、その下書き。
    let editing = RwSignal::new(None::<(QueuedMessageId, String)>);
    let busy = RwSignal::new(false);
    let save = move || {
        let Some((id, text)) = editing.get_untracked() else {
            return;
        };
        if busy.get_untracked() || text.trim().is_empty() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match client::update_queued_message(&id, &text).await {
                Ok(_) => {
                    editing.try_set(None);
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("書き直せませんでした：{failure}")));
                }
            }
            busy.try_set(false);
            refetch();
        });
    };
    let cancel = move |id: QueuedMessageId| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            if let Err(failure) = client::cancel_queued_message(&id).await {
                error.try_set(Some(format!("取り消せませんでした：{failure}")));
            }
            // 応答を待つ間に画面を移っていたら、片付いた信号は読まない。
            if editing.try_with_untracked(|e| e.as_ref().is_some_and(|(e, _)| *e == id))
                == Some(true)
            {
                editing.try_set(None);
            }
            busy.try_set(false);
            refetch();
        });
    };

    let item = move |message: QueuedMessage| {
        let id = StoredValue::new(message.id.clone());
        let is_editing =
            move || editing.with(|e| e.as_ref().is_some_and(|(e, _)| id.with_value(|id| e == id)));
        let text = message.text.clone();
        let start = move |_| {
            editing.set(Some((id.get_value(), text.clone())));
        };
        view! {
            <li class="card post queued-post" data-ui="queued-message">
                <p class="meta">
                    <span class="chip chip-warn">"順番待ち"</span>
                    {format!("　{}", local_time(message.queued_at))}
                </p>
                <Show
                    when=is_editing
                    fallback={
                        let body = message.text.clone();
                        move || view! { <p class="queued-text">{body.clone()}</p> }
                    }
                >
                    <textarea
                        class="draft-text"
                        rows="3"
                        aria-label="順番待ちの文を書き直す"
                        prop:value=move || editing.with(|e| e.as_ref().map(|(_, t)| t.clone()).unwrap_or_default())
                        on:input=move |ev| {
                            let value = event_target_value(&ev);
                            editing.update(|e| if let Some((_, t)) = e { *t = value });
                        }
                        on:keydown=move |ev| {
                            if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) && !ev.is_composing() {
                                ev.prevent_default();
                                save();
                            }
                        }
                    ></textarea>
                </Show>
                <div class="actions">
                    <Show
                        when=is_editing
                        fallback=move || view! {
                            <button type="button" disabled=move || busy.get() on:click=start.clone()>"書き直す"</button>
                        }
                    >
                        <button
                            type="button"
                            class="primary"
                            disabled=move || busy.get() || editing.with(|e| e.as_ref().is_none_or(|(_, t)| t.trim().is_empty()))
                            on:click=move |_| save()
                        >
                            "保存"
                        </button>
                        <button type="button" on:click=move |_| editing.set(None)>"やめる"</button>
                    </Show>
                    <button type="button" disabled=move || busy.get() on:click=move |_| cancel(id.get_value())>
                        "取り消す"
                    </button>
                </div>
            </li>
        }
    };

    view! {
        <Show when=move || !items.with(Vec::is_empty) || error.with(Option::is_some)>
            <section class="queued" aria-label="順番待ちの文">
                <ol class="posts">
                    <For each=move || items.get() key=|m| (m.id.clone(), m.text.clone()) children=item />
                </ol>
                {move || {
                    let note = if stuck.get() {
                        "相手がもう受け取れないので、この文は渡せません。取り消してください。"
                    } else {
                        "相手のターンが終わったら、古い順に1つずつ渡します。"
                    };
                    (!items.with(Vec::is_empty)).then(|| view! { <p class="hint">{note}</p> })
                }}
                {move || error.get().map(|m| view! { <p class="notice notice-error" role="alert">{m}</p> })}
            </section>
        </Show>
    }
}

/// `outbox` の文を、押した順に1つずつ送る。送っている途中なら何もしない（その送信が続きを送る）。
/// 送れなかったら残りを止め、[`OutboxView`] の「送り直す」を待つ。
pub fn drain_outbox<T, F, Fut>(
    outbox: RwSignal<Outbox>,
    running: RwSignal<bool>,
    send: F,
    on_sent: Callback<T>,
) where
    T: 'static,
    F: Fn(String, Vec<AttachmentId>, IdempotencyKey) -> Fut + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    if running.get_untracked() {
        return;
    }
    running.set(true);
    spawn_local(async move {
        while let Some(next) = outbox.try_with_untracked(Outbox::next).flatten() {
            match send(next.text, next.attachments, next.key).await {
                Ok(value) => {
                    outbox.try_update(Outbox::sent);
                    on_sent.try_run(value);
                }
                Err(failure) => {
                    let reason = format!("送れませんでした：{failure}");
                    // サービスが、このセッションはもう再開できないと断った（#449 の `new_session`）。
                    // 少し待てば送れる断り（`retry_later`）は、ほかの失敗と同じく「送り直す」を待つ。
                    let refused = failure.needs_new_session();
                    outbox.try_update(|o| {
                        if refused {
                            o.refuse(reason);
                        } else {
                            o.fail(reason);
                        }
                    });
                    break;
                }
            }
        }
        running.try_set(false);
    });
}

/// まだサービスが受け取っていない文。送れなかったら、送り直すか取りやめるかを選ぶ。
#[component]
pub fn OutboxView(
    outbox: RwSignal<Outbox>,
    on_retry: Callback<()>,
    /// 取りやめた文（押した順に空行でつないだもの）を渡す。送る欄に書き戻す。
    on_discard: Callback<String>,
    /// サービスに断られた文を、新しいセッションで送る（#342）。`can_restart` が真のときだけボタンを出す。
    /// 順番待ちから文を外すのは呼ばれた側（始められてから）。
    #[prop(optional)]
    on_restart: Option<Callback<()>>,
    #[prop(optional, into)] can_restart: Option<Signal<bool>>,
) -> impl IntoView {
    let restart = move || {
        on_restart
            .filter(|_| outbox.with(Outbox::refused) && can_restart.is_some_and(|can| can.get()))
    };
    view! {
        <Show when=move || !outbox.with(Outbox::is_empty)>
            <section class="queued" aria-label="まだ送っていない文">
                <ol class="posts">
                    {move || outbox.with(Outbox::texts).into_iter().map(|(text, images)| view! {
                        <li class="card post queued-post">
                            <p class="meta">
                                <span class="chip">
                                    {move || if outbox.with(|o| o.failed().is_some()) { "未送信" } else { "送信中" }}
                                </span>
                            </p>
                            <p class="queued-text">{text}</p>
                            {(images > 0).then(|| view! { <p class="weak">{format!("写真 {images} 枚つき")}</p> })}
                        </li>
                    }).collect_view()}
                </ol>
                {move || outbox.with(|o| o.failed().map(str::to_owned)).map(|reason| view! {
                    <p class="notice notice-error" role="alert">{reason}</p>
                    {outbox.with(|o| o.texts().iter().any(|(_, images)| *images > 0)).then(|| view! {
                        <p class="hint">"写真つきの文を取りやめると、写真は外れます。書き戻したあとで選び直してください。"</p>
                    })}
                    {restart().map(|_| view! {
                        <p class="hint">"このセッションはもう続きを受けられません。新しいセッションを始めて、この文をそこへ送れます。"</p>
                    })}
                    <div class="actions">
                        {restart().map(|on_restart| view! {
                            <button type="button" class="primary" on:click=move |_| on_restart.run(())>
                                "新しいセッションで始める"
                            </button>
                        })}
                        <button
                            type="button"
                            class=move || if restart().is_some() { "" } else { "primary" }
                            on:click=move |_| on_retry.run(())
                        >
                            "送り直す"
                        </button>
                        <button
                            type="button"
                            on:click=move |_| {
                                let text = outbox.try_update(Outbox::discard).unwrap_or_default();
                                on_discard.run(text);
                            }
                        >
                            "取りやめて書き戻す"
                        </button>
                    </div>
                })}
            </section>
        </Show>
    }
}
