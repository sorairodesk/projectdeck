//! スレッドの会話。スレッドのセッションの発言を古い順に並べ、日付が変わる所に区切りを入れ、送る欄を置く。

use deck_api::{
    ChatLine, MessageRef, ProjectId, SessionId, SessionState, ThreadAnchor, ThreadId, ThreadPage,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::base::{ClientError, RetryKey};
use crate::client;
use crate::day_break::{Dated, keyed, with_day_breaks};
use crate::sync::Shared;
use crate::view::day_break::DayBreak;
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::start_thread::StartThreadButton;
use crate::view::time::{local_date, local_time};

/// 読む発言の数。
const MESSAGES: u32 = 100;

#[component]
pub fn ThreadChat(
    shared: Shared,
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
) -> impl IntoView {
    let session = Memo::new(move |_| data.with(|p| p.as_ref().and_then(|p| p.session.clone())));
    // セッションの状態や累計が変わったら、発言を取り直す。返答の終わりもこれで分かる。
    let observed = Memo::new(move |_| {
        let id = session.get()?;
        shared
            .snapshot
            .with(|s| s.as_ref()?.sessions.iter().find(|x| x.id == id).cloned())
    });
    let sent = RwSignal::new(0_u32);
    let level = Memo::new(move |_| shared.mode.get().mode.detail());
    let loaded = load(move || {
        observed.track();
        sent.track();
        let id = session.get();
        let level = level.get();
        async move {
            let Some(id) = id else {
                return Ok::<_, ClientError>(Vec::new());
            };
            Ok(client::fetch_chat(&id, MESSAGES, level).await?.lines)
        }
    });
    let lines = move || loaded.data.get().unwrap_or_default();
    let working =
        move || observed.with(|s| s.as_ref().map(|s| s.state)) == Some(SessionState::Working);

    // 発言から別のスレッドを始めるときの、企画とチャンネル。
    let origin = move |session: &SessionId, seq: u32| -> Option<(ProjectId, ThreadAnchor)> {
        data.with_untracked(|page| {
            page.as_ref().map(|page| {
                let anchor = ThreadAnchor {
                    channel: page.anchor.channel.clone(),
                    message: Some(MessageRef {
                        session: session.clone(),
                        seq,
                    }),
                };
                (page.project.clone(), anchor)
            })
        })
    };

    view! {
        <section class="posts" aria-label="スレッドの会話">
            {move || loaded.error.get().map(|error| view! { <p class="notice notice-error" role="alert">{error}</p> })}
            <ol class="posts">
                <For
                    each=move || keyed(with_day_breaks(lines(), |line| Some(local_date(line.at))), |line| line.seq)
                    key=|(key, _)| key.clone()
                    children=move |(_, entry)| match entry {
                        Dated::Day(date) => view! { <DayBreak date=date /> }.into_any(),
                        Dated::Item(line) => {
                            let start = session
                                .get_untracked()
                                .and_then(|id| origin(&id, line.seq));
                            view! { <LineView line=line start=start /> }.into_any()
                        }
                    }
                />
            </ol>
            {move || working().then(|| view! { <p class="weak" role="status">"返答を待っています…"</p> })}
            <Composer thread=thread data=data sent=sent />
        </section>
    }
}

#[component]
fn LineView(line: ChatLine, start: Option<(ProjectId, ThreadAnchor)>) -> impl IntoView {
    let who = if line.from_user {
        "あなた"
    } else {
        "Claude"
    };
    let meta = format!("{who} · {}", local_time(line.at));
    let body = (!line.text.is_empty()).then(|| {
        if line.from_user {
            view! { <p class="body">{line.text.clone()}</p> }.into_any()
        } else {
            markdown_view(&line.text).into_any()
        }
    });
    let tools = (!line.tools.is_empty())
        .then(|| view! { <p class="meta">"ツール: "{line.tools.join(", ")}</p> });
    let start = (!line.text.is_empty())
        .then_some(start)
        .flatten()
        .map(|(project, anchor)| view! { <StartThreadButton project=project anchor=anchor /> });
    view! {
        <li class="card post">
            <p class="meta">{meta}</p>
            {body}
            <crate::view::attach::AttachmentThumbs attachments=line.attachments.clone() />
            {tools}
            {start}
        </li>
    }
}

/// 送る欄。失敗したら本文を残し、同じ鍵で送り直す。
#[component]
fn Composer(
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
    /// 送れるたびに増やす。発言を取り直す。
    sent: RwSignal<u32>,
) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let staged = crate::view::attach::Staged::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 直前に送ろうとした本文と鍵。
    let attempt = StoredValue::new(RetryKey::<(String, Vec<deck_api::AttachmentId>)>::default());

    let send = move || {
        let (thread, body) = (thread.clone(), text.get_untracked());
        let empty = body.trim().is_empty() && !staged.has_ready();
        if busy.get_untracked() || empty || staged.uploading() {
            return;
        }
        // 送れなかったときに同じ写真で送り直せるよう、写真は送れるまで欄に残す。
        let images = staged.ids();
        let Some(key) = attempt
            .try_update_value(|a| a.key_for(&(body.clone(), images.clone()), client::new_key))
        else {
            return;
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match client::send_to_thread(&thread, &body, images.clone(), key).await {
                Ok(outcome) => {
                    attempt.try_update_value(RetryKey::clear);
                    // 送った写真だけを外す（送っている間に足した写真は残す）。
                    staged.remove_ids(&images);
                    // 送っている間に書き足した文は残す。
                    if text.try_get_untracked().is_some_and(|now| now == body) {
                        text.try_set(String::new());
                    }
                    // 最初の発言ではセッションができたばかりなので、出来事を待たずに入れる。
                    data.try_update(|page| {
                        if let Some(page) = page {
                            page.session = Some(outcome.session);
                        }
                    });
                    sent.try_update(|n| *n = n.wrapping_add(1));
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };

    view! {
        <div class="card post">
            <textarea
                class="draft-text"
                rows="4"
                placeholder="このスレッドで相談する（Ctrl+Enter で送信）"
                aria-label="スレッドへの本文"
                prop:value=move || text.get()
                on:input=move |ev| text.set(event_target_value(&ev))
                on:paste=move |ev| crate::view::attach::on_paste(staged, ev)
                on:dragover=crate::view::attach::on_dragover
                on:drop=move |ev| crate::view::attach::on_drop(staged, ev)
                on:keydown={
                    let send = send.clone();
                    move |ev| {
                        if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) && !ev.is_composing() {
                            ev.prevent_default();
                            send();
                        }
                    }
                }
            ></textarea>
            <crate::view::attach::AttachBar staged=staged />
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || busy.get() || staged.uploading() || (text.with(|t| t.trim().is_empty()) && !staged.has_ready())
                    on:click=move |_| send()
                >
                    "送る"
                </button>
            </div>
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </div>
    }
}
