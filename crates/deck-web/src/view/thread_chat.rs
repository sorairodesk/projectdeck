//! スレッドの会話。スレッドのセッションの発言を古い順に並べ、日付が変わる所に区切りを入れ、送る欄を置く。
//! 会話の代わりに、同じセッションのステップ（LLM の呼び出しとツールの実行）を時間の流れで見ることもできる（#486）。

use deck_api::{
    ChatLine, MessageRef, ProjectId, SessionId, SessionState, ThreadAnchor, ThreadId, ThreadPage,
};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::composer::DraftKey;
use crate::day_break::{Dated, keyed, with_day_breaks};
use crate::outbox::{Outbox, Pending, Unsent};
use crate::sync::Shared;
use crate::threads;
use crate::unread::{self, Before};
use crate::view::composer::{Composer, ComposerSlot, Draft, maybe_sent_note};
use crate::view::day_break::DayBreak;
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::quote_reply::quote_button;
use crate::view::saver::saver_signal;
use crate::view::send_queue::{OutboxView, drain_outbox, drain_outbox_then, resume_on_connect};
use crate::view::small::{For, Show, change_fn, click_fn, follow, memo};
use crate::view::start_thread::{StartThreadButton, ThreadLinks};
use crate::view::thread_handoff::{ThreadHandoff, reconnects};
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
    let session = memo(move |_| data.with(|p| p.as_ref().and_then(|p| p.session.clone())));
    // セッションの状態や累計が変わったら、発言を取り直す。返答の終わりもこれで分かる。
    let observed = memo(move |_| {
        let id = session.get()?;
        shared
            .snapshot
            .with(|s| s.as_ref()?.sessions.iter().find(|x| x.id == id).cloned())
    });
    let sent = RwSignal::new(0_u32);
    // 発言の「引用して返す」が、下の入力欄へ入れる口。
    ComposerSlot::provide();
    let level = memo(move |_| shared.mode.get().mode.detail());
    // 省データの間は、添えた写真を押すまで取らない（作業セッションの会話と同じ）。
    let saver = saver_signal(shared);
    // Claude が返事の途中か、とその返事が何回目か（この画面で見た分）。返事が始まるたびに進める。
    let turn = memo(move |last: Option<&(bool, u32)>| {
        let (was, count) = last.copied().unwrap_or_default();
        let now = observed.with(|s| s.as_ref().is_some_and(|s| s.state.in_turn()));
        (now, if now && !was { count + 1 } else { count })
    });
    let reconnected = reconnects(shared);
    let loaded = load(move || {
        follow(observed);
        sent.track();
        // つながり直したら取り直す。
        reconnected.track();
        let id = session.get();
        let level = level.get();
        // 取り始めたときの返事の様子。取った発言が、返事が終わったあとのものかを見分ける。
        let turn = turn.get();
        async move {
            let Some(id) = id else {
                return Ok::<_, ClientError>((Vec::new(), false, turn));
            };
            let page = client::fetch_chat(&id, MESSAGES, level).await?;
            Ok((page.lines, page.has_more, turn))
        }
    });
    let lines = move || {
        loaded
            .data
            .get()
            .map(|(lines, _, _)| lines)
            .unwrap_or_default()
    };
    let working =
        move || observed.with(|s| s.as_ref().map(|s| s.state)) == Some(SessionState::Working);
    // 区切りを置く発言。人に向けた発言（bot の返答と節目の知らせ）のうち、開く前に読んでいなかった最初のもの。
    // 読み込んだ最初のものから新着で、それより前の発言を読み込んでいなければ、先頭に断りを出す。
    let new_at = memo(move |_| {
        let before = before.get()?;
        let busy = observed.with(|s| s.as_ref().is_some_and(|s| s.state.in_turn()));
        loaded.data.with(|page| {
            let (lines, has_more, _) = page.as_ref()?;
            let list: Vec<_> = lines
                .iter()
                .map(|line| (line.seq, line.said_kind(), line.at))
                .collect();
            unread::new_at(&before, &unread::said_in(&list, busy), *has_more)
        })
    });

    ThreadLinks::provide(shared, move || {
        data.with(|page| page.as_ref().map(|page| page.project.clone()))
    });
    // 下の「結論を bot に渡す」に使う、Claude の最後の返事。
    let reply = memo(move |_| {
        loaded.data.with(|page| {
            let (lines, _, _) = page.as_ref()?;
            threads::last_reply(lines).map(str::to_owned)
        })
    });
    // Claude の最後の返事がまだそろっていないか。返事が終わっても、発言を取り直すまでは途中の文が手元に
    // 残っているので、取り直しを待つ。状態が届いていない（前に残した状態を出している）ときも同じ。
    let waiting = memo(move |_| {
        let now = turn.get();
        now.0
            || shared.cached.get()
            || shared.snapshot.with(Option::is_none)
            || loaded
                .data
                .with(|page| page.as_ref().is_none_or(|(_, _, at)| *at != now))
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
        follow(observed);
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
                on:click=click_fn(move |_| shown.set(which))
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
            <ThreadWrite shared=shared thread=thread data=data sent=sent />
            <ThreadHandoff shared=shared data=data reply=reply waiting=waiting chat_error=loaded.error reconnected=reconnected />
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
            let of = format!("{who}（{at}）の発言");
            view! { <StartThreadButton project=project anchor=anchor of=of /> }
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

/// 送る欄1つ分の待ち行列。書き方の札を切り替えても続くよう、[`ThreadWrite`] が持つ。
#[derive(Clone, Copy)]
struct Lane {
    outbox: RwSignal<Outbox>,
    running: RwSignal<bool>,
}

impl Lane {
    fn new() -> Self {
        Self {
            outbox: RwSignal::new(Outbox::default()),
            running: RwSignal::new(false),
        }
    }
}

/// 下の欄。書き方を切り替える札と、選んだ書き方の欄。取り違えないよう、札で今の書き方をいつも見せる。
///
/// どちらの欄も、押した文はセッションの送る欄と同じ待ち行列（[`crate::outbox`]）に入れ、押した順に1つずつ
/// 送る。つながらなければ待ち、つながったら押した順に同じ鍵で送る（#219）。待ち行列は札を切り替えても残る。
#[component]
fn ThreadWrite(
    shared: Shared,
    thread: ThreadId,
    data: RwSignal<Option<ThreadPage>>,
    sent: RwSignal<u32>,
) -> impl IntoView {
    let mode = RwSignal::new(WriteMode::Ask);
    let thread = StoredValue::new(thread);
    let draft = Draft::new(Some(thread.with_value(|t| DraftKey::Thread(t).key())));
    let ask = Lane::new();
    let reply = Lane::new();
    let reply_draft = Draft::new(Some(thread.with_value(|t| DraftKey::ThreadReply(t).key())));
    let reply_area = NodeRef::<leptos::html::Textarea>::new();
    // 画面を移るとき、まだ送っていない文は下書きとして残す（セッションの送る欄と同じ）。戻ってきたら欄に
    // 戻る。相談の欄と返信の欄は、別々の下書きに残す。
    on_cleanup(move || {
        for (lane, draft) in [(ask, draft), (reply, reply_draft)] {
            let in_flight = lane.running.try_get_untracked().unwrap_or(false);
            draft.keep_unsent(lane.outbox, in_flight);
        }
    });

    let drain_ask = move || {
        let Some(thread) = thread.try_get_value() else {
            return;
        };
        drain_outbox(
            ask.outbox,
            ask.running,
            move |next: Pending| {
                let thread = thread.clone();
                async move {
                    client::send_to_thread(&thread, &next.text, next.attachments, next.key).await
                }
            },
            Callback::new(move |outcome: deck_api::ThreadSendOutcome| {
                // 最初の発言ではセッションができたばかりなので、出来事を待たずに入れる。
                data.try_update(|page| {
                    if let Some(page) = page {
                        page.session = Some(outcome.session);
                    }
                });
                sent.try_update(|n| *n = n.wrapping_add(1));
            }),
        );
    };
    let drain_reply = move || {
        let Some(thread) = thread.try_get_value() else {
            return;
        };
        drain_outbox_then(
            reply.outbox,
            reply.running,
            move |next: Pending| {
                let thread = thread.clone();
                async move { client::add_text_post(&thread, &next.text, next.key).await }
            },
            Callback::new(move |post: deck_api::ThreadPost| {
                // 出来事を待たずに投稿の列へ入れる（出来事で取り直したときと同じ並び）。
                data.try_update(|page| {
                    if let Some(page) = page
                        && !page.posts.iter().any(|p| p.id == post.id)
                    {
                        page.posts.push(post);
                    }
                });
            }),
            // 結果が決まったら（届いた・待ちに入った・断られた）、焦点が落ちていれば返信の欄へ戻す（#705）。
            Callback::new(move |()| focus_if_lost(reply_area)),
        );
    };
    resume_on_connect(shared, ask.outbox, drain_ask);
    resume_on_connect(shared, reply.outbox, drain_reply);

    let tab = move |which: WriteMode, name: &'static str, title: &'static str| {
        view! {
            <button
                type="button"
                class="tab"
                class:on=move || mode.get() == which
                aria-pressed=move || (mode.get() == which).to_string()
                title=title
                on:click=click_fn(move |_| mode.set(which))
            >
                {name}
            </button>
        }
    };
    view! {
        <div class="tabs thread-modes" role="group" aria-label="書き方">
            {tab(WriteMode::Ask, "Claude に相談", "Claude が読んで返事をする")}
            {tab(WriteMode::Reply, "返信だけ残す", "スレッドに投稿として残す。Claude は動かない")}
        </div>
        <Show
            when=move || mode.get() == WriteMode::Ask
            fallback=move || view! {
                <ThreadReply lane=reply draft=reply_draft area=reply_area drain=Callback::new(move |()| drain_reply()) />
            }
        >
            <ThreadComposer draft=draft lane=ask drain=Callback::new(move |()| drain_ask()) />
        </Show>
    }
}

/// 焦点が文書から落ちていれば（頭の `body` か、何もない）、`area` へ戻す。ほかを触っていたら動かさない。
fn focus_if_lost(area: NodeRef<leptos::html::Textarea>) {
    let lost = web_sys::window()
        .and_then(|w| w.document())
        .is_none_or(|doc| {
            let active = doc.active_element();
            active.is_none_or(|a| !a.is_connected() || doc.body().is_some_and(|b| *b == a))
        });
    if lost && let Some(area) = area.get_untracked() {
        let _ = area.focus();
    }
}

/// 返信だけを残す欄。スレッドの投稿として足し、Claude は起こさない。押した文は待ち行列に入れ、押した順に
/// 送る。つながらなければ待ち、断られたら文を残して理由を出す（[`OutboxView`]）。
///
/// 押すと欄は空になりボタンは押せなくなるので、押したらすぐ焦点を欄へ戻す（焦点が文書の頭へ落ちるため、
/// #705）。送り終えたときも、焦点が落ちていれば欄へ戻す。
#[component]
fn ThreadReply(
    lane: Lane,
    /// 返信の欄の下書き（文だけを使う。写真は添えない）。
    draft: Draft,
    area: NodeRef<leptos::html::Textarea>,
    drain: Callback<()>,
) -> impl IntoView {
    let text = draft.field();
    let post = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let body = text.get_untracked().trim().to_owned();
        if body.is_empty() {
            return;
        }
        lane.outbox.update(|o| o.push(body, client::new_key()));
        // 欄と残した下書きを空にする。
        draft.clear();
        if let Some(area) = area.get_untracked() {
            let _ = area.focus();
        }
        drain.run(());
    };

    view! {
        <form class="composer-stack thread-reply" aria-label="返信" on:submit=post>
            <OutboxView
                outbox=lane.outbox
                on_retry=Callback::new(move |()| {
                    lane.outbox.update(Outbox::retry);
                    drain.run(());
                })
                on_discard=Callback::new(move |back: Unsent| {
                    if !back.is_empty() {
                        draft.put_back(&back);
                    }
                    if let Some(area) = area.get_untracked() {
                        let _ = area.focus();
                    }
                })
            />
            <textarea
                node_ref=area
                class="draft-text"
                rows="4"
                placeholder="スレッドに返信を残す（Claude は動かない）"
                aria-label="スレッドへの返信"
                prop:value=move || text.get()
                on:input=change_fn(move |ev| text.set(event_target_value(&ev)))
            ></textarea>
            {maybe_sent_note(draft)}
            <div class="actions">
                <button
                    type="submit"
                    class="primary"
                    disabled=move || text.with(|t| t.trim().is_empty())
                >
                    "返信する"
                </button>
            </div>
        </form>
    }
}

/// 相談の欄。押した文は待ち行列に入れ、押した順に送る。つながらなければ待ち、断られたら文を残して理由を
/// 出す（[`OutboxView`]）。
#[component]
fn ThreadComposer(draft: Draft, lane: Lane, drain: Callback<()>) -> impl IntoView {
    // 押せるかどうか（空でない、写真を上げ終えた）は入力欄の部品が確かめる。
    let send = Callback::new(move |()| {
        lane.outbox
            .update(|o| o.push_with(draft.text(), draft.staged().take(), client::new_key()));
        draft.clear();
        drain.run(());
    });

    view! {
        <div class="composer-stack">
            <OutboxView
                outbox=lane.outbox
                on_retry=Callback::new(move |()| {
                    lane.outbox.update(Outbox::retry);
                    drain.run(());
                })
                on_discard=Callback::new(move |back: Unsent| {
                    if !back.is_empty() {
                        draft.put_back(&back);
                    }
                })
            />
            <Composer
                draft=draft
                on_send=send
                label="スレッドへの本文"
                rows=4
                placeholder="このスレッドで相談する（Ctrl+Enter で送信）"
            />
        </div>
    }
}
