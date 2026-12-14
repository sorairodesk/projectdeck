//! スレッドの会話。スレッドのセッションの発言を古い順に並べ、日付が変わる所に区切りを入れ、送る欄を置く。
//! 会話の代わりに、同じセッションのステップ（LLM の呼び出しとツールの実行）を時間の流れで見ることもできる（#486）。

use deck_api::{
    ChatLine, MessageRef, ProjectId, SessionId, SessionState, ThreadAnchor, ThreadId, ThreadPage,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::base::{ClientError, RetryKey};
use crate::client;
use crate::composer::DraftKey;
use crate::day_break::{Dated, keyed, with_day_breaks};
use crate::sync::Shared;
use crate::unread::{self, Before};
use crate::view::composer::{Composer, ComposerSlot, Draft};
use crate::view::day_break::DayBreak;
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::quote_reply::quote_button;
use crate::view::saver::saver_signal;
use crate::view::start_thread::StartThreadButton;
use crate::view::time::{local_date, local_time};
use crate::view::trace::SessionTraceView;
use crate::view::unread::{break_before, earlier_if};

/// 読む発言の数。
const MESSAGES: u32 = 100;

#[component]
pub fn ThreadChat(
    shared: Shared,
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
    /// 開く前の既読の位置。会話の中に「ここから新着」の区切りを置かないときは `None`。
    before: Memo<Option<Before>>,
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
    // 発言の「引用して返す」が、下の入力欄へ入れる口。
    ComposerSlot::provide();
    let level = Memo::new(move |_| shared.mode.get().mode.detail());
    // 省データの間は、添えた写真を押すまで取らない（作業セッションの会話と同じ）。
    let saver = saver_signal(shared);
    let loaded = load(move || {
        observed.track();
        sent.track();
        let id = session.get();
        let level = level.get();
        async move {
            let Some(id) = id else {
                return Ok::<_, ClientError>((Vec::new(), false));
            };
            let page = client::fetch_chat(&id, MESSAGES, level).await?;
            Ok((page.lines, page.has_more))
        }
    });
    let lines = move || {
        loaded
            .data
            .get()
            .map(|(lines, _)| lines)
            .unwrap_or_default()
    };
    let working =
        move || observed.with(|s| s.as_ref().map(|s| s.state)) == Some(SessionState::Working);
    // 区切りを置く発言。人に向けた発言（bot の返答と節目の知らせ）のうち、開く前に読んでいなかった最初のもの。
    // 読み込んだ最初のものから新着で、それより前の発言を読み込んでいなければ、先頭に断りを出す。
    let new_at = Memo::new(move |_| {
        let before = before.get()?;
        let busy = observed.with(|s| s.as_ref().is_some_and(|s| s.state.in_turn()));
        loaded.data.with(|page| {
            let (lines, has_more) = page.as_ref()?;
            let list: Vec<_> = lines
                .iter()
                .map(|line| (line.seq, line.said_kind(), line.at))
                .collect();
            unread::new_at(&before, &unread::said_in(&list, busy), *has_more)
        })
    });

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

    let shown = RwSignal::new(Shown::Chat);
    // ステップを見ている間は、セッションの状態が変わるたびに取り直す（進んでいるターンを映す）。
    let steps_shown = Signal::derive(move || {
        observed.track();
        shown.get() == Shown::Steps
    });
    let shown_tab = move |which: Shown, name: &'static str, title: &'static str| {
        view! {
            <button
                type="button"
                class="tab"
                class:on=move || shown.get() == which
                aria-pressed=move || (shown.get() == which).to_string()
                title=title
                on:click=move |_| shown.set(which)
            >
                {name}
            </button>
        }
    };

    view! {
        <section class="posts" aria-label="スレッドの会話">
            {move || loaded.error.get().map(|error| view! { <p class="notice notice-error" role="alert">{error}</p> })}
            // Claude がまだ動いていないスレッドには、見るステップがないので札を出さない。
            <Show when=move || session.with(Option::is_some)>
                <div class="tabs thread-views" role="group" aria-label="見せ方">
                    {shown_tab(Shown::Chat, "会話", "Claude とのやりとりを発言の順に見る")}
                    {shown_tab(Shown::Steps, "ステップ", "LLM の呼び出しとツールの実行を、かかった時間と成否で見る")}
                </div>
            </Show>
            {move || {
                (shown.get() == Shown::Steps)
                    .then(|| session.get())
                    .flatten()
                    .map(|id| view! { <SessionTraceView session=StoredValue::new(id) shown=steps_shown /> })
            }}
            <ol class="posts" hidden=move || shown.get() == Shown::Steps && session.with(Option::is_some)>
                {earlier_if(move || new_at.get())}
                <For
                    each=move || keyed(with_day_breaks(lines(), |line| Some(local_date(line.at))), |line| line.seq)
                    key=|(key, _)| key.clone()
                    children=move |(_, entry)| match entry {
                        Dated::Day(date) => view! { <DayBreak date=date /> }.into_any(),
                        Dated::Item(line) => {
                            let start = session
                                .get_untracked()
                                .and_then(|id| origin(&id, line.seq));
                            let seq = line.seq;
                            view! {
                                {break_before(move || new_at.get(), seq)}
                                <LineView line=line start=start saver=saver />
                            }
                            .into_any()
                        }
                    }
                />
            </ol>
            {move || working().then(|| view! { <p class="weak" role="status">"返答を待っています…"</p> })}
            <ThreadWrite thread=thread data=data sent=sent />
        </section>
    }
}

#[component]
fn LineView(
    line: ChatLine,
    start: Option<(ProjectId, ThreadAnchor)>,
    saver: Signal<bool>,
) -> impl IntoView {
    let who = if line.from_user {
        "あなた"
    } else {
        "Claude"
    };
    let at = local_time(line.at);
    let meta = format!("{who} · {at}");
    let body = (!line.text.is_empty()).then(|| {
        if line.from_user {
            view! { <p class="body">{line.text.clone()}</p> }.into_any()
        } else {
            markdown_view(&line.text).into_any()
        }
    });
    let tools = (!line.tools.is_empty())
        .then(|| view! { <p class="meta">"ツール: "{line.tools.join(", ")}</p> });
    // 本文のある発言には、引用して返すボタンとスレッドを作るボタンを並べる。
    let actions = (!line.text.is_empty()).then(|| {
        let start = start.map(|(project, anchor)| {
            let label = format!("{who}（{at}）の発言からスレッドを作る");
            view! { <StartThreadButton project=project anchor=anchor label=label /> }
        });
        view! {
            <div class="actions post-actions">
                {quote_button(&line.text, who, line.from_user, &at)}
                {start}
            </div>
        }
    });
    view! {
        <li class="card post">
            <p class="meta">{meta}</p>
            {body}
            <crate::view::attach::AttachmentThumbs attachments=line.attachments.clone() saver=saver />
            {tools}
            {actions}
        </li>
    }
}

/// 会話の見せ方。発言の並びか、ステップの時間の流れか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Chat,
    Steps,
}

/// 下の欄の書き方。Claude に相談するか、Claude を動かさずに返信だけを残すか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    Ask,
    Reply,
}

/// 下の欄。書き方を切り替える札と、選んだ書き方の欄。取り違えないよう、札で今の書き方をいつも見せる。
#[component]
fn ThreadWrite(
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
    sent: RwSignal<u32>,
) -> impl IntoView {
    let mode = RwSignal::new(WriteMode::Ask);
    let tab = move |which: WriteMode, name: &'static str, title: &'static str| {
        view! {
            <button
                type="button"
                class="tab"
                class:on=move || mode.get() == which
                aria-pressed=move || (mode.get() == which).to_string()
                title=title
                on:click=move |_| mode.set(which)
            >
                {name}
            </button>
        }
    };
    let reply_thread = thread.clone();
    view! {
        <div class="tabs thread-modes" role="group" aria-label="書き方">
            {tab(WriteMode::Ask, "Claude に相談", "Claude が読んで返事をする")}
            {tab(WriteMode::Reply, "返信だけ残す", "スレッドに投稿として残す。Claude は動かない")}
        </div>
        <Show
            when=move || mode.get() == WriteMode::Ask
            fallback=move || view! { <ThreadReply thread=reply_thread.clone() data=data /> }
        >
            <ThreadComposer thread=thread.clone() data=data sent=sent />
        </Show>
    }
}

/// 返信だけを残す欄。スレッドの投稿として足し、Claude は起こさない。失敗したら本文を残し、同じ鍵で送り直す。
///
/// 送っているあいだもボタンは `disabled` にしない（焦点が文書の頭へ落ちるため、#705）。押せないことは
/// `aria-disabled` で伝え、送り終えたら成功でも失敗でも焦点を欄へ戻す。
#[component]
fn ThreadReply(thread: ThreadId, data: RwSignal<Option<ThreadPage>>) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let area = NodeRef::<leptos::html::Textarea>::new();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let attempt = StoredValue::new(RetryKey::<String>::default());
    let can_post = move || !busy.get() && !text.with(|t| t.trim().is_empty());

    let post = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if !untrack(can_post) {
            return;
        }
        let thread = thread.clone();
        let body = text.get_untracked().trim().to_owned();
        let Some(key) = attempt.try_update_value(|a| a.key_for(&body, client::new_key)) else {
            return;
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match client::add_text_post(&thread, &body, key).await {
                Ok(post) => {
                    attempt.try_update_value(RetryKey::clear);
                    text.try_set(String::new());
                    // 出来事を待たずに投稿の列へ入れる（出来事で取り直したときと同じ並び）。
                    data.try_update(|page| {
                        if let Some(page) = page
                            && !page.posts.iter().any(|p| p.id == post.id)
                        {
                            page.posts.push(post);
                        }
                    });
                }
                Err(failure) => {
                    error.try_set(Some(format!(
                        "返信を残せませんでした：{failure}。書いた文は欄に残っています。"
                    )));
                }
            }
            busy.try_set(false);
            if let Some(area) = area.get_untracked() {
                let _ = area.focus();
            }
        });
    };

    view! {
        <form class="composer-stack thread-reply" aria-label="返信" on:submit=post>
            <textarea
                node_ref=area
                class="draft-text"
                rows="4"
                placeholder="スレッドに返信を残す（Claude は動かない）"
                aria-label="スレッドへの返信"
                prop:value=move || text.get()
                on:input=move |ev| text.set(event_target_value(&ev))
            ></textarea>
            <div class="actions">
                <button
                    type="submit"
                    class="primary"
                    disabled=move || text.with(|t| t.trim().is_empty())
                    aria-disabled=move || busy.get().then_some("true")
                >
                    {move || if busy.get() { "送っています…" } else { "返信する" }}
                </button>
            </div>
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </form>
    }
}

/// 送る欄。失敗したら本文を残し、同じ鍵で送り直す。
#[component]
fn ThreadComposer(
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
    /// 送れるたびに増やす。発言を取り直す。
    sent: RwSignal<u32>,
) -> impl IntoView {
    let draft = Draft::new(Some(DraftKey::Thread(&thread).key()));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 直前に送ろうとした本文と鍵。
    let attempt = StoredValue::new(RetryKey::<(String, Vec<deck_api::AttachmentId>)>::default());

    // 押せるかどうか（空でない、写真を上げ終えた、送っている途中でない）は入力欄の部品が確かめる。
    let send = Callback::new(move |()| {
        let (thread, sending) = (thread.clone(), draft.sending());
        let body = sending.body().to_owned();
        let staged = draft.staged();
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
                    // 欄と残した下書きを空にする。送っている間に書き足した文は残す。
                    sending.done();
                    // 最初の発言ではセッションができたばかりなので、出来事を待たずに入れる。
                    data.try_update(|page| {
                        if let Some(page) = page {
                            page.session = Some(outcome.session);
                        }
                    });
                    sent.try_update(|n| *n = n.wrapping_add(1));
                }
                Err(failure) => {
                    error.try_set(Some(format!(
                        "送れませんでした：{failure}。書いた文は欄に残っています。"
                    )));
                }
            }
            busy.try_set(false);
        });
    });

    view! {
        <div class="composer-stack">
            <Composer
                draft=draft
                on_send=send
                label="スレッドへの本文"
                rows=4
                placeholder="このスレッドで相談する（Ctrl+Enter で送信）"
                sending=busy
            />
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </div>
    }
}
