//! 送る欄の上に出す、順番待ちの発言。
//!
//! 相手が作業中などで、サービスがまだ渡していない発言を「順番待ち」の印つきで並べる。渡す前なら、
//! 書き直しと取り消しができる。一覧はサービスから取り、送ったとき（`reload`）と、残りがあるあいだに
//! 全体の版（`rev`）が進んだとき（ターンの終わりで渡ったかもしれない）に取り直す。続きを送れる Codex の会話では、
//! 残りがなくても、版が進んだら取り直す（[`marked::rereads`]）。
//!
//! 渡そうとして断られた発言と、届いたか分からない発言には、わけと「もう一度送る」を出す（#90。
//! [`crate::outbox::marked`]）。

use std::future::Future;

use deck_api::{
    CoordinatorId, PausedHold, QueuedMessage, QueuedMessageId, QueuedMessageList, SessionId,
    WaitHold,
};
use leptos::html::{Button, Div, Li};
use leptos::prelude::*;

use crate::base::{ClientError, Connection};
use crate::chat;
use crate::client;
use crate::outbox::marked::{self, Look, Resend, ResendKeys, Resent};
use crate::outbox::{Fetches, Outbox, Pending, Settled, Unsent, WAITING_NOTE, keep_editing};
use crate::sync::Shared;
use crate::view::load::paced;
use crate::view::small::{For, Show, change_fn, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

/// 相手が終わってから、サービスが順番待ちを消し終えるのを待つ間（ミリ秒）。
const LEFT_MS: i32 = 3_000;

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
    /// 相手を Deck の更新のために止めているなら、続きをまだ頼めないわけ（なければ中は `None`）。
    #[prop(optional)]
    paused: Option<Signal<Option<Option<PausedHold>>>>,
    /// 順番待ちの文が1つ以上あるかを、ここへ書く。
    #[prop(optional)]
    any: Option<RwSignal<bool>>,
    /// もう続きを送れない Codex の会話か（[`chat::codex_over`]）。
    #[prop(into, default = Signal::stored(false))]
    over: Signal<bool>,
    /// Codex の会話か。空の一覧も取り直し（[`marked::rereads`]）、書き直している間に渡った行をそう見せる。
    #[prop(into, default = Signal::stored(false))]
    codex: Signal<bool>,
    /// 「もう一度送る」が受け付けられたら呼ぶ（消えるボタンにあった焦点を移すのに使う）。
    #[prop(optional)]
    on_resent: Option<Callback<()>>,
) -> impl IntoView {
    let items = RwSignal::new(Vec::<QueuedMessage>::new());
    if let Some(any) = any {
        effect(move |_| {
            any.try_set(!items.with(Vec::is_empty));
        });
    }
    // 相手の手が空いても渡せないわけ。
    let hold = RwSignal::new(None::<WaitHold>);
    // 書き直しと取り消しができなかった理由。一覧の取り直しでは消さない（読む前に消えるため）。
    let error = RwSignal::new(None::<String>);
    // 一覧を取れなかった理由。
    let unread = RwSignal::new(None::<String>);
    // 書き直している発言と、その下書き。
    let editing = RwSignal::new(None::<(QueuedMessageId, String)>);
    // 書き直している間に一覧から消え、欄だけを残している発言。
    let left = RwSignal::new(None::<QueuedMessageId>);
    // 「もう一度送る」の確かめを出している発言と、送り直しの鍵、受け付けられた後の確かめ。
    let asking = RwSignal::new(None::<QueuedMessageId>);
    let keys = StoredValue::new(ResendKeys::default());
    let resent = StoredValue::new(Resent::default());
    // 古い応答で新しい一覧を上書きしないようにする。
    let fetches = StoredValue::new(Fetches::default());
    // 一覧が空の間に、文が渡されたかもしれない出来事があった。最初の応答を待つ間のものは、応答の中身より新しい。
    let passed = StoredValue::new(false);
    let ask_again = StoredValue::new(None::<Callback<()>>);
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
        passed.try_set_value(false);
        spawn_local(async move {
            let result = fetch(&owner).await;
            if fetches.try_update_value(|f| f.accept(ticket)) != Some(true) {
                return;
            }
            match result {
                Ok(list) => {
                    let late =
                        !list.messages.is_empty() && passed.try_get_value().unwrap_or_default();
                    let editing = editing
                        .try_with_untracked(|e| e.as_ref().map(|(id, _)| id.clone()))
                        .flatten();
                    keys.try_update_value(|keys| keys.forget_sent(&list.messages));
                    if let Some(Some(said)) =
                        resent.try_update_value(|r| r.check(ticket, &list.messages))
                    {
                        error.try_set(Some(said.into()));
                    }
                    // もう確かめの要らない文なら、確かめを閉じる（次に同じ文が不明になったとき、開いたまま出さない）。
                    let still_asks = |id: &QueuedMessageId| {
                        list.messages.iter().any(|m| {
                            m.id == *id && Look::of(m, false).resend == Some(Resend::AfterAsking)
                        })
                    };
                    if asking.try_with_untracked(|a| a.as_ref().is_some_and(|a| !still_asks(a)))
                        == Some(true)
                    {
                        asking.try_set(None);
                    }
                    left.try_set(marked::left_behind(
                        &list.messages,
                        editing.as_ref(),
                        codex.try_get_untracked().unwrap_or_default(),
                    ));
                    items.try_update(|shown| {
                        *shown = keep_editing(shown, list.messages, editing.as_ref());
                    });
                    hold.try_set(list.hold);
                    unread.try_set(None);
                    if late && let Some(again) = ask_again.try_get_value().flatten() {
                        again.try_run(());
                    }
                }
                Err(failure) => {
                    unread.try_set(Some(format!("順番待ちを取れません：{failure}")));
                }
            }
        });
    };
    ask_again.set_value(Some(Callback::new(move |()| refetch())));
    // 順番待ちが渡されたかもしれないとき。`codex` は、空の一覧も取り直す会話か。
    let maybe_passed = move |codex: bool| match items.try_with_untracked(Vec::is_empty) {
        Some(empty)
            if marked::rereads(empty, codex, over.try_get_untracked().unwrap_or_default()) =>
        {
            refetch()
        }
        Some(_) => drop(passed.try_set_value(true)),
        // 画面を移った。
        None => {}
    };
    effect(move |previous: Option<Option<QueueOwner>>| {
        let now = owner.get();
        reload.track();
        // 持ち主が替わったら、前の持ち主の一覧と、返ってきていない応答を捨てる。
        if previous.is_some_and(|before| before != now) {
            fetches.update_value(Fetches::forget);
            resent.set_value(Resent::default());
            items.set(Vec::new());
            unread.set(None);
        }
        // 前の文の「できませんでした」は、閉じるか、次の文を送るか、持ち主が替わるまで出す。
        error.set(None);
        refetch();
        now
    });
    let rev = memo(move |_| shared.snapshot.with(|s| s.as_ref().map(|s| s.rev)));
    // 版はどの企画の出来事でも進み、エージェントが並んで動く間は1秒に何度も変わるので、まとめる。
    // 前の実行の会話も、渡せないわけが変わるので取り直す。
    let advanced = paced(shared, move || follow(rev));
    effect(move |seen: Option<()>| {
        advanced.track();
        if seen.is_some() {
            maybe_passed(codex.get_untracked());
        }
    });

    // 受け取れなくなったときに、サービスが順番待ちを消していることがある。「終わった」が先に届き、消すのはその
    // あとなので、少しおいてもう一度取り直す。
    effect(move |was: Option<bool>| {
        let now = stuck.get();
        if now && was != Some(true) {
            // 開いたときにもう終わっていれば、最初の一覧は上で取っている。
            if was.is_some() {
                refetch();
            }
            spawn_local(async move {
                client::sleep(LEFT_MS).await;
                maybe_passed(false);
            });
        }
        now
    });

    // 順番待ちの文が渡されると、会話に新しい発言が増える。版（`rev`）が進まない渡し方でも欄から消えるよう、
    // 会話の最後の発言が変わったときも取り直す。まとめていないので、空の一覧はここでは取り直さない。
    let last_seq = memo(move |_| {
        shared
            .chat
            .with(|c| c.messages().last().map(|m| (m.session.clone(), m.seq)))
    });
    effect(move |seen: Option<()>| {
        follow(last_seq);
        if seen.is_some() {
            maybe_passed(false);
        }
    });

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
            error.try_set(
                client::cancel_queued_message(&id)
                    .await
                    .err()
                    .map(|failure| format!("取り消せませんでした：{failure}")),
            );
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
    let resend = move |id: QueuedMessageId, row: NodeRef<Li>, button: NodeRef<Button>| {
        if busy.get_untracked() {
            return;
        }
        let Some(key) = keys.try_update_value(|keys| keys.key_for(&id, client::new_key)) else {
            return;
        };
        let before = items.with_untracked(|i| i.iter().find(|m| m.id == id).cloned());
        busy.set(true);
        spawn_local(async move {
            let result = client::resend_queued_message(&id, key).await;
            let failed = keys
                .try_update_value(|keys| keys.settle(&id, &result))
                .flatten();
            if failed.is_none()
                && let Some(from) = fetches.try_with_value(Fetches::upcoming)
            {
                resent.try_update_value(|r| r.accepted(before, from));
            }
            error.try_set(failed);
            asking.try_set(None);
            busy.try_set(false);
            // ボタンが押せるように戻ってから、焦点を戻す。待つ間にほかへ移していれば動かさない。
            request_animation_frame(move || {
                if !focus_free(row) {
                    return;
                }
                if result.is_ok() {
                    if let Some(done) = on_resent {
                        done.try_run(());
                    }
                } else if let Some(button) = button.try_get_untracked().flatten() {
                    let _ = button.focus();
                }
            });
            refetch();
        });
    };

    let item = move |message: QueuedMessage| {
        let id = StoredValue::new(message.id.clone());
        let look = memo({
            let message = message.clone();
            // 印が変わっても行は作り直さないので（[`marked::row_key`]）、今の一覧から決め直す。
            move |before: Option<&Look>| {
                items
                    .with(|items| {
                        left.with(|l| Look::now(items, &message.id, over.get(), l.as_ref()))
                    })
                    .or_else(|| before.cloned())
                    .unwrap_or_else(|| Look::of(&message, over.get()))
            }
        });
        let can_save = move || look.with(|l| l.edit);
        // 渡そうとした発言のわけの `id`（「もう一度送る」の説明として読み上げる）。
        let said_id = StoredValue::new(format!("queued-said-{}", message.id));
        let row = NodeRef::<Li>::new();
        let resend_button = NodeRef::<Button>::new();
        let ask_panel = NodeRef::<Div>::new();
        let asks = move || look.with(|l| l.resend == Some(Resend::AfterAsking));
        let is_asking = move || {
            asks() && asking.with(|a| a.as_ref().is_some_and(|a| id.with_value(|id| a == id)))
        };
        let is_editing =
            move || editing.with(|e| e.as_ref().is_some_and(|(e, _)| id.with_value(|id| e == id)));
        let text = StoredValue::new(message.text.clone());
        let start = move |_| {
            editing.set(Some((id.get_value(), text.get_value())));
        };
        view! {
            <li class="card post queued-post" node_ref=row data-ui="queued-message">
                <p class="meta">
                    <span class="chip chip-warn">{move || look.with(|l| l.chip)}</span>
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
                        on:input=change_fn(move |ev| {
                            let value = event_target_value(&ev);
                            editing.update(|e| if let Some((_, t)) = e { *t = value });
                        })
                        on:keydown=move |ev| {
                            if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) && !ev.is_composing() {
                                ev.prevent_default();
                                if untrack(can_save) {
                                    save();
                                }
                            }
                        }
                    ></textarea>
                </Show>
                {move || look.with(|l| l.said.clone()).map(|said| view! {
                    <p class="hint queued-text" id=said_id.get_value() role="status" data-ui="queued-said">{said}</p>
                })}
                <Show when=move || is_editing() || look.with(Look::has_actions)>
                    <div class="actions">
                        <Show when=move || !is_editing() && look.with(|l| l.resend.is_some())>
                            <button
                                type="button"
                                node_ref=resend_button
                                data-ui="queued-resend"
                                aria-describedby=said_id.get_value()
                                aria-expanded=move || asks().then(|| is_asking().to_string())
                                disabled=move || busy.get()
                                // 続けて押した2つ目（ダブルクリック）は、確かめの文を読んでいないので数えない。
                                on:click=click_fn(move |ev| {
                                    if ev.detail() > 1 {
                                        return;
                                    }
                                    if !untrack(asks) {
                                        resend(id.get_value(), row, resend_button);
                                    } else if untrack(is_asking) {
                                        asking.set(None);
                                    } else {
                                        asking.set(Some(id.get_value()));
                                        reveal(ask_panel);
                                    }
                                })
                            >
                                "もう一度送る"
                            </button>
                        </Show>
                        <Show
                            when=is_editing
                            fallback=move || view! {
                                <Show when=move || look.with(|l| l.edit)>
                                    <button type="button" disabled=move || busy.get() on:click=click_fn(start)>"書き直す"</button>
                                </Show>
                            }
                        >
                            <button
                                type="button"
                                class="primary"
                                disabled=move || busy.get() || !can_save() || editing.with(|e| e.as_ref().is_none_or(|(_, t)| t.trim().is_empty()))
                                on:click=click_fn(move |_| save())
                            >
                                "保存"
                            </button>
                            <button type="button" on:click=click_fn(move |_| {
                                editing.set(None);
                                error.set(None);
                                // 書き直している間に渡されていれば、残していた行を外す。
                                refetch();
                            })>"やめる"</button>
                        </Show>
                        <Show when=move || look.with(|l| l.cancel)>
                            <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| cancel(id.get_value()))>
                                "取り消す"
                            </button>
                        </Show>
                    </div>
                </Show>
                <Show when=is_asking>
                    <div class="tell-now" node_ref=ask_panel role="group" aria-label="もう一度送るの確かめ" data-ui="queued-resend-confirm">
                        <p role="status">{marked::RESEND_NOTE}</p>
                        <div class="actions">
                            <button
                                type="button"
                                class="primary"
                                disabled=move || busy.get()
                                on:click=click_fn(move |ev| {
                                    if ev.detail() <= 1 {
                                        resend(id.get_value(), row, resend_button);
                                    }
                                })
                            >
                                "確かめたので送る"
                            </button>
                            <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| {
                                asking.set(None);
                                if let Some(button) = resend_button.get_untracked() {
                                    let _ = button.focus();
                                }
                            })>"やめる"</button>
                        </div>
                    </div>
                </Show>
            </li>
        }
    };

    view! {
        <Show when=move || !items.with(Vec::is_empty) || error.with(Option::is_some) || unread.with(Option::is_some)>
            <section class="queued" aria-label="順番待ちの文">
                <ol class="posts">
                    <For each=move || items.get() key=marked::row_key children=item />
                </ol>
                {move || {
                    // 欄だけを残している行は数えない。
                    let (waiting, held) = items.with(|items| left.with(|left| {
                        let rest = || marked::waiting(items, left.as_ref());
                        (rest().count(), marked::note(rest(), over.get()))
                    }));
                    let paused = paused.and_then(|paused| paused.get());
                    let note = held.map_or_else(
                        || chat::queue_note(hold.get(), paused, stuck.get(), waiting),
                        str::to_owned,
                    );
                    (waiting > 0).then(|| view! { <p class="hint" data-ui="queue-note">{note}</p> })
                }}
                {[error, unread].map(|said| {
                    move || said.get().map(|m| view! {
                        <p class="notice notice-error" role="alert">
                            {m}
                            <button type="button" class="notice-action" on:click=click_fn(move |_| said.set(None))>"閉じる"</button>
                        </p>
                    })
                })}
            </section>
        </Show>
    }
}

/// 焦点が落ちているか、`row` の中に残っているか（ほかへ移していれば偽）。
fn focus_free(row: NodeRef<Li>) -> bool {
    let document = document();
    document.active_element().is_none_or(|active| {
        document.body().is_some_and(|body| *body == active)
            || !active.is_connected()
            || (row.try_get_untracked().flatten()).is_some_and(|row| row.contains(Some(&active)))
    })
}

/// 出した確かめの欄を、見える所へ送る（順番待ちは、長いと中で送る）。
pub(super) fn reveal(panel: NodeRef<Div>) {
    request_animation_frame(move || {
        if let Some(panel) = panel.try_get_untracked().flatten() {
            let nearest = web_sys::ScrollIntoViewOptions::new();
            nearest.set_block(web_sys::ScrollLogicalPosition::Nearest);
            panel.scroll_into_view_with_scroll_into_view_options(&nearest);
        }
    });
}

/// つながるのを待っている文を、ひとりでに送り直すまでの間（[`crate::view::answer`] の判断待ちの答えと同じ）。
/// 出来事のストリームがつながり直したときと、回線が戻ったときは、待たずに送る（[`resume_on_connect`]）。
const RETRY_MS: i32 = 15_000;
/// 待っている間に、待ちが解かれた（つながった・取りやめた・今すぐ送るを押した）かを見る間隔。
const WATCH_MS: i32 = 1_000;

/// `outbox` の文を、押した順に1つずつ送る。送っている途中なら何もしない（その送信が続きを送る）。
///
/// サービスに届かなければ、つながるのを待つ（#219）。待っている間に押した文は後ろに並び、先に送らない。
/// つながったら（[`resume_on_connect`]）、または少しおきに、同じ鍵で送り直す。つながったうえで断られたら
/// 残りを止め、[`OutboxView`] の「送り直す」を待つ。
pub fn drain_outbox<T, F, Fut>(
    outbox: RwSignal<Outbox>,
    running: RwSignal<bool>,
    send: F,
    on_sent: Callback<T>,
) where
    T: 'static,
    F: Fn(Pending) -> Fut + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    drain_outbox_then(outbox, running, send, on_sent, Callback::new(|()| {}));
}

/// [`drain_outbox`] と同じ。送った結果が決まるたび（受け取られた・待ちに入った・断られた）に
/// `on_settled` を呼ぶ（送る欄へ焦点を戻すのに使う）。
pub fn drain_outbox_then<T, F, Fut>(
    outbox: RwSignal<Outbox>,
    running: RwSignal<bool>,
    send: F,
    on_sent: Callback<T>,
    on_settled: Callback<()>,
) where
    T: 'static,
    F: Fn(Pending) -> Fut + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    if running.get_untracked() {
        return;
    }
    running.set(true);
    spawn_local(async move {
        loop {
            let Some(next) = outbox.try_with_untracked(Outbox::next).flatten() else {
                // 待っていなければ（空、断られた）終わる。待っていれば、つながるまで見張る。
                if outbox.try_with_untracked(Outbox::waiting) != Some(true) {
                    break;
                }
                if !wait_until_resumed(outbox).await {
                    break;
                }
                continue;
            };
            let result = send(next).await;
            let Some(settled) = outbox.try_update(|o| o.settle(&result)) else {
                // 画面を移って片付いた。
                break;
            };
            if settled == Settled::Sent
                && let Ok(value) = result
            {
                on_sent.try_run(value);
            }
            on_settled.try_run(());
        }
        running.try_set(false);
    });
}

/// つながるのを待っている `outbox` を見張る。待ちが解かれたら（つながった・取りやめた・今すぐ送るを押した）
/// すぐ、解かれなければ [`RETRY_MS`] たったら待ちを解いて `true` を返す。画面が片付いたら `false`。
async fn wait_until_resumed(outbox: RwSignal<Outbox>) -> bool {
    let mut waited = 0;
    while waited < RETRY_MS {
        client::sleep(WATCH_MS).await;
        waited += WATCH_MS;
        match outbox.try_with_untracked(Outbox::waiting) {
            None => return false,
            Some(false) => return true,
            Some(true) => {}
        }
    }
    outbox.try_update(Outbox::resume).is_some()
}

/// 出来事のストリームがつながり直したら、つながるのを待っている文を押した順に送る。回線が戻ったとき
/// （`online`）もストリームを開き直すので、ここで分かる。送る欄の部品の中で呼ぶ。
pub fn resume_on_connect(shared: Shared, outbox: RwSignal<Outbox>, drain: impl Fn() + 'static) {
    let online = memo(move |_| shared.connection.with(|c| matches!(c, Connection::Online)));
    effect(move |seen: Option<()>| {
        if online.get() && seen.is_some() && outbox.try_update(Outbox::resume) == Some(true) {
            drain();
        }
    });
}

/// 「新しいセッションで始める」のボタンの目印。
pub const RESTART_UI: &str = "outbox-restart";

/// まだサービスが受け取っていない文。つながらずに待っていれば「未送信 N 件」と、つながったら押した順に
/// 送ることを出す。送れなかったら、送り直すか取りやめるかを選ぶ。どちらでも、取りやめれば欄に書き戻す
/// （レビューのコメントをまとめた文は書き戻さない）。
#[component]
pub fn OutboxView(
    outbox: RwSignal<Outbox>,
    on_retry: Callback<()>,
    /// 取りやめた文（押した順に空行でつないだもの）を渡す。送る欄に書き戻す。
    on_discard: Callback<Unsent>,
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
    let waiting = move || outbox.with(Outbox::waiting);
    let held = move || waiting() || outbox.with(|o| o.failed().is_some());
    // 先頭の文の印。後ろの文はまだ送っていない。
    let mark = move |first: bool| {
        if first && outbox.with(Outbox::unconfirmed) {
            "届いたか不明"
        } else if held() {
            "未送信"
        } else {
            "送信中"
        }
    };
    // 届いたか分からない文を、届いていたと見て外し、残りを送る。
    let took = move |_| {
        outbox.try_update(Outbox::sent);
        on_retry.run(());
    };
    let discard = move |_| {
        let text = outbox.try_update(Outbox::discard).unwrap_or_default();
        on_discard.run(text);
    };
    let photo_note = move || {
        outbox.with(|o| o.items().iter().any(|p| !p.attachments.is_empty())).then(|| view! {
            <p class="hint">"写真つきの文を取りやめると、写真は外れます。書き戻したあとで選び直してください。"</p>
        })
    };
    view! {
        <Show when=move || !outbox.with(Outbox::is_empty)>
            <section class="queued outbox" class:outbox-waiting=waiting aria-label="まだ送っていない文">
                {move || waiting().then(|| view! {
                    <p class="outbox-count" role="status" data-ui="outbox-waiting">
                        <span class="chip chip-warn">{move || format!("未送信 {} 件", outbox.with(Outbox::len))}</span>
                        {move || if outbox.with(Outbox::needs_press) {
                            "　サービスにつながりませんでした。「今すぐ伝える」の文は、ひとりでには送りません。今も割り込むなら「今すぐ送る」を押してください。"
                        } else {
                            "　サービスにつながっていません。つながったら、押した順に送ります。"
                        }}
                    </p>
                })}
                <ol class="posts">
                    {move || outbox.with(Outbox::items).into_iter().enumerate().map(|(at, p)| (at, p.text, p.attachments.len(), p.interrupt)).map(|(at, text, images, now)| view! {
                        <li class="card post queued-post">
                            <p class="meta">
                                <span class="chip">
                                    {move || mark(at == 0)}
                                </span>
                                {now.then(|| view! { " "<span class="chip">"今すぐ伝える"</span> })}
                            </p>
                            <p class="queued-text">{text}</p>
                            {(images > 0).then(|| view! { <p class="weak">{format!("写真 {images} 枚つき")}</p> })}
                        </li>
                    }).collect_view()}
                </ol>
                {move || waiting().then(|| view! {
                    <p class="hint" data-ui="outbox-maybe-sent">{WAITING_NOTE}</p>
                    <p class="hint">"ページを閉じると、送っていない文は消えます（端末には残しません）。"</p>
                    {photo_note()}
                    <div class="actions">
                        <button type="button" on:click=click_fn(move |_| on_retry.run(()))>"今すぐ送る"</button>
                        <button type="button" data-ui="outbox-discard" on:click=click_fn(discard)>"取りやめて書き戻す"</button>
                    </div>
                })}
                {move || outbox.with(|o| o.failed().filter(|_| o.unconfirmed()).map(str::to_owned)).map(|reason| view! {
                    <p class="notice notice-error" role="alert">{reason}</p>
                    <p class="hint">"もう一度送ると、2回届くことがあります。会話に返事が出ていないか見てから決めてください。"</p>
                    {photo_note()}
                    <div class="actions" data-ui="outbox-unconfirmed">
                        <button type="button" on:click=click_fn(took)>"届いていたので外す"</button>
                        <button type="button" data-ui="outbox-discard" on:click=click_fn(discard)>
                            "欄に書き戻す"
                        </button>
                    </div>
                })}
                {move || outbox.with(|o| o.failed().filter(|_| !o.unconfirmed()).map(str::to_owned)).map(|reason| view! {
                    <p class="notice notice-error" role="alert">{reason}</p>
                    {photo_note()}
                    {restart().map(|_| view! {
                        <p class="hint">"このセッションはもう続きを受けられません。新しいセッションを始めて、この文をそこへ送れます。"</p>
                    })}
                    <div class="actions">
                        {restart().map(|on_restart| view! {
                            <button type="button" class="primary" data-ui=RESTART_UI on:click=click_fn(move |_| on_restart.run(()))>
                                "新しいセッションで始める"
                            </button>
                        })}
                        <button
                            type="button"
                            class:primary=move || restart().is_none()
                            on:click=click_fn(move |_| on_retry.run(()))
                        >
                            "送り直す"
                        </button>
                        <button type="button" data-ui="outbox-discard" on:click=click_fn(discard)>
                            "取りやめて書き戻す"
                        </button>
                    </div>
                })}
            </section>
        </Show>
    }
}
