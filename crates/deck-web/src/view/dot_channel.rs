//! 企画の dot との会話1本と、送る欄。dot がなければ作る。
//!
//! 今のセッションの発言と返答の途中経過は、セッションの画面と同じ [`crate::chat::Chat`] が持つ。
//! 定期整理より前のセッションの発言は、その前に並べる。dot の判断待ちは会話の下に出し、そこで答える。

use deck_api::{ChannelRef, CoordinatorId, Detail, ProjectId, SessionId, SessionState};
use leptos::prelude::*;

use crate::base::{ClientError, DataMode, RetryKey};
use crate::bot_cards;
use crate::chat::{self, Chat, PAGE_LIMIT};
use crate::client;
use crate::day_break::Dated;
use crate::dot;
use crate::sync::Shared;
use crate::unread;
use crate::view::attention::AttentionCard;
use crate::view::bot_cards::{BotCards, QuietBotCards};
use crate::view::choices::{BodyView, ChoiceAnswer};
use crate::view::day_break::{DayBreak, dated_rows};
use crate::view::dot::ask::{ChoicePanel, body_view};
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::session::{Message, PaneScroll, QuietGroup, follow_bottom, scroll_to_bottom_in};
use crate::view::small::{For, Memo, Show, click_fn, effect, follow, memo, spawn_local};
use crate::view::unread::{self as reads, EarlierNew, NewBreak};

#[component]
pub fn DotChannel(shared: Shared, project: ProjectId) -> AnyView {
    // 看板の右の欄に置かれたときは、その欄の中をスクロールする。bot の画面では、発言を入れる
    // 領域を自分で持ち、入力欄をその外に固定する（ページ全体はスクロールしない）。
    let inherited = use_context::<PaneScroll>();
    let own_scroll = inherited.is_none();
    let scroll = inherited.unwrap_or_else(PaneScroll::new);
    if own_scroll {
        provide_context(scroll);
    }
    let pane = Some(scroll);
    // 発言の「引用して返す」が、この会話の入力欄へ入れる口（ほかの会話の欄とは分ける）。
    crate::view::composer::ComposerSlot::provide();
    // 書きかけの文は企画の dot ごとに分ける。
    let draft_key = crate::composer::DraftKey::Dot(&project).key();
    // 企画に紐づくセッションの状態。dot の起動や交代で変わるので、dot を取り直すきっかけにする。
    let linked = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                let Some(s) = s else { return Vec::new() };
                s.bindings
                    .iter()
                    .filter(|b| {
                        matches!(&b.target, deck_api::BindingTarget::Project(id) if *id == project)
                    })
                    .map(|b| {
                        let state = s.sessions.iter().find(|x| x.id == b.session).map(|x| x.state);
                        (b.session.clone(), state)
                    })
                    .collect::<Vec<(SessionId, Option<SessionState>)>>()
            })
        }
    });
    // dot の発言から始めるスレッドは、企画のチャンネルに置く。
    let channel = memo({
        let project = project.clone();
        move |_| Some((project.clone(), ChannelRef::Project(project.clone())))
    });
    let links = crate::view::start_thread::ThreadLinks::provide(shared, {
        let project = project.clone();
        move || Some(project.clone())
    });
    let sent = RwSignal::new(0_u32);
    // 最初に分かった dot の ID。2回目からは取るだけにする。
    let known = StoredValue::new(None::<CoordinatorId>);
    let detail = load(move || {
        follow(linked);
        sent.track();
        let project = project.clone();
        async move {
            let id = match known.try_get_value().flatten() {
                Some(id) => id,
                // dot がなければ作る。あれば、そのまま返る。
                None => client::create_coordinator(&project).await?.id,
            };
            known.try_set_value(Some(id.clone()));
            client::fetch_coordinator(&id).await
        }
    });
    let sessions = memo(move |_| {
        detail
            .data
            .with(|d| d.as_ref().map(dot::sessions).unwrap_or_default())
    });
    // 送った先のセッション。dot を取り直すより先に分かるので、会話はすぐこちらへ切り替える。
    let sent_to = RwSignal::new(None::<SessionId>);
    effect(move |_| {
        sessions.get();
        sent_to.set(None);
    });
    let current = memo(move |_| {
        sent_to
            .get()
            .or_else(|| sessions.with(|ids| ids.last().cloned()))
    });
    let earlier = memo(move |_| {
        let current = current.get();
        sessions.with(|ids| {
            ids.iter()
                .filter(|id| Some(*id) != current.as_ref())
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    // 前のセッションの発言は増えないので、並びが変わったときだけ取る。
    let past = load(move || {
        let ids = earlier.get();
        async move {
            let mut pages = Vec::with_capacity(ids.len());
            for id in ids {
                pages.push(client::fetch_messages(&id, None, PAGE_LIMIT, Detail::Summary).await?);
            }
            Ok::<_, ClientError>(pages)
        }
    });

    // 今のセッションの最新のページを取る。開いたとき、つなぎ直したとき、送ったあとに呼ぶ。
    let error = RwSignal::new(None::<String>);
    let refresh = Callback::new(move |()| {
        let Some(session) = current.get_untracked() else {
            return;
        };
        spawn_local(async move {
            match client::fetch_messages(&session, None, PAGE_LIMIT, Detail::Summary).await {
                Ok(page) => {
                    if error.try_set(None).is_none() {
                        shared.chat.maybe_update(|chat| {
                            let ours = chat.is(&page.session);
                            chat.put_latest(page);
                            ours
                        });
                    }
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
        });
    });
    let stale = memo(move |_| shared.chat.with(Chat::stale));
    // 開き直すのは、セッションが替わったときだけ。出ている発言を消さないようにする。
    effect(move |_| {
        stale.get();
        if let Some(session) = current.get() {
            if !shared.chat.with_untracked(|c| c.is(&session)) {
                shared.chat.update(|c| c.open(session));
            }
            refresh.run(());
        }
    });
    // 共有の `chat` に別の画面の会話が残っていても、出さない。
    let ours = move |chat: &Chat| current.with(|id| id.as_ref().is_some_and(|id| chat.is(id)));

    // 省データの間は途中経過が届かないので、出さない。
    let saver = memo(move |_| shared.mode.get().mode == DataMode::Saver);
    effect(move |_| {
        if saver.get() {
            shared.chat.update(Chat::drop_partial);
        }
    });
    let partial = memo(move |_| {
        (!saver.get())
            .then(|| {
                shared
                    .chat
                    .with(|c| ours(c).then(|| c.partial().map(str::to_owned)).flatten())
            })
            .flatten()
    });

    let messages = move || {
        let mut list = Vec::new();
        past.data.with(|pages| {
            for page in pages.iter().flatten() {
                // 取り直す前の古い結果に、今のセッションが混じっていたら飛ばす。
                if earlier.with(|ids| ids.contains(&page.session)) {
                    let shown = page.messages.iter().filter(|m| chat::is_shown(m));
                    list.extend(
                        shown.map(|m| (page.session.clone(), std::sync::Arc::new(m.clone()))),
                    );
                }
            }
        });
        shared.chat.with(|c| {
            if ours(c) {
                let shown = c.messages().filter(|m| chat::is_shown(m));
                list.extend(shown.map(|m| (m.session.clone(), m.clone())));
            }
        });
        list
    };
    // 書き込みのカードに使う、ツールの結果。結果は呼び出しと別の発言に入っている。
    let tool_results = memo(move |_| {
        let list = messages();
        bot_cards::results(list.iter().map(|(_, m)| m.as_ref()))
    });
    let loaded = memo(move |_| {
        // dot にまだセッションがなければ、取るものはない。
        match current.get() {
            None => detail.data.with(Option::is_some),
            Some(_) => shared.chat.with(|c| ours(c) && c.loaded()),
        }
    });

    // 答えた判断待ちは、サービスの出来事でここから消える。
    let asks = memo(move |_| {
        let sent_to = sent_to.get();
        detail.data.with(|d| {
            let Some(d) = d else { return Vec::new() };
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| dot::asks(d, sent_to.as_ref(), &s.attention))
                    .unwrap_or_default()
            })
        })
    });

    // 開いたあと最初に出た発言と、そのあとの新しい発言は、一番下を見ているときだけ追いかける。
    let tail = memo(move |_| {
        let last = shared.chat.with(|c| {
            ours(c)
                .then(|| c.messages().last().map(|m| m.seq))
                .flatten()
        });
        let past = past.data.with(|p| p.as_ref().map(Vec::len));
        (
            last,
            past,
            partial.with(|p| p.as_ref().map(String::len)),
            asks.with(Vec::len),
            // 発言の下にスレッドへの入口の行が増えたとき。
            links.count(),
        )
    });
    follow_bottom(tail);
    // 会話を開いたとき・別のセッションに替わったときは、読んでいた位置を引き継がず、いちばん新しい
    // 発言まで送って追いかけを再開する。上へ戻って読んでいる間は、新しい発言が来ても動かさない。
    effect(move |previous: Option<Option<SessionId>>| {
        let now = current.get();
        if previous.is_some_and(|before| before != now) {
            scroll.jump_to_latest();
        }
        now
    });

    let coordinator = memo(move |_| {
        detail
            .data
            .with(|d| d.as_ref().map(|d| d.coordinator.clone()))
    });
    let working = memo(move |_| {
        let current = current.get();
        linked.with(|linked| {
            linked.iter().any(|(id, state)| {
                Some(id) == current.as_ref() && *state == Some(SessionState::Working)
            })
        })
    });
    // 未読：今のセッションを、見えているあいだ既読に保つ。区切りは今のセッションの発言の中にだけ置く
    // （前のセッションの発言は増えないので、既読の位置を持たない）。
    let said_here = memo(move |_| {
        let current = current.get();
        let busy = linked.with(|linked| {
            linked.iter().any(|(id, state)| {
                Some(id) == current.as_ref() && state.is_some_and(|s| s.in_turn())
            })
        });
        shared.chat.with(|c| {
            if !ours(c) {
                return Vec::new();
            }
            let list: Vec<_> = c.messages().map(|m| (m.seq, m.said_kind(), m.at)).collect();
            unread::said_in(&list, busy)
        })
    });
    let reading = memo(move |_| {
        let session = current.get()?;
        let loaded = said_here.with(|list| list.last().map(|(seq, _)| *seq));
        // 既読の位置は Deck が持つセッションだけ覚える。
        let seq = shared.snapshot.with(|s| {
            reads::owned(s.as_ref(), &session)
                .then(|| reads::latest_seq(s.as_ref(), &session, loaded))
        })?;
        Some(reads::Reading {
            key: unread::Key::Session(session),
            seq,
            posts: 0,
        })
    });
    let before = reads::keep_read(reading);
    // 新着の印を置く今のセッションの発言と、その印が「これより前にも新着があります」か。今のセッションの
    // 読み込んだ最初の人に向けた発言から新着で、その前の発言を読み込んでいなければ、区切りの代わりに
    // 断りをその発言の前に置く（上には前のセッションの発言が並ぶので、一覧の先頭ではなく）。
    let new_at = memo(move |_| {
        before.with(|before| {
            let (key, before) = before.as_ref()?;
            let unread::Key::Session(session) = key else {
                return None;
            };
            let has_older = shared.chat.with(|c| c.has_older());
            said_here.with(|list| match unread::new_at(before, list, has_older)? {
                unread::NewAt::Before(seq) => Some((session.clone(), seq, false)),
                unread::NewAt::Earlier => {
                    list.first().map(|(seq, _)| (session.clone(), *seq, true))
                }
            })
        })
    });

    let all_rows = memo(move |_| chat::group_rows(messages(), |(_, m)| chat::is_quiet(m)));
    let handing_off =
        memo(move |_| coordinator.with(|c| c.as_ref().is_some_and(|c| c.handing_off)));
    let id = memo(move |_| coordinator.with(|c| c.as_ref().map(|c| c.id.clone())));

    let failure = move || {
        detail
            .error
            .get()
            .or_else(|| past.error.get())
            .or_else(|| error.get())
    };

    // 入力欄の上の選択パネルに出す、現在のセッションの最新の未回答の問い。
    // 自由に書いて送ったときは、送れた時点で閉じる（順番待ちの文は一覧に入らないため）。
    let dismissed = RwSignal::new(None::<(SessionId, u32)>);
    let unanswered = memo(move |_| {
        let current = current.get()?;
        let items: Vec<_> = messages()
            .into_iter()
            .filter(|(s, _)| *s == current)
            .map(|(_, m)| (m.seq, m.role, m.text()))
            .collect();
        crate::dot::ask::pending_choices(&items).map(|(seq, c)| (current, seq, c))
    });
    let pending = memo(move |_| {
        let found = unanswered.get()?;
        let closed = dismissed.with(|d| d.as_ref() == Some(&(found.0.clone(), found.1)));
        (!closed).then_some(found)
    });

    let on_sent = Callback::new(move |session: SessionId| {
        if let Some((s, seq, _)) = unanswered.get_untracked() {
            dismissed.set(Some((s, seq)));
        }
        if current.get_untracked().as_ref() == Some(&session) {
            refresh.run(());
        } else {
            sent_to.set(Some(session));
        }
        sent.update(|n| *n = n.wrapping_add(1));
        scroll_to_bottom_in(pane);
    });
    // 選択肢を押したら、その番号と文を発言として送る。押した発言は (セッション, seq) で持つ。
    let choosing = RwSignal::new(false);
    // 送れたあと、答えが一覧に入るまで押せないようにする。
    let answer_pending = RwSignal::new(None::<(SessionId, u32)>);
    let choice_error = RwSignal::new(None::<((SessionId, u32), String)>);
    let choice_key = StoredValue::new(RetryKey::<(SessionId, u32, String)>::default());
    let choice_locked = Signal::derive(move || {
        choosing.get()
            || handing_off.get()
            || id.with(Option::is_none)
            || answer_pending.with(|p| {
                p.as_ref().is_some_and(|(session, seq)| {
                    current.with(|c| c.as_ref() == Some(session))
                        && answer_of(&messages(), session, *seq).is_none()
                })
            })
    });
    let choose = Callback::new(move |(session, seq, text): (SessionId, u32, String)| {
        let Some(id) = id.get_untracked() else { return };
        if choice_locked.get_untracked() {
            return;
        }
        let which = (session, seq, text);
        let Some(key) = choice_key.try_update_value(|a| a.key_for(&which, client::new_key)) else {
            return;
        };
        choosing.set(true);
        choice_error.set(None);
        spawn_local(async move {
            let (session, seq, text) = which;
            match client::send_to_coordinator(&id, &text, Vec::new(), key).await {
                Ok(outcome) => {
                    choice_key.try_update_value(RetryKey::clear);
                    answer_pending.try_set(Some((session, seq)));
                    on_sent.try_run(outcome.session);
                }
                Err(failure) => {
                    choice_error.try_set(Some((
                        (session, seq),
                        format!("送れませんでした：{failure}"),
                    )));
                }
            }
            choosing.try_set(false);
        });
    });

    let panel_items = memo(move |_| pending.get().map(|(_, _, c)| c));
    let panel_error = Signal::derive(move || {
        let (session, seq, _) = pending.get()?;
        choice_error.with(|e| {
            e.as_ref()
                .filter(|(at, _)| *at == (session.clone(), seq))
                .map(|(_, m)| m.clone())
        })
    });
    let panel_send = Callback::new(move |text: String| {
        if let Some((session, seq, _)) = pending.get_untracked() {
            choose.run((session, seq, text));
        }
    });

    let feed = view! {
        {move || {
            coordinator
                .with(|c| c.as_ref().and_then(|c| c.last_error.clone()))
                .map(|error| view! { <p class="notice notice-amber">"定期整理に失敗した: "{error}</p> })
        }}
        {move || failure().map(|m| view! { <p class="notice notice-error" role="alert">{m}</p> })}
        {move || {
            (!loaded.get() && failure().is_none())
                .then(|| view! { <p class="weak">"読み込み中…"</p> })
        }}
        {move || {
            (loaded.get() && messages().is_empty())
                .then(|| view! { <p class="weak">"まだ会話はありません。"</p> })
        }}
        <ol class="posts" aria-label="bot との会話">
            <For
                each=move || all_rows.with(|rows| dated_rows(rows))
                key=|(key, _)| key.clone()
                children=move |(_, entry)| match entry {
                    Dated::Day(date) => view! { <DayBreak date=date /> }.into_any(),
                    Dated::Item(chat::Row::One((session, message))) => {
                    // 押して答えられるのは、今のセッションの bot の発言だけ。
                    // 前のセッションの発言には答えが入らないので、最初から押せなくする。
                    if message.role == deck_api::MessageRole::Assistant {
                        provide_context(BodyView(body_view));
                        provide_context(ChoiceAnswer {
                            sending: choice_locked,
                            answered: Signal::derive({
                                let (session, seq) = (session.clone(), message.seq);
                                move || {
                                    if current.with(|c| c.as_ref() != Some(&session)) {
                                        return Some(String::new());
                                    }
                                    answer_of(&messages(), &session, seq)
                                }
                            }),
                            error: Signal::derive({
                                let which = (session.clone(), message.seq);
                                move || {
                                    choice_error.with(|e| {
                                        e.as_ref()
                                            .filter(|(at, _)| *at == which)
                                            .map(|(_, m)| m.clone())
                                    })
                                }
                            }),
                            send: Callback::new({
                                let (session, seq) = (session.clone(), message.seq);
                                move |text: String| choose.run((session.clone(), seq, text))
                            }),
                        });
                    }
                        let cards = message.clone();
                        let here = (session.clone(), message.seq);
                        let mark = move || {
                            new_at.with(|d| {
                                d.as_ref()
                                    .filter(|(session, seq, _)| (session, *seq) == (&here.0, here.1))
                                    .map(|(_, _, earlier)| *earlier)
                            })
                        };
                        view! {
                            {move || match mark() {
                                Some(false) => Some(view! { <NewBreak /> }.into_any()),
                                Some(true) => Some(view! { <EarlierNew /> }.into_any()),
                                None => None,
                            }}
                            <Message shared=shared session=StoredValue::new(session) channel=channel message=message assistant="bot" />
                            <BotCards shared=shared message=cards results=tool_results />
                        }.into_any()
                    }
                    Dated::Item(chat::Row::Quiet(list)) => {
                        let first = (list[0].0.clone(), list[0].1.seq);
                        view! {
                            <QuietGroup shared=shared channel=channel first=first.clone() rows=all_rows busy=Signal::from(working) assistant="bot" />
                            <QuietBotCards shared=shared first=first rows=all_rows results=tool_results />
                        }.into_any()
                    }
                }
            />
            {move || {
                partial.get().map(|text| view! {
                    <li class="card post">
                        <p class="meta">"bot・返答中"</p>
                        {markdown_view(&text)}
                    </li>
                })
            }}
        </ol>
        {move || {
            (working.get() && partial.with(Option::is_none))
                .then(|| view! { <p class="weak" role="status">"bot が考えています…"</p> })
        }}
        <section class="posts" aria-label="bot の判断待ち">
            <For
                each=move || asks.get()
                key=crate::answer::row_key
                children=|item| view! { <AttentionCard item=item /> }
            />
        </section>
    };
    let notice = move || {
        handing_off
            .get()
            .then(|| view! { <p class="weak" role="status">"定期整理の途中です。送った文は、終わってから順に渡します。"</p> })
    };
    let composer = view! {
        {notice}
        <DotComposer
            shared=shared
            id=id
            draft_key=draft_key
            on_sent=on_sent
        >
            <ChoicePanel pending=panel_items locked=choice_locked error=panel_error send=panel_send />
        </DotComposer>
    };
    if own_scroll {
        view! {
            <div class="chat-scroll" node_ref=scroll.node on:scroll=move |_| scroll.on_scroll()>
                {feed}
            </div>
            <div class="chat-foot">
                <Show when=move || scroll.away.get()>
                    <button type="button" class="jump-latest" on:click=click_fn(move |_| scroll.jump_to_latest())>
                        "最新へ ↓"
                    </button>
                </Show>
                {composer}
            </div>
        }
        .into_any()
    } else {
        view! { {feed} {composer} }.into_any()
    }
}

/// この発言のあとに利用者が送った最初の発言（同じセッションの中）。選択肢への答えとみなす。
fn answer_of(
    list: &[(SessionId, std::sync::Arc<deck_api::ConversationMessage>)],
    session: &SessionId,
    seq: u32,
) -> Option<String> {
    list.iter()
        .find(|(s, m)| s == session && m.seq > seq && is_user_text(m))
        .map(|(_, m)| m.text())
}

/// 選択肢への答えとして数える発言か。Deck の知らせとツールの結果だけの発言は含めない。
fn is_user_text(message: &deck_api::ConversationMessage) -> bool {
    crate::choices::counts_as_answer(message.role, &message.text())
}

/// 送る欄。送っている途中でも次の文を押せる（押した順に1つずつ送る）。bot が作業中・定期整理の
/// 途中なら、サービスが順番待ちにため、その一覧を入力欄の上に出す。送れなかったら、同じ鍵で送り直す。
#[component]
fn DotComposer(
    shared: Shared,
    id: Memo<Option<CoordinatorId>>,
    /// 書きかけの文を会話ごとに分ける鍵。
    draft_key: String,
    /// 送れたら、送った先のセッションを渡す。
    on_sent: Callback<SessionId>,
    /// 入力欄のすぐ上に置くもの（選択パネル）。
    children: Children,
) -> impl IntoView {
    use crate::outbox::{Outbox, Pending};
    use crate::view::composer::{Composer, Draft};
    use crate::view::send_queue::{
        OutboxView, QueueOwner, QueuedMessages, drain_outbox, resume_on_connect,
    };

    let draft = Draft::new(Some(draft_key));
    // 右の欄（画面の欄）で選んだ要素の引用が届いたら、入力欄の末尾に足す。
    if let Some(quotes) = use_context::<crate::view::ui_pick::Quotes>() {
        effect(move |_| {
            if quotes.arrived() {
                quotes.drain_into(draft);
            }
        });
    }
    let outbox = RwSignal::new(Outbox::default());
    let running = RwSignal::new(false);
    // 画面を移るとき、まだ送っていない文（順番待ちに残った文）は下書きとして残す。戻ってきたら欄に戻る。
    // 送っている途中の文は、届いたかどうか分からないので戻さない。
    on_cleanup(move || {
        let in_flight = running.try_get_untracked().unwrap_or(false);
        draft.keep_unsent(outbox, in_flight);
    });
    // 送れたら増やして、順番待ちを取り直す。
    let reload = RwSignal::new(0_u32);

    let drain = move || {
        let Some(target) = id.get_untracked() else {
            return;
        };
        drain_outbox(
            outbox,
            running,
            move |next: Pending| {
                let target = target.clone();
                async move {
                    client::send_to_coordinator(&target, &next.text, next.attachments, next.key)
                        .await
                }
            },
            Callback::new(move |outcome: deck_api::CoordinatorSendOutcome| {
                reload.update(|n| *n = n.wrapping_add(1));
                on_sent.run(outcome.session);
            }),
        );
    };
    // つながらずに待っている文は、つながり直したら押した順に送る（#219）。
    resume_on_connect(shared, outbox, drain);
    // 押せるかどうか（空でない、写真を上げ終えた、送り先の dot が分かっている）は入力欄の部品が確かめる。
    let send = Callback::new(move |()| {
        outbox.update(|o| o.push_with(draft.text(), draft.staged().take(), client::new_key()));
        draft.clear();
        drain();
    });

    view! {
        <div class="composer composer-bot">
            <QueuedMessages
                shared=shared
                owner=Signal::derive(move || id.get().map(QueueOwner::Coordinator))
                reload=reload
            />
            <OutboxView
                outbox=outbox
                on_retry=Callback::new(move |()| {
                    outbox.update(Outbox::retry);
                    drain();
                })
                on_discard=Callback::new(move |back: crate::outbox::Unsent| draft.put_back(&back))
            />
            {children()}
            <Composer
                draft=draft
                on_send=send
                label="bot への本文"
                placeholder="bot に書く…（Ctrl+Enter で送信）"
                blocked=Signal::derive(move || id.with(Option::is_none))
            />
        </div>
    }
}
