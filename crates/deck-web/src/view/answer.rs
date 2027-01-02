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

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use deck_api::{
    AllowAnswer, AttentionAnswer, AttentionId, AttentionItem, AttentionKind, ChoiceAnswer,
    DenyAnswer, DismissAnswer, IdeaSuggestion, PermissionRequest, StateSnapshot, TextAnswer,
};
use leptos::prelude::*;

use crate::answer::delivery::{self, Sends, Sent};
use crate::answer::suggestion;
use crate::answer::{
    self, Dropped, FreshAsks, Hold, Holds, LateAllows, Notice, Outcome, SentAnswer,
};
use crate::sync::Shared;
use crate::view::choices::{ChoiceButtons, ChoiceItem};
use crate::view::explained::{self, ExplainedGate};
use crate::view::lazy_part::{Part, split_fn};
use crate::view::load::paced;
use crate::view::markdown::markdown_view;
use crate::view::small::{For, Memo, change_fn, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};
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
    /// つながるのを待っている答えを送っている最中か（待ち行列を二重に流さない）。
    static FLUSHING: Cell<bool> = const { Cell::new(false) };
    /// つながるのを待っている答えを、少しおきに送り直す見張りが動いているか。
    static RETRYING: Cell<bool> = const { Cell::new(false) };
    /// 最後に答え終えた判断待ちの知らせ（[`HeldNotices`] が描く）。答えた判断待ちは一覧から消え、
    /// 回答の欄も一緒に消えるので、欄の外に持つ。
    static RECEIPT: ArcRwSignal<Option<Receipt>> = ArcRwSignal::new(None);
    /// 知らせの通し番号。あとから出した知らせを、前の知らせの片付けで消さないために使う。
    static RECEIPT_SERIAL: Cell<u64> = const { Cell::new(0) };
    /// 中身が変わったので答え直してもらう判断待ち（#90）。中身が替わると回答の欄は作り直されるので、欄の外に持つ。
    static ASK_AGAIN: ArcRwSignal<FreshAsks> = ArcRwSignal::new(FreshAsks::default());
    /// 答えた Codex の確認の、届いたか（#90）。
    static SENDS: ArcRwSignal<Sends> = ArcRwSignal::new(Sends::default());
    /// 後から許可できるようになった確認（#90）。選べる答えが変わると回答の欄は作り直されるので、欄の外に持つ。
    static LATE_ALLOWS: RefCell<LateAllows> = RefCell::new(LateAllows::default());
}

fn sends() -> ArcRwSignal<Sends> {
    SENDS.with(Clone::clone)
}

fn ask_again() -> ArcRwSignal<FreshAsks> {
    ASK_AGAIN.with(Clone::clone)
}

/// 答え終えた知らせを出しておく時間（ミリ秒）。「閉じる」でも消せる。渡している途中の知らせは、送り終わりまで出しておく。
const RECEIPT_MS: i32 = 15_000;

/// 答え終えた（または届かなかった）知らせ。
#[derive(Clone, PartialEq)]
struct Receipt {
    id: AttentionId,
    text: String,
    /// 答えが届いたか。
    sent: Sent,
    /// 「材料が足りなかった」の印（#226）を付けられる判断待ちの、答え終えた知らせ。
    material: bool,
    serial: u64,
}

fn receipt() -> ArcRwSignal<Option<Receipt>> {
    RECEIPT.with(Clone::clone)
}

/// 知らせを出し、[`RECEIPT_MS`] たったら消す（そのあいだに次の知らせが出ていれば、そちらは残す）。
fn show_receipt(id: AttentionId, text: String, sent: Sent, material: bool) {
    let serial = RECEIPT_SERIAL.get() + 1;
    RECEIPT_SERIAL.set(serial);
    receipt().set(Some(Receipt {
        id,
        text,
        sent,
        material,
        serial,
    }));
    if sent == Sent::Going {
        return;
    }
    spawn_local(async move {
        client::sleep(RECEIPT_MS).await;
        receipt().maybe_update(|r| {
            let expired = r.as_ref().is_some_and(|r| r.serial == serial);
            if expired {
                *r = None;
            }
            expired
        });
    });
}

/// サービスが返した閉じた判断待ちから、答え終えた知らせを出す。答えはどの道（1タップの持ち・文章・権限の確認）
/// でもここを通るので、似た判断待ちへ同じ答えを送るのもここから始める（切り替えを入れたものだけ、#270）。
/// 正式パックの欄の書きかけ（`view::explained`）も、ここで捨てる。
pub(crate) fn receipt_for(item: &AttentionItem) {
    explained::forget(&item.id);
    ask_again().maybe_update(|asks| {
        let shown = asks.asks(&item.id);
        asks.answered(&item.id);
        shown
    });
    super::attention::answered(item);
    let ask = short_ask(item);
    sends().update(|sends| sends.note(item, &ask));
    show_answered(item, &ask);
}

/// 答えの知らせ。届かなかったものは [`Sends`] が利用者の閉じるまで持つので、ここでは出さない。
fn show_answered(item: &AttentionItem, ask: &str) {
    if sends().with_untracked(|sends| sends.tells(&item.id)) {
        receipt().maybe_update(|r| r.take_if(|r| r.id == item.id).is_some());
        return;
    }
    show_receipt(
        item.id.clone(),
        delivery::receipt_text(ask, item),
        delivery::sent(item),
        deck_api::takes_material_mark(item),
    );
}

/// 渡している途中の答えを、送り終わりまで追う。ほかの答えの知らせに替わっているか、閉じてあれば、届いたことは出さない。
fn watch_sends(shared: Shared) {
    let sends = sends();
    let going = {
        let sends = sends.clone();
        memo(move |_| {
            shared.snapshot.with(|s| {
                let open = |id: &AttentionId| {
                    s.as_ref()
                        .is_some_and(|s| s.attention.iter().any(|a| a.id == *id))
                };
                sends.with(|sends| sends.any_going(open))
            })
        })
    };
    let rev = memo(move |_| {
        let rev = shared.snapshot.with(|s| s.as_ref().map(|s| s.rev));
        delivery::awaited(going.get(), rev)
    });
    let changed = paced(shared, move || follow(rev));
    effect(move |_| {
        changed.track();
        let sends = sends.clone();
        spawn_local(async move {
            while going.get_untracked() {
                let Ok(list) = client::fetch_resolved_attention().await else {
                    // もう状態が変わらないこともあるので、取れるまで試す。
                    client::sleep(RETRY_MS).await;
                    continue;
                };
                let ended = sends.try_maybe_update(|sends| {
                    let ended = sends.settle(&list.items);
                    (!ended.is_empty(), ended)
                });
                for (item, ask) in ended.unwrap_or_default() {
                    if receipt().with_untracked(|r| r.as_ref().is_some_and(|r| r.id == item.id)) {
                        show_answered(&item, &ask);
                    }
                }
                return;
            }
        });
    });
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
/// - 答えた Codex の確認が届いたかを、送り終わりまで追う（応答を受け取れなかった答えも）。
pub fn install(shared: Shared) {
    if INSTALLED.replace(true) {
        return;
    }
    let snapshot = shared.snapshot;
    watch_sends(shared);
    SNAPSHOT.set(Some(snapshot));
    let all = holds();
    let open = memo(move |_| {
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
        effect(move |_| {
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
        effect(move |_| {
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
    // 回線が戻った・画面が前に戻ったら、つながるのを待っている答えをすぐ送る。
    browser::watch_wake(|_| flush_queued());
    // 前に開いていたページで送る途中だった答え。閉じたかどうかはサービスに任せる（409 なら知らせる）。
    if let Some(text) = browser::session_item(answer::PENDING_KEY) {
        let pending = answer::decode_pending(&text);
        let ids = all.try_update(|h| h.restore(pending)).unwrap_or_default();
        // 送り先の覚えは、開き直すと消える。送り先なしで答えたことにして、届くまでに切り替えを入れれば送る。
        for id in &ids {
            super::attention::answer_started(id, false);
        }
        // 保存した順（つながるのを待っていた答えは待った順）に、1つずつ送る。
        spawn_local(async move {
            for id in ids {
                send(id, true).await;
            }
        });
    }
}

/// 1タップの答えを持っている（取り消せる4秒のあいだ）か、送っている判断待ちか。読んだところは、
/// 送る待ちが変わったときに描き直す。そのあいだは「あとで見る」を押せなくする（外すと取り消しが
/// 見えなくなるのに、答えは送られるため）。
pub fn is_pending(id: &AttentionId) -> bool {
    holds()
        .try_with(|h| {
            h.get(id).is_some_and(|held| {
                matches!(
                    held.hold,
                    Hold::Held { .. } | Hold::Sending { .. } | Hold::Queued { .. }
                )
            })
        })
        .unwrap_or(false)
}

/// つながるのを待っている答えを送り直す間隔（ミリ秒）。回線が戻った知らせが来ない場合（電波はあるが
/// サービスに届かないなど）のため。
const RETRY_MS: i32 = 15_000;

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

/// 肢を押した。持ち始めたら、期限に送る待ちを始める。コマンドパレット（`view::palette`）からも
/// 答えるので、同じ持ち方（取り消せる間）を使えるよう crate の中に開く。
pub(crate) fn hold_choice(id: AttentionId, index: u32, label: String, ask: String) {
    let again = is_pending(&id);
    let tapped = holds()
        .try_update(|h| h.tap(&id, index, label, ask, browser::now_ms()))
        .unwrap_or(false);
    if !tapped {
        return;
    }
    super::attention::answer_started(&id, again);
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

/// 持っている答えを取り消す。持っている間だけ取り消せ、取り消したら `true`。
pub(crate) fn undo_choice(id: &AttentionId) -> bool {
    let undone = holds().try_update(|h| h.undo(id)).unwrap_or(false);
    if undone {
        super::attention::answer_stopped(id);
    }
    undone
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
    spawn_local(async move {
        send(id, now).await;
    });
}

/// つながるのを待っている答えを、待った順に1つずつ送る。つながらなければ、残りは待ったままにする
/// （前の答えを追い越して送らない）。
fn flush_queued() {
    if FLUSHING.with(|f| f.replace(true)) {
        return;
    }
    spawn_local(async move {
        let mut sent = HashSet::new();
        while let Some(id) =
            holds().with_untracked(|h| h.queued().into_iter().find(|id| !sent.contains(id)))
        {
            sent.insert(id.clone());
            if send(id, true).await == Some(Outcome::Offline) {
                break;
            }
        }
        FLUSHING.with(|f| f.set(false));
    });
}

/// つながるのを待っている答えがある間、少しおきに送り直す。
fn keep_retrying() {
    if RETRYING.with(|r| r.replace(true)) {
        return;
    }
    spawn_local(async move {
        loop {
            client::sleep(RETRY_MS).await;
            if holds().with_untracked(|h| h.queued().is_empty()) {
                break;
            }
            flush_queued();
        }
        RETRYING.with(|r| r.set(false));
    });
}

/// 送る要求を作って送り、結果を当てる。送るものがなければ `None`。
async fn send(id: AttentionId, now: bool) -> Option<Outcome> {
    let holds = holds();
    let request = holds
        .try_maybe_update(|h| {
            let request = h.start_send(&id, browser::now_ms(), now, client::new_key);
            (request.is_some(), request)
        })
        .flatten()?;
    // ページが捨てられても開き直して送り直せるよう、送る前に書く（見張りの Effect は間に合わないことがある）。
    persist();
    let result = client::answer_attention(&id, &request).await;
    if let Ok(item) = &result {
        receipt_for(item);
    }
    let outcome = Outcome::of(&result);
    // つながるのを待って送り直すものは、答えたときのままにする。
    if result.is_err() && outcome != Outcome::Offline {
        super::attention::answer_stopped(&id);
    }
    let open = open_ids();
    holds.update(|h| {
        h.finish(&id, outcome.clone());
        // 送っている間に一覧から消えていた判断待ちは、見張りがもう走り終えているので、ここで片付ける。
        if let Some(open) = &open {
            h.close_missing(|other| open.contains(other));
        }
    });
    if outcome == Outcome::Offline {
        persist();
        keep_retrying();
    }
    check_unknown();
    Some(outcome)
}

/// 問いを、知らせに出せる長さの1行にする。Markdown の記号は外す。正式パックの対象（`display.explained`）は、
/// 今の問いの代わりに種類の名前だけにする。
pub(crate) fn short_ask(item: &AttentionItem) -> String {
    answer::row_label(item, "", ASK_CHARS)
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

/// 答えの知らせ：答え終えたこと（[`Receipt`]）と、Codex に届かなかった答え（[`Sends`]）、送る前に判断待ちが閉じて
/// 送らなかった答え（と、届いたか分からない答え）。判断待ちの画面、一番上の帯、右の欄に置く。片付けの見張りは [`install`] が
/// 持ち、ここは描くだけ。開いたままの判断待ちの分は、その回答の欄が出すので、ここでは出さない。
#[component]
pub fn HeldNotices(snapshot: RwSignal<Option<StateSnapshot>>) -> impl IntoView {
    let holds = holds();
    let last = receipt();
    let open = memo(move |_| {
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
    // 渡している途中から届いたに変わっても、同じ知らせのまま文だけ替える（「閉じる」の焦点を落とさない）。
    let shown = {
        let last = last.clone();
        memo(move |_| {
            let shown = last.with(|r| {
                let r = r.as_ref()?;
                Some((r.id.clone(), r.sent == Sent::Trouble, r.material))
            })?;
            (!open.with(|open| open.contains(&shown.0))).then_some(shown)
        })
    };
    let receipt_view = move || {
        let (id, failed, material) = shown.get()?;
        let (text, look, last) = (last.clone(), last.clone(), last.clone());
        let class = move || {
            look.with(|r| match r.as_ref().map(|r| r.sent) {
                Some(Sent::Done) => "notice answer-receipt answer-receipt-ok",
                Some(Sent::Trouble) => "notice notice-error answer-receipt",
                Some(Sent::Going) | None => "notice answer-receipt",
            })
        };
        let role = if failed { "alert" } else { "status" };
        Some(view! {
            <div class=class role=role data-ui="answer-receipt">
                <span>{move || text.with(|r| r.as_ref().map(|r| r.text.clone()))}</span>
                {material.then(|| view! {
                    <super::attention::MaterialMarkButton id=id />
                })}
                <button type="button" class="notice-action" on:click=click_fn(move |_| last.set(None))>
                    "閉じる"
                </button>
            </div>
        })
    };
    let sends = sends();
    let undelivered = {
        let sends = sends.clone();
        memo(move |_| sends.with(|sends| sends.undelivered().to_vec()))
    };
    let queued = holds.clone();
    let held_view = move || {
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
                                on:click=click_fn(move |_| holds.update(|h| h.dismiss(&id)))
                            >
                                "閉じる"
                            </button>
                        </div>
                    }
                })
                .collect_view()
        })
    };
    // つながるのを待っている答え。一覧から消えた判断待ちの分も、送り終えるまではここで数える。
    let queued_view = move || {
        let count = queued.with(|h| h.queued().len());
        (count > 0).then(|| {
            view! {
                <div class="notice notice-amber answer-queued-count" role="status" data-ui="answer-queued-count">
                    <span>{format!("未送信の答えが {count} 件あります。つながったら順に送ります。")}</span>
                    <button type="button" class="notice-action" on:click=click_fn(move |_| flush_queued())>
                        "今送ってみる"
                    </button>
                </div>
            }
        })
    };
    view! {
        {receipt_view}
        // 1つ増えたり閉じたりしても、ほかの知らせは作り直さない（読み上げ直さない）。
        <For
            each=move || undelivered.get()
            key=|told| (told.id.clone(), told.text.clone())
            children=move |told| {
                let (sends, id) = (sends.clone(), told.id);
                view! {
                    <div class="notice notice-error answer-receipt" role="alert" data-ui="answer-undelivered">
                        <span>{told.text}</span>
                        <button
                            type="button"
                            class="notice-action"
                            on:click=click_fn(move |_| sends.update(|sends| sends.dismiss(&id)))
                        >
                            "閉じる"
                        </button>
                    </div>
                }
            }
        />
        {queued_view}
        {held_view}
    }
}

/// 送信の状態。送っている間と、答え終えたあとは、ボタンを押せない。
#[derive(Clone, Copy)]
struct Sending {
    id: StoredValue<AttentionId>,
    /// 見せている判断待ち。版を確かめる確認（#90）では、答えにこの版を添える。
    item: StoredValue<AttentionItem>,
    /// 知らせに出す問い（[`short_ask`]）。
    ask: StoredValue<String>,
    sent: StoredValue<SentAnswer>,
    busy: RwSignal<bool>,
    done: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    /// 戻し方がないので、選んで進められない（#668）。答える前から分かるとき（[`answer::refuses_choice`]）と、
    /// 選んで答えて `rollback_needed` で断られたとき（前の版の画面から答えたなど）に立てる。
    rollback: RwSignal<bool>,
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
        let request = match self
            .item
            .try_with_value(|item| item.answer_request(answer, idempotency_key))
        {
            Some(Ok(request)) => request,
            Some(Err(reason)) => {
                self.error.set(Some(reason.into()));
                return;
            }
            None => return,
        };
        let id = self.id.get_value();
        let ask = self.ask.get_value();
        super::attention::answer_started(&id, false);
        self.busy.set(true);
        self.error.set(None);
        let serial = ask_again().try_update(|asks| asks.sending(&id));
        explained::clear_error(&id);
        spawn_local(async move {
            // 送っている間に画面から消えることがある（出来事が先に届いた場合）。
            let result = client::answer_attention(&id, &request).await;
            let latest = serial.is_some_and(|serial| {
                ask_again().try_update(|asks| asks.replied(&id, serial)) == Some(true)
            });
            if result.is_err() {
                super::attention::answer_stopped(&id);
            }
            match result {
                Ok(item) => {
                    // 文章・取り下げで答えたら、送れなかった1タップの答えは使われていないので忘れる。
                    holds().maybe_update(|h| h.forget(&id));
                    receipt_for(&item);
                    self.done.try_set(true);
                }
                Err(failure) if answer::needs_rollback(&failure) => {
                    // 断りの文ではなく、選べない理由と取り下げて聞き直す道を欄の中に出す。
                    self.rollback.try_set(true);
                }
                // 別の答えを送ったか答え終えた後に着いた、前の答えの断り。
                Err(failure) if answer::asks_fresh_answer(&failure) && !latest => {}
                Err(failure) if answer::asks_fresh_answer(&failure) => {
                    // 前の中身に答えた鍵は使い回さない。
                    self.sent.try_update_value(SentAnswer::clear);
                    if is_open(&id) == Some(false) {
                        let why = answer::CHANGED_THEN_CLOSED_TEXT;
                        show_receipt(
                            id.clone(),
                            answer::receipt_failed_text(&ask, why),
                            Sent::Trouble,
                            false,
                        );
                    } else {
                        ask_again().update(|asks| asks.ask(&id));
                    }
                }
                Err(failure) => {
                    // 送っている間に判断待ちが閉じて回答の欄が消えていると、欄の中の理由は見えない。
                    // そのときは欄の外の知らせで、届かなかったこと（分からなければ、確かめていること）を伝える。
                    if delivery::needs_check(&request, &failure) {
                        // 知らせは、確認が閉じるまで見えない（[`HeldNotices`]）。
                        sends().update(|sends| sends.lose(&id, &ask, request.answer));
                        let text = delivery::checking_text(&ask);
                        show_receipt(id.clone(), text, Sent::Going, false);
                    } else if is_open(&id) == Some(false) {
                        show_receipt(
                            id.clone(),
                            answer::receipt_failed_text(&ask, &failure.to_string()),
                            Sent::Trouble,
                            false,
                        );
                    }
                    drop(self.error.try_set(Some(failure.to_string())));
                }
            }
            self.busy.try_set(false);
        });
    }
}

#[component]
pub fn AnswerPanel(
    item: AttentionItem,
    /// 提示版の対象外と分かっているとき（呼び出し側のカードがすでに確かめた）。再び提示版を取らない。
    /// 印（`display.explained`）が `true` のときだけ、提示版を取る。
    #[prop(optional)]
    ungated: bool,
) -> impl IntoView {
    let sending = Sending {
        id: StoredValue::new(item.id.clone()),
        item: StoredValue::new(item.clone()),
        ask: StoredValue::new(short_ask(&item)),
        sent: StoredValue::new(SentAnswer::default()),
        busy: RwSignal::new(false),
        done: RwSignal::new(false),
        error: RwSignal::new(None),
        rollback: RwSignal::new(answer::refuses_choice(&item)),
    };
    let again = {
        let (ids, id) = (ask_again(), item.id.clone());
        move || {
            ids.with(|asks| asks.asks(&id)).then(|| {
                view! { <p class="notice notice-amber" role="alert">{answer::FRESH_ANSWER_TEXT}</p> }
            })
        }
    };
    let body = match &item.permission {
        Some(request) if item.kind == AttentionKind::Permission => {
            view! { <PermissionAnswer item=item.clone() request=request.clone() sending=sending /> }
                .into_any()
        }
        _ if item.suggestion.is_some() => item.suggestion.clone().map_or_else(
            || ().into_any(),
            |found| {
                let item = item.clone();
                // 判断待ちの画面は最初に読む分なので、提案の欄は分けた WASM から読む（#520）。
                Part::new("提案の欄")
                    .show(move || suggestion_part(item.clone(), found.clone(), sending))
            },
        ),
        // 正式パック（#246）の対象なら、提示版を描いて提示版の ID で答える欄にする。対象外は従来の欄。
        _ if ungated || crate::answer::shows_live_question(&item) => {
            view! { <ReplyAnswer item=item.clone() sending=sending /> }.into_any()
        }
        _ => {
            let plain = item.clone();
            view! {
                <ExplainedGate
                    item=item
                    // 呼び出し側の行は、対象の質問の問いを出していない。対象から外れたと分かったら、ここで出す。
                    fallback=std::sync::Arc::new(move || {
                        let ask = super::attention::display(&plain).title;
                        view! {
                            {super::attention::ask_view(plain.kind, ask, "attention-ask")}
                            <ReplyAnswer item=plain.clone() sending=sending />
                        }
                        .into_any()
                    })
                />
            }
            .into_any()
        }
    };
    view! {
        <div class="answer">
            {again}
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
    let can_edit = item.display.as_ref().is_some_and(|d| d.can_edit);
    // 修正して許可するときの、直している入力。`None` は直していない。
    let editing = RwSignal::new(None::<String>);
    // 直しているか。打つたびに欄を描き直さない（入力の場所を失わない）よう、切り替わりだけを伝える。
    let is_editing = memo(move |_| editing.with(Option::is_some));
    let edit_error = RwSignal::new(None::<&'static str>);
    let bot_write = answer::is_bot_write(&item.id);
    let buttons = answer::permission_buttons(&request);
    let wait =
        LATE_ALLOWS.with_borrow_mut(|late| late.show(&item.id, buttons.allow, browser::now_ms()));
    let too_early = RwSignal::new(wait > 0.0);
    if wait > 0.0 {
        spawn_local(async move {
            client::sleep(wait.ceil() as i32).await;
            too_early.try_set(false);
        });
    }
    let impact = impact_view(&item);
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
    let allowed = memo(move |_| {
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

    // 直し始める入力は、全文を読み込んでいれば全文、そうでなければ見せている入力（省いていない）。
    let start_edit = move |_| {
        let raw = full
            .try_get_untracked()
            .flatten()
            .or_else(|| request.try_with_value(|r| r.input_preview.clone()));
        if let Some(raw) = raw {
            edit_error.try_set(None);
            // 直した入力は以後の許しにしないので、「以後も許可」は外す。
            remember.try_set(false);
            editing.try_set(Some(answer::editable_input(&raw)));
        }
    };
    let send_edit = move |_| {
        let Some(text) = editing.try_get_untracked().flatten() else {
            return;
        };
        match answer::edited_input(&text) {
            Ok(input) => {
                edit_error.try_set(None);
                sending.send(AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: Some(input),
                    edited_risk: None,
                }));
            }
            Err(reason) => drop(edit_error.try_set(Some(reason))),
        }
    };
    let edit_panel = move || {
        is_editing.get().then(|| {
            view! {
                <div class="answer-edit" data-ui="answer-edit-input">
                    <p class="weak">
                        {if bot_write {
                            "直してから許可します。bot の書き込みは、題・本文・指示・理由の文だけ直せます。"
                        } else {
                            "入力（JSON）を直してから許可します。直した入力のとおりに実行されます。"
                        }}
                    </p>
                    <textarea
                        class="draft-text answer-edit-text"
                        rows="8"
                        aria-label="直す入力"
                        prop:value=move || editing.get().unwrap_or_default()
                        on:input=change_fn(move |ev| {
                            editing.try_set(Some(event_target_value(&ev)));
                        })
                    ></textarea>
                    {move || edit_error.get().map(|text| view! { <p class="notice notice-error" role="alert">{text}</p> })}
                    <div class="actions">
                        <button
                            type="button"
                            class="primary"
                            disabled=move || sending.locked()
                            on:click=click_fn(send_edit)
                        >
                            "この内容で許可"
                        </button>
                        <button
                            type="button"
                            disabled=move || sending.locked()
                            on:click=click_fn(move |_| {
                                editing.try_set(None);
                                edit_error.try_set(None);
                            })
                        >
                            "やめる"
                        </button>
                    </div>
                </div>
            }
        })
    };

    view! {
        <p class="weak">{tool}</p>
        <pre class="preview">{move || full.get().unwrap_or_else(|| shown.clone())}</pre>
        {blocked.map(|text| view! { <p class="weak">{text}</p> })}
        {impact}
        {move || {
            (!allowed.get()).then(|| {
                if source.with_value(Option::is_some) {
                    view! {
                        <p class="notice notice-amber">
                            {if buttons.allow {
                                "内容が省略されています。全文を読み込むと許可できます。"
                            } else {
                                "内容が省略されています。全文を読み込めます。"
                            }}
                        </p>
                        <div class="actions">
                            <button type="button" disabled=move || loading.get() on:click=click_fn(load)>
                                "全文を読み込む"
                            </button>
                        </div>
                    }
                    .into_any()
                } else {
                    view! {
                        <p class="notice notice-amber">
                            {if buttons.allow {
                                "内容が省略されていて全文を取れないため、ここでは許可できません。"
                            } else {
                                "内容が省略されていて、全文は取れません。"
                            }}
                        </p>
                    }
                    .into_any()
                }
            })
        }}
        {edit_panel}
        {move || (can_remember && !is_editing.get()).then(|| {
            view! {
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || remember.get()
                        on:change=change_fn(move |ev| {
                            remember.try_set(event_target_checked(&ev));
                        })
                    />
                    "このセッションでは以後も許可する"
                </label>
            }
        })}
        {buttons.reason.then(|| view! {
            <textarea
                class="draft-text"
                rows="2"
                placeholder="拒否する理由（任意）"
                aria-label="拒否する理由"
                prop:value=move || reason.get()
                on:input=change_fn(move |ev| {
                    reason.try_set(event_target_value(&ev));
                })
            ></textarea>
        })}
        {buttons.note.map(|text| view! { <p class="notice notice-amber">{text}</p> })}
        <div class="actions">
            // 直しているあいだは、見せた入力のままの「許可」は押せない（直した入力は「この内容で許可」で送る）。
            {buttons.allow.then(|| view! {
                <button
                    type="button"
                    class="primary"
                    disabled=move || {
                        sending.locked() || too_early.get() || !allowed.get() || is_editing.get()
                    }
                    on:click=click_fn(move |_| {
                        if is_editing.try_get_untracked() != Some(false) {
                            return;
                        }
                        sending.send(AttentionAnswer::Allow(AllowAnswer {
                            remember: remember.try_get_untracked().unwrap_or(false),
                            edited_input: None,
                            edited_risk: None,
                        }))
                    })
                >
                    "許可"
                </button>
            })}
            {can_edit.then(|| view! {
                <button
                    type="button"
                    data-ui="answer-edit"
                    disabled=move || sending.locked() || !allowed.get() || is_editing.get()
                    on:click=click_fn(start_edit)
                >
                    "修正して許可"
                </button>
            })}
            {buttons.deny.map(|label| view! {
                <button
                    type="button"
                    data-ui="answer-deny"
                    disabled=move || sending.locked()
                    on:click=click_fn(move |_| {
                        sending.send(AttentionAnswer::Deny(DenyAnswer {
                            message: reason
                                .try_with_untracked(|r| r.trim().to_owned())
                                .unwrap_or_default(),
                        }))
                    })
                >
                    {label}
                </button>
            })}
        </div>
    }
}

split_fn! {
    fn suggestion_part(item: AttentionItem, found: IdeaSuggestion, sending: Sending) -> AnyView {
        suggestion_view(&item, found, sending)
    }
}

/// Idea の提案（#203）。確度・勧め・根拠を出し、理由を添えて「精査済みにする／しない」で答える。
fn suggestion_view(item: &AttentionItem, found: IdeaSuggestion, sending: Sending) -> AnyView {
    let reason = RwSignal::new(String::new());
    let buttons = (0_u32..)
        .zip(item.options.clone())
        .map(|(index, label)| {
            view! {
                <button
                    type="button"
                    disabled=move || sending.locked()
                    on:click=click_fn(move |_| {
                        sending.send(suggestion::answer(index, &reason.get_untracked()))
                    })
                >
                    {label}
                </button>
            }
        })
        .collect_view();
    let head = format!(
        "確度 {}%・勧め：{}",
        found.confidence,
        suggestion::recommend_label(found.recommend)
    );
    view! {
        <div class="answer-suggestion" data-ui="answer-suggestion">
            <p><span class="chip">{head}</span></p>
            <p class="weak">{suggestion::NOTE}</p>
            <details class="fold" open=true>
                <summary>"根拠"</summary>
                <div class="attention-ask-md">{markdown_view(&found.rationale_markdown)}</div>
            </details>
            <textarea
                class="draft-text"
                rows="2"
                placeholder="選んだ理由（任意）"
                aria-label="選んだ理由"
                prop:value=move || reason.get()
                on:input=change_fn(move |ev| {
                    reason.try_set(event_target_value(&ev));
                })
            ></textarea>
            <div class="actions">{buttons}</div>
        </div>
    }
    .into_any()
}

/// 権限の確認でない判断待ち。選択肢、文章、取り下げで答える。
/// 1つ選択は1タップ（送る待ちを経て送る）、複数選択は選んでから「回答する」で送る。
#[component]
fn ReplyAnswer(item: AttentionItem, sending: Sending) -> impl IntoView {
    let id = item.id.clone();
    let holds = holds();
    let hold =
        memo(move |_| holds.with(|h| h.get(&id).map(|held| held.hold.clone()).unwrap_or_default()));
    let text = RwSignal::new(String::new());
    // 正式パック（#246）の対象から外れてこの欄に替わったときは、そこで書いていた文とエラーの文を引き継ぐ。
    // 印が届き直すとこの欄も作り直されるので、書き足した文も書き戻しておく（引き継いだときだけ残る）。
    if let Some((handed, error)) = explained::hand_over(&item.id) {
        text.set(handed);
        effect(move |_| {
            if let Some(error) = error.get() {
                sending.error.set(Some(error));
            }
        });
    }
    let write = Callback::new(move |value: String| {
        sending
            .id
            .with_value(|id| explained::keep_text(id, value.clone()));
        text.set(value);
    });
    // 戻せない判断（#268）は、選んだあとにもう一度押して決める。
    let heavy = answer::needs_second_press(&item, now());
    let how = StoredValue::new(reversal_how(&item));
    let reversal = reversal_view(&item);
    // main・費用・権限・公開にかかわる質問（#829）。
    let high_impact = answer::high_impact_badge(&item).map(|text| {
        view! { <p data-ui="answer-high-impact"><span class="chip high-impact">{text}</span></p> }
    });
    // 戻し方がなく選んで進められない（#668）。答える前から分かるときと、選んで断られたとき。
    let blocked = Signal::derive(move || sending.rollback.get() || hold.with(Hold::needs_rollback));
    let choices = if answer::answers_in_one_tap(&item) {
        Some(one_tap_choices(&item, sending, hold, heavy, how, blocked))
    } else if item.options.is_empty() {
        None
    } else {
        Some(multi_choices(&item, sending, heavy, how, blocked))
    };
    let others_locked = move || sending.locked() || hold.with(Hold::locks_other_answers);
    let rollback =
        (!item.options.is_empty()).then(|| rollback_view(sending, blocked, others_locked));
    let can_edit = item.display.as_ref().is_some_and(|d| d.can_edit)
        && !item.options.is_empty()
        && !item.multi_select;
    let edit = can_edit
        .then(|| edit_choice_view(&item, sending, move || others_locked() || blocked.get()));
    let missing = item
        .display
        .as_ref()
        .map(|d| d.missing.clone())
        .unwrap_or_default();
    let missing = (!missing.is_empty()).then(|| missing_view(missing, write, others_locked));
    view! {
        {reversal}
        {high_impact}
        {missing}
        {rollback}
        {choices}
        {edit}
        <textarea
            class="draft-text"
            rows="3"
            placeholder="文章で答える"
            aria-label="文章で答える"
            prop:value=move || text.get()
            on:input=change_fn(move |ev| {
                write.try_run(event_target_value(&ev));
            })
        ></textarea>
        <div class="actions">
            <button
                type="button"
                disabled=move || others_locked() || text.with(|t| t.trim().is_empty())
                on:click=click_fn(move |_| {
                    sending.send(AttentionAnswer::Text(TextAnswer {
                        text: text.get_untracked().trim().to_owned(),
                    }))
                })
            >
                "文章で回答する"
            </button>
            <button
                type="button"
                disabled=others_locked
                hidden=move || blocked.get()
                on:click=click_fn(move |_| {
                    sending.send(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
                })
            >
                "取り下げ"
            </button>
        </div>
    }
}

/// 戻し方がなく選んで進められない判断待ち（#668）の、理由と次の一手。取り下げると、サービスが戻し方を
/// 付けて聞き直すよう頼んだ側に返す。選べるようになるまでは出さない（`blocked` が偽なら空）。
fn rollback_view(
    sending: Sending,
    blocked: Signal<bool>,
    locked: impl Fn() -> bool + Copy + Send + Sync + 'static,
) -> impl IntoView {
    move || {
        blocked.get().then(|| {
            view! {
                <div class="notice notice-amber answer-rollback" role="status" data-ui="answer-rollback-needed">
                    <p>{format!("{}。", answer::ROLLBACK_BLOCKED_TEXT)}</p>
                    <p class="weak">"取り下げると、戻し方を付けて聞き直すよう頼んだ側に返します。"</p>
                    <button
                        type="button"
                        class="notice-action"
                        data-ui="answer-rollback-dismiss"
                        disabled=locked
                        on:click=click_fn(move |_| {
                            sending.send(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
                        })
                    >
                        {answer::ROLLBACK_DISMISS_LABEL}
                    </button>
                </div>
            }
        })
    }
}

/// 材料不足の判断待ち（#226）で、何が足りないかと、聞き返す文を答えの欄に入れるボタン。送るのは
/// 利用者（「文章で回答する」）。今はまだ Deck が頼んだ側へ自動で差し戻さない。
fn missing_view(
    missing: Vec<deck_api::PacketGap>,
    write: Callback<String>,
    locked: impl Fn() -> bool + Send + Sync + 'static,
) -> impl IntoView {
    let ask_back = answer::ask_back_text(&missing).unwrap_or_default();
    view! {
        <div class="notice notice-amber attention-missing-detail" data-ui="attention-missing-detail">
            <p>"決める材料が足りません。頼んだ側に次を足してもらえます。"</p>
            <ul>
                {missing
                    .into_iter()
                    .map(|gap| view! { <li>{answer::missing_need(gap)}</li> })
                    .collect_view()}
            </ul>
            <button
                type="button"
                class="notice-action"
                data-ui="attention-ask-back"
                disabled=locked
                on:click=click_fn(move |_| {
                    write.try_run(ask_back.clone());
                })
            >
                "聞き返す文を入れる"
            </button>
        </div>
    }
}

/// 戻しやすさの欄（#268）。札（すぐ戻せる・いつまで戻せる・戻せない）と、戻し方か通したあとの手当て。
fn reversal_view(item: &AttentionItem) -> Option<AnyView> {
    let plan = answer::reversal_of(item)?;
    let at = now();
    let tone = answer::reversal_tone(&plan, at);
    let badge = answer::reversal_badge(&plan, at, utc_offset_secs());
    let class = match tone {
        answer::ReversalTone::Light => "answer-reversal",
        answer::ReversalTone::Windowed => "answer-reversal windowed",
        answer::ReversalTone::Heavy => "answer-reversal heavy",
    };
    let how = reversal_how(item);
    let missing = (how.is_none() && tone == answer::ReversalTone::Heavy)
        .then(|| view! { <p class="weak">"戻し方は添えられていません。"</p> });
    Some(
        view! {
            <div class=class data-ui="answer-reversal">
                <p><span class=tone.class()>{badge}</span></p>
                {how.map(|(label, text)| view! {
                    <p class="answer-reversal-how">
                        <span class="weak">{format!("{label}：")}</span>
                        {text}
                    </p>
                })}
                {missing}
            </div>
        }
        .into_any(),
    )
}

/// 戻し方の欄の名前と中身。添えていなければ `None`。
fn reversal_how(item: &AttentionItem) -> Option<(&'static str, String)> {
    let plan = answer::reversal_of(item)?;
    let how = plan
        .how
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    Some((answer::reversal_how_label(&plan), how.to_owned()))
}

/// 戻せない判断で、選んだあとに出す確かめ。もう一度押すと決まる。
fn second_press_view(
    note: String,
    how: StoredValue<Option<(&'static str, String)>>,
    decide_label: String,
    decide: impl Fn() + Send + Sync + 'static,
    back: impl Fn() + Send + Sync + 'static,
) -> AnyView {
    view! {
        <div class="answer-confirm" role="status" data-ui="answer-second-press">
            <p class="answer-confirm-text">{note}</p>
            {how.get_value().map(|(label, text)| view! {
                <p class="answer-reversal-how">
                    <span class="weak">{format!("{label}：")}</span>
                    {text}
                </p>
            })}
            <div class="actions">
                <button type="button" class="primary" on:click=click_fn(move |_| decide())>
                    {decide_label}
                </button>
                <button type="button" on:click=click_fn(move |_| back())>"選び直す"</button>
            </div>
        </div>
    }
    .into_any()
}

/// 1つ選択：押すと送る待ちに入り、その下に取り消しと残り時間を出す。戻せない判断は、押すと戻せない
/// ことを出し、もう一度押すと送る待ちに入る（数秒の取り消しはそのあとも付く）。
fn one_tap_choices(
    item: &AttentionItem,
    sending: Sending,
    hold: Memo<Hold>,
    heavy: bool,
    how: StoredValue<Option<(&'static str, String)>>,
    blocked: Signal<bool>,
) -> AnyView {
    let labels = StoredValue::new(item.options.clone());
    let buttons = (0_u32..)
        .zip(&item.options)
        .map(|(index, label)| ChoiceItem {
            label: label.clone(),
            recommended: item.recommended == Some(index),
        })
        .collect();
    // 戻せない判断で、選んで確かめを出している肢。
    let confirming = RwSignal::new(None::<u32>);
    let chosen = Signal::derive(move || {
        hold.with(|h| h.chosen())
            .or_else(|| confirming.get())
            .map(|i| i as usize)
    });
    let locked =
        Signal::derive(move || sending.locked() || blocked.get() || hold.with(Hold::locks_choices));
    let decide = {
        let id = item.id.clone();
        let ask = short_ask(item);
        move |index: u32| {
            let Some(label) = labels.with_value(|l| l.get(index as usize).cloned()) else {
                return;
            };
            confirming.set(None);
            sending.error.set(None);
            explained::clear_error(&id);
            hold_choice(id.clone(), index, label, ask.clone());
        }
    };
    let pick = {
        let decide = decide.clone();
        Callback::new(move |index: usize| {
            let Ok(index) = u32::try_from(index) else {
                return;
            };
            if heavy && confirming.get_untracked() != Some(index) {
                confirming.set(Some(index));
                return;
            }
            decide(index);
        })
    };
    let id = StoredValue::new(item.id.clone());
    let label_of = move |index: u32| {
        labels
            .with_value(|l| l.get(index as usize).cloned())
            .unwrap_or_default()
    };
    let status = move || {
        match hold.get() {
        // 選べない理由は [`rollback_view`] が出すので、押し方の案内は出さない。
        Hold::Idle if blocked.get() => ().into_any(),
        Hold::RollbackNeeded { .. } => ().into_any(),
        Hold::Idle => match confirming.get() {
            Some(index) => {
                let decide = decide.clone();
                second_press_view(
                    answer::second_press_note(&label_of(index)),
                    how,
                    format!("「{}」で決める", label_of(index)),
                    move || decide(index),
                    move || confirming.set(None),
                )
            }
            None if heavy => view! {
                <p class="weak answer-hint">
                    {format!(
                        "戻せない判断です。押すと戻せないことを出し、もう一度押すと決まります。決めたあと {} 秒は取り消せます。",
                        answer::UNDO_MS / 1_000.0,
                    )}
                </p>
            }
            .into_any(),
            None => view! {
                <p class="weak answer-hint">
                    {format!(
                        "押すと {} 秒後に送ります。送るまでは取り消せます。",
                        answer::UNDO_MS / 1_000.0,
                    )}
                </p>
            }
            .into_any(),
        },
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
                        on:click=click_fn(move |_| {
                            undo_choice(&id.get_value());
                        })
                    >
                        "取り消す"
                    </button>
                    <button type="button" on:click=click_fn(move |_| send_held(id.get_value(), true))>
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
                    on:click=click_fn(move |_| {
                        super::attention::answer_started(&id.get_value(), false);
                        send_held(id.get_value(), true);
                    })
                >
                    "もう一度送る"
                </button>
            </div>
        }
        .into_any(),
        Hold::Queued { index } => view! {
            <p class="notice notice-amber answer-queued" role="status" data-ui="answer-queued">
                {format!(
                    "つながっていないため、「{}」はまだ送っていません。つながったら自動で送ります（この端末に保存してあります）。",
                    label_of(index),
                )}
            </p>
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
    }
    };
    view! {
        <ChoiceButtons items=buttons chosen=chosen locked=locked pick=pick wide=true />
        {status}
    }
    .into_any()
}

/// 修正して承認：案を選び、直してほしいことを添えて「回答する」で送る。1タップにはしない
/// （直した中身を確かめてから送る）。
fn edit_choice_view(
    item: &AttentionItem,
    sending: Sending,
    others_locked: impl Fn() -> bool + Copy + Send + Sync + 'static,
) -> AnyView {
    let picked = RwSignal::new(answer::edit_choice(item));
    let edits = RwSignal::new(String::new());
    edit_fold(EditFold {
        labels: item.options.clone(),
        open: false,
        picked: Signal::derive(move || Some(picked.get())),
        pick: Callback::new(move |index| {
            picked.try_set(index);
        }),
        edits: edits.into(),
        write: Callback::new(move |text| {
            edits.try_set(text);
        }),
        locked: Signal::derive(others_locked),
        send: Callback::new(move |()| {
            let (Some(index), Some(text)) = (picked.try_get_untracked(), edits.try_get_untracked())
            else {
                return;
            };
            if let Some(answer) = answer::edited_choice(index, &text) {
                sending.send(answer);
            }
        }),
    })
}

/// 「修正して承認する」の折りたたみの中身。書きかけの持ち方と送り方は、使う側（従来の回答欄と、正式パックの
/// 回答欄 `view::explained`）が渡す。
pub(super) struct EditFold {
    /// 案の名前。
    pub labels: Vec<String>,
    /// 最初から開いておくか。
    pub open: bool,
    /// 直す案の位置。`None` なら選び直してもらう。
    pub picked: Signal<Option<u32>>,
    pub pick: Callback<u32>,
    /// 直してほしいこと。
    pub edits: Signal<String>,
    pub write: Callback<String>,
    pub locked: Signal<bool>,
    pub send: Callback<()>,
}

/// 「修正して承認する」の折りたたみ。
pub(super) fn edit_fold(fold: EditFold) -> AnyView {
    let EditFold {
        labels,
        open,
        picked,
        pick,
        edits,
        write,
        locked,
        send,
    } = fold;
    let first = picked.get_untracked();
    let options = (0_u32..)
        .zip(labels.clone())
        .map(|(index, label)| {
            view! { <option value=index.to_string() selected=Some(index) == first>{label}</option> }
        })
        .collect_view();
    let pick_again = first.is_none().then(|| {
        view! { <option value="" selected=true disabled=true>"案を選び直してください"</option> }
    });
    let labels = StoredValue::new(labels);
    let send_label = move || {
        let label = picked
            .get()
            .and_then(|index| labels.with_value(|l| l.get(index as usize).cloned()));
        match label {
            Some(label) => format!("「{label}」に直してほしいことを添えて回答"),
            None => "案を選び直してください".to_owned(),
        }
    };
    view! {
        <details class="fold answer-edit" data-ui="answer-edit" open=open>
            <summary>"修正して承認する"</summary>
            <p class="weak">"案を選び、直してほしいことを添えて答えます。相手は出し直さずに、選んだ案をそのとおり直して進めます。"</p>
            <select
                aria-label="直す案"
                prop:value=move || picked.get().map(|index| index.to_string()).unwrap_or_default()
                on:change=change_fn(move |ev| {
                    if let Ok(index) = event_target_value(&ev).parse::<u32>() {
                        pick.try_run(index);
                    }
                })
            >
                {pick_again}
                {options}
            </select>
            <textarea
                class="draft-text"
                rows="3"
                placeholder="直してほしいこと（例：題を短くする）"
                aria-label="直してほしいこと"
                prop:value=move || edits.get()
                on:input=change_fn(move |ev| {
                    write.try_run(event_target_value(&ev));
                })
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || {
                        locked.get()
                            || picked.with(Option::is_none)
                            || edits.with(|t| t.trim().is_empty())
                    }
                    on:click=click_fn(move |_| {
                        send.try_run(());
                    })
                >
                    {send_label}
                </button>
            </div>
        </details>
    }
    .into_any()
}

/// 許可すると起きること（段階、触るファイル、実行するコマンド、外への送り先、変更の見本）。サービスが
/// 読み取った分だけ出す。
fn impact_view(item: &AttentionItem) -> Option<AnyView> {
    let impact = item
        .display
        .as_ref()
        .and_then(|d| d.impact.clone())
        .unwrap_or_default();
    let risk = item.risk.map(|risk| format!("段階：{}", risk.label()));
    if impact.is_empty() && risk.is_none() {
        return None;
    }
    let line = |name: &str, values: &[String]| {
        (!values.is_empty()).then(|| {
            let text = format!("{name}：{}", values.join("、"));
            view! { <li>{text}</li> }
        })
    };
    let files = line("触るファイル", &impact.files);
    let commands = line("実行するコマンド", &impact.commands);
    // コマンドの送り先は字面から読めた分だけなので、そう書く（すべてとは限らない）。
    let from_command = item
        .permission
        .as_ref()
        .is_some_and(|p| p.tool_name == "Bash" && !answer::is_bot_write(&item.id));
    let destinations = line(
        if from_command {
            "読み取れた送り先"
        } else {
            "外への送り先"
        },
        &impact.destinations,
    );
    let diffs = impact
        .diffs
        .iter()
        .map(|diff| {
            let lines = answer::diff_lines(diff)
                .into_iter()
                .map(|(added, text)| {
                    let class = if added { "diff-add" } else { "diff-del" };
                    view! { <span class=class>{text}</span> }
                })
                .collect_view();
            let head = answer::diff_head(diff);
            view! {
                <p class="weak">{head}</p>
                <pre class="diff answer-diff">{lines}</pre>
            }
        })
        .collect_view();
    let more = impact
        .more_diffs
        .map(|count| view! { <p class="weak">{format!("ほか {count} 件の書き換え")}</p> });
    let has_diffs = !impact.diffs.is_empty() || impact.more_diffs.is_some();
    Some(
        view! {
            <div class="answer-impact" data-ui="answer-impact">
                <ul class="answer-impact-list">
                    {risk.map(|text| view! { <li>{text}</li> })}
                    {files}
                    {commands}
                    {destinations}
                </ul>
                {has_diffs.then(|| view! {
                    <details class="fold answer-diffs">
                        <summary>"変更の見本"</summary>
                        {diffs}
                        {more}
                    </details>
                })}
            </div>
        }
        .into_any(),
    )
}

/// 送るまでの残りの秒数（切り上げ）。
fn seconds_left(due_ms: f64) -> u32 {
    ((due_ms - browser::now_ms()) / 1_000.0).ceil().max(0.0) as u32
}

/// 複数選択：選んでから「回答する」で送る。推奨の案は最初から選んでおく。
fn multi_choices(
    item: &AttentionItem,
    sending: Sending,
    heavy: bool,
    how: StoredValue<Option<(&'static str, String)>>,
    blocked: Signal<bool>,
) -> AnyView {
    let selected = RwSignal::new(answer::initial_selection(item));
    // 戻せない判断（#268）で、「回答する」を一度押して確かめを出しているか。選び直すと消す。
    let confirming = RwSignal::new(false);
    let send = move || {
        confirming.set(false);
        sending.send(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: selected.get_untracked(),
            edits: None,
            reason: None,
        }))
    };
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
                    disabled=move || blocked.get()
                    on:click=click_fn(move |_| {
                        confirming.set(false);
                        selected.update(|s| answer::toggle(s, index, true));
                    })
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
        {move || confirming.get().then(|| {
            second_press_view(
                "選んだ答えは、通すと戻せません。".to_owned(),
                how,
                "このまま回答する".to_owned(),
                send,
                move || confirming.set(false),
            )
        })}
        <div class="actions" hidden=move || confirming.get()>
            <button
                type="button"
                class="primary"
                disabled=move || sending.locked() || blocked.get() || selected.with(Vec::is_empty)
                on:click=click_fn(move |_| {
                    if heavy {
                        confirming.set(true);
                    } else {
                        send();
                    }
                })
            >
                "回答する"
            </button>
        </div>
    }
    .into_any()
}
