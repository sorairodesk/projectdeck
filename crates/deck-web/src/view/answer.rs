//! 判断待ち1件の中身と、回答の欄。渡した判断待ちだけで動くので、一覧の外の画面にも置ける。
//!
//! 閉じた判断待ちは出来事で一覧から消える。ここは送るだけで、手元の状態は書き換えない。
//!
//! # 1つ選択は1タップで答える
//!
//! 1つ選択の判断待ちは、肢を押すとすぐには送らず、端末の中で [`answer::UNDO_MS`]（4秒）持ってから送る。
//! そのあいだだけ「取り消す」で取り消せ、ほかの肢を押せば替えられる（時間は数え直す）。送ったあとは
//! エージェントがすぐ動き出すので取り消せない。複数選択・文章・取り下げは「回答する」などのボタンで送り、
//! 権限の確認（[`PermissionAnswer`]）の作りは変えない。
//!
//! 送る待ちの答えは、回答の欄（パネル）ではなくアプリが持つ（[`holds`]）。見張りは [`install`] で
//! アプリの初めに1度だけ付ける（どの画面を開いていても動く）。決まりは次のとおりで、押した答えを
//! 黙って捨てることはない。
//!
//! - **画面を移っても**送る待ちは続き、期限が来れば送る。同じ判断待ちを別の画面（判断待ちの画面、一番上の帯、
//!   右の欄）で開けば、残りの時間のあいだはそこで取り消せる。会話の送る欄の待ち行列（[`crate::outbox`]）は
//!   セッションへの発言を押した順に送るためのもので、判断待ちごとの答えとは鍵も宛先も違うので使わない。
//! - **画面が隠れたら**（ほかのアプリへ移る・タブを閉じる）、期限を待たずにすぐ送る。隠れたあいだはタイマーが
//!   止まったりページが捨てられたりして、送れなくなるためである。答えは `keepalive` で送るので、送っている
//!   途中でページが捨てられても届く。送る途中の答え（持っている・送っている）はタブの間の保存
//!   （sessionStorage）にも書き、ページを開き直したら同じ鍵で送り直す（サービスは同じ鍵の要求を二重に
//!   実行しない）。
//! - **送る前に判断待ちが閉じたら**（ほかで答えた・期限切れ・失効）、送らない（送っても 409 になる）。
//!   閉じたことは一覧から消えたこと（[`install`] の見張り）か、送る直前の確かめで分かる。分からないまま
//!   送って 409 が返ったときも同じ扱いにし、どちらも「送っていない」と知らせる（[`HeldNotices`]）。
//!   一度送った（応答を受け取れなかった）答えのある判断待ちが閉じたら、閉じた判断待ちの答えと比べ、
//!   届いていれば何も言わず、分からなければ「届いたか分かりません」と知らせる。
//! - **送れなかったら**（つながらないなど）、判断待ちは開いたままなので、欄に理由と「もう一度送る」を出す。
//!   送り直しは同じ鍵で送り、二重に答えない。要求を受け付けなかったとき（400 など）は送り直しても同じなので、
//!   理由だけ出す。

use std::cell::Cell;
use std::collections::HashSet;

use deck_api::{
    AllowAnswer, AnswerRequest, AttentionAnswer, AttentionId, AttentionItem, AttentionKind,
    ChoiceAnswer, DenyAnswer, DismissAnswer, PermissionRequest, StateSnapshot, TextAnswer,
};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::answer::{self, Dropped, Hold, Holds, Notice, Outcome, SentAnswer};
use crate::view::choices::{ChoiceButtons, ChoiceItem};
use crate::{browser, client};

/// 閉じた判断待ちの知らせに出す、問いの長さの上限（文字）。
const ASK_CHARS: usize = 40;

thread_local! {
    /// 送る待ちの答え。アプリが開いている間ずっと持つ（画面の Owner に属さない）。
    static HOLDS: ArcRwSignal<Holds> = ArcRwSignal::new(Holds::default());
    /// 開いている判断待ちを読むための全体の状態（[`install`] が受け取る）。送る直前に、閉じていないか確かめる。
    static SNAPSHOT: Cell<Option<RwSignal<Option<StateSnapshot>>>> = const { Cell::new(None) };
    /// [`install`] を済ませたか。
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// 送る待ちの答え。
fn holds() -> ArcRwSignal<Holds> {
    HOLDS.with(Clone::clone)
}

/// 送る待ちの見張りを付ける。アプリの初めに、画面ごとの Owner より上（[`crate::view::root::Root`]）で1度だけ呼ぶ。
///
/// - 一覧から消えた判断待ちの答えを片付ける（送らなかったことを知らせる）。
/// - 送る途中の答えをタブの間の保存に書き、画面が隠れたら持っている答えをすぐ送る。
/// - 前に開いていたページで送る途中だった答えを、同じ鍵で送り直す。
pub fn install(snapshot: RwSignal<Option<StateSnapshot>>) {
    if INSTALLED.replace(true) {
        return;
    }
    SNAPSHOT.set(Some(snapshot));
    let all = holds();
    let open = Memo::new(move |_| {
        snapshot.with(|s| {
            s.as_ref().map(|s| {
                s.attention
                    .iter()
                    .map(|a| a.id.clone())
                    .collect::<HashSet<_>>()
            })
        })
    });
    {
        let all = all.clone();
        Effect::new(move |_| {
            open.with(|open| {
                if let Some(open) = open {
                    all.maybe_update(|h| h.close_missing(|id| open.contains(id)));
                }
            });
            check_unknown();
        });
    }
    {
        let all = all.clone();
        Effect::new(move |_| {
            let pending = all.with(Holds::pending);
            store_pending(&pending);
        });
    }
    browser::watch_hide(|| {
        for id in holds().with_untracked(Holds::held) {
            send_held(id, true);
        }
        // 隠れたあとは見張り（Effect）が走らないことがあるので、ここで書く。
        persist();
    });
    // 前に開いていたページで送る途中だった答え。閉じたかどうかはサービスに任せる（409 なら知らせる）。
    if let Some(text) = browser::session_item(answer::PENDING_KEY) {
        let pending = answer::decode_pending(&text);
        let ids = all.try_update(|h| h.restore(pending)).unwrap_or_default();
        for id in ids {
            start(id, true);
        }
    }
}

/// 1タップの答えを持っている（取り消せる4秒のあいだ）か、送っている判断待ちか。読んだところは、
/// 送る待ちが変わったときに描き直す。そのあいだは「あとで見る」を押せなくする（外すと取り消しが
/// 見えなくなるのに、答えは送られるため）。
pub fn is_pending(id: &AttentionId) -> bool {
    holds()
        .try_with(|h| {
            h.get(id)
                .is_some_and(|held| matches!(held.hold, Hold::Held { .. } | Hold::Sending { .. }))
        })
        .unwrap_or(false)
}

/// 送る途中の答えを、タブの間の保存に書く。
fn store_pending(pending: &[answer::Pending]) {
    browser::store_session_item(
        answer::PENDING_KEY,
        answer::encode_pending(pending).as_deref(),
    );
}

/// いまの送る途中の答えを、すぐ保存に書く。
fn persist() {
    store_pending(&holds().with_untracked(Holds::pending));
}

/// 開いている判断待ち。全体の状態をまだ知らなければ `None`。
fn open_ids() -> Option<HashSet<AttentionId>> {
    let snapshot = SNAPSHOT.get()?;
    snapshot
        .try_with_untracked(|s| {
            s.as_ref()
                .map(|s| s.attention.iter().map(|a| a.id.clone()).collect())
        })
        .flatten()
}

/// 判断待ちが開いているか。全体の状態をまだ知らなければ `None`（送ってみて 409 で分かる）。
fn is_open(id: &AttentionId) -> Option<bool> {
    open_ids().map(|open| open.contains(id))
}

/// 届いたか分からない答えを、閉じた判断待ちの答えと比べる（まだ比べていないものだけ）。
fn check_unknown() {
    let holds = holds();
    let unchecked = holds.try_maybe_update(|h| {
        let any = h.take_unchecked();
        (any, any)
    });
    if unchecked != Some(true) {
        return;
    }
    spawn_local(async move {
        // 取れなければ「分からない」のまま知らせる。
        if let Ok(list) = client::fetch_resolved_attention().await {
            holds.maybe_update(|h| h.settle(&list.items));
        }
    });
}

/// 肢を押した。持ち始めたら、期限に送る待ちを始める。
fn hold_choice(id: AttentionId, index: u32, label: String, ask: String) {
    let tapped = holds()
        .try_update(|h| h.tap(&id, index, label, ask, browser::now_ms()))
        .unwrap_or(false);
    if !tapped {
        return;
    }
    spawn_local(async move {
        // 押し直すと期限が延びるので、起きるたびに残りを読み直す。先に始めた待ちは、何もせずに終わる。
        loop {
            let Some(wait) = holds().with_untracked(|h| h.remaining_ms(&id, browser::now_ms()))
            else {
                return;
            };
            if wait <= 0.0 {
                send_held(id, false);
                return;
            }
            client::sleep(wait.ceil() as i32).await;
        }
    });
}

/// 持っている答えを送る。`now` なら期限を待たない。閉じていると分かっていれば送らずに閉じた扱いにする。
fn send_held(id: AttentionId, now: bool) {
    if is_open(&id) == Some(false) {
        holds().maybe_update(|h| h.close_missing(|other| other != &id));
        check_unknown();
        return;
    }
    start(id, now);
}

/// 送る要求を作って送る。結果を当てたら、その間に一覧から消えた判断待ちを片付ける。
fn start(id: AttentionId, now: bool) {
    let holds = holds();
    let Some(request) = holds
        .try_maybe_update(|h| {
            let request = h.start_send(&id, browser::now_ms(), now, client::new_key);
            (request.is_some(), request)
        })
        .flatten()
    else {
        return;
    };
    // ページが捨てられても開き直して送り直せるよう、送る前に書く（見張りの Effect は間に合わないことがある）。
    persist();
    spawn_local(async move {
        let result = client::answer_attention(&id, &request).await;
        let open = open_ids();
        holds.update(|h| {
            h.finish(&id, Outcome::of(&result));
            // 送っている間に一覧から消えていた判断待ちは、見張りがもう走り終えているので、ここで片付ける。
            if let Some(open) = &open {
                h.close_missing(|other| open.contains(other));
            }
        });
        check_unknown();
    });
}

/// 問いを、知らせに出せる長さの1行にする。
fn short_ask(item: &AttentionItem) -> String {
    let title = item
        .display
        .as_ref()
        .map_or(item.ask.as_str(), |d| d.title.as_str());
    let line = title
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut short: String = line.chars().take(ASK_CHARS).collect();
    if line.chars().count() > ASK_CHARS {
        short.push('…');
    }
    short
}

/// 知らせの文。
fn notice_text(notice: &Notice) -> String {
    let Notice {
        label,
        ask,
        dropped,
        ..
    } = notice;
    match dropped {
        Dropped::NotSent => format!(
            "「{label}」は送っていません。送る前に判断待ち「{ask}」が閉じられました（ほかで答えた・期限切れ・前提が変わったなど）。",
        ),
        Dropped::Unknown => format!(
            "判断待ち「{ask}」への「{label}」は、届いたか分かりません。『回答済み』で確かめてください。",
        ),
    }
}

/// 送る前に判断待ちが閉じて、送らなかった答え（と、届いたか分からない答え）の知らせ。
/// 判断待ちの画面、一番上の帯、右の欄に置く。片付けの見張りは [`install`] が持ち、ここは描くだけ。
/// 開いたままの判断待ちの分は、その回答の欄が出すので、ここでは出さない。
#[component]
pub fn HeldNotices(snapshot: RwSignal<Option<StateSnapshot>>) -> impl IntoView {
    let holds = holds();
    let open = Memo::new(move |_| {
        snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.attention
                        .iter()
                        .map(|a| a.id.clone())
                        .collect::<HashSet<_>>()
                })
                .unwrap_or_default()
        })
    });
    move || {
        let notices = holds.with(Holds::notices);
        open.with(|open| {
            notices
                .into_iter()
                .filter(|notice| !open.contains(&notice.id))
                .map(|notice| {
                    let holds = holds.clone();
                    let text = notice_text(&notice);
                    let id = notice.id;
                    view! {
                        <div class="notice notice-amber answer-dropped" role="status">
                            <span>{text}</span>
                            <button
                                type="button"
                                class="notice-action"
                                on:click=move |_| holds.update(|h| h.dismiss(&id))
                            >
                                "閉じる"
                            </button>
                        </div>
                    }
                })
                .collect_view()
        })
    }
}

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
                Ok(_) => {
                    // 文章・取り下げで答えたら、送れなかった1タップの答えは使われていないので忘れる。
                    holds().maybe_update(|h| h.forget(&id));
                    self.done.try_set(true);
                }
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
/// 1つ選択は1タップ（送る待ちを経て送る）、複数選択は選んでから「回答する」で送る。
#[component]
fn ReplyAnswer(item: AttentionItem, sending: Sending) -> impl IntoView {
    let id = item.id.clone();
    let holds = holds();
    let hold = Memo::new(move |_| {
        holds.with(|h| h.get(&id).map(|held| held.hold.clone()).unwrap_or_default())
    });
    let text = RwSignal::new(String::new());
    let choices = if answer::answers_in_one_tap(&item) {
        Some(one_tap_choices(&item, sending, hold))
    } else if item.options.is_empty() {
        None
    } else {
        Some(multi_choices(&item, sending))
    };
    let others_locked = move || sending.locked() || hold.with(Hold::locks_other_answers);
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
                disabled=move || others_locked() || text.with(|t| t.trim().is_empty())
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
                disabled=others_locked
                on:click=move |_| {
                    sending.send(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
                }
            >
                "取り下げ"
            </button>
        </div>
    }
}

/// 1つ選択：押すと送る待ちに入り、その下に取り消しと残り時間を出す。
fn one_tap_choices(item: &AttentionItem, sending: Sending, hold: Memo<Hold>) -> AnyView {
    let labels = StoredValue::new(item.options.clone());
    let buttons = (0_u32..)
        .zip(&item.options)
        .map(|(index, label)| ChoiceItem {
            label: label.clone(),
            recommended: item.recommended == Some(index),
        })
        .collect();
    let chosen = Signal::derive(move || hold.with(|h| h.chosen().map(|i| i as usize)));
    let locked = Signal::derive(move || sending.locked() || hold.with(Hold::locks_choices));
    let pick = {
        let id = item.id.clone();
        let ask = short_ask(item);
        Callback::new(move |index: usize| {
            let Some(label) = labels.with_value(|l| l.get(index).cloned()) else {
                return;
            };
            if let Ok(index) = u32::try_from(index) {
                hold_choice(id.clone(), index, label, ask.clone());
            }
        })
    };
    let id = StoredValue::new(item.id.clone());
    let label_of = move |index: u32| {
        labels
            .with_value(|l| l.get(index as usize).cloned())
            .unwrap_or_default()
    };
    let status = move || match hold.get() {
        Hold::Idle => view! {
            <p class="weak answer-hint">
                {format!(
                    "押すと {} 秒後に送ります。送るまでは取り消せます。",
                    answer::UNDO_MS / 1_000.0,
                )}
            </p>
        }
        .into_any(),
        Hold::Held { index, due_ms } => {
            // 残りの時間だけ帯を縮める。別の画面から戻ったときも、残りから数える。
            let left = (due_ms - browser::now_ms()).max(0.0);
            // 動きを減らす設定では帯を止めるので、残りの秒数を文字で出す（CSS で出し分ける）。
            let seconds = RwSignal::new(seconds_left(due_ms));
            spawn_local(async move {
                loop {
                    client::sleep(250).await;
                    let still = hold.try_with_untracked(
                        |h| matches!(h, Hold::Held { due_ms: d, .. } if *d == due_ms),
                    );
                    if still != Some(true) || seconds.try_set(seconds_left(due_ms)).is_some() {
                        return;
                    }
                }
            });
            view! {
                <div class="answer-hold" role="status">
                    <span class="answer-hold-text">{format!("「{}」を送ります…", label_of(index))}</span>
                    <button
                        type="button"
                        class="primary"
                        on:click=move |_| {
                            holds().update(|h| {
                                h.undo(&id.get_value());
                            });
                        }
                    >
                        "取り消す"
                    </button>
                    <button type="button" on:click=move |_| send_held(id.get_value(), true)>
                        "今すぐ送る"
                    </button>
                    <span class="answer-hold-left" aria-hidden="true">
                        {move || format!("あと {} 秒", seconds.get())}
                    </span>
                    <span
                        class="answer-hold-bar"
                        aria-hidden="true"
                        style=format!("animation-duration: {left:.0}ms")
                    ></span>
                </div>
            }
            .into_any()
        }
        Hold::Sending { index } => view! {
            <p class="hint" role="status">{format!("「{}」を送っています…", label_of(index))}</p>
        }
        .into_any(),
        Hold::Sent { index } => view! {
            <p class="hint" role="status">{format!("「{}」で回答しました。", label_of(index))}</p>
        }
        .into_any(),
        Hold::Failed { index, reason } => view! {
            <div class="notice notice-error answer-failed" role="alert">
                <span>{format!("「{}」を送れませんでした：{reason}", label_of(index))}</span>
                <button
                    type="button"
                    class="notice-action"
                    on:click=move |_| send_held(id.get_value(), true)
                >
                    "もう一度送る"
                </button>
            </div>
        }
        .into_any(),
        Hold::Rejected { index, reason } => view! {
            <p class="notice notice-error" role="alert">
                {format!("「{}」は受け付けられませんでした：{reason}", label_of(index))}
            </p>
        }
        .into_any(),
        Hold::Closed { index } => view! {
            <p class="notice notice-amber" role="status">
                {format!(
                    "送る前にこの判断待ちが閉じられたため、「{}」は送っていません。",
                    label_of(index),
                )}
            </p>
        }
        .into_any(),
        Hold::Unknown { index } => view! {
            <p class="notice notice-amber" role="status">
                {format!(
                    "「{}」が届いたか分かりません。『回答済み』で確かめてください。",
                    label_of(index),
                )}
            </p>
        }
        .into_any(),
    };
    view! {
        <ChoiceButtons items=buttons chosen=chosen locked=locked pick=pick wide=true />
        {status}
    }
    .into_any()
}

/// 送るまでの残りの秒数（切り上げ）。
fn seconds_left(due_ms: f64) -> u32 {
    ((due_ms - browser::now_ms()) / 1_000.0).ceil().max(0.0) as u32
}

/// 複数選択：選んでから「回答する」で送る。推奨の案は最初から選んでおく。
fn multi_choices(item: &AttentionItem, sending: Sending) -> AnyView {
    let selected = RwSignal::new(answer::initial_selection(item));
    let recommended = item.recommended;
    let options = (0_u32..)
        .zip(item.options.clone())
        .map(|(index, option)| {
            let on = move || selected.with(|s| s.contains(&index));
            view! {
                <button
                    type="button"
                    class="option"
                    class:on=on
                    role="checkbox"
                    aria-checked=move || on().to_string()
                    on:click=move |_| selected.update(|s| answer::toggle(s, index, true))
                >
                    <span class="option-box multi" aria-hidden="true"></span>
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
    .into_any()
}
