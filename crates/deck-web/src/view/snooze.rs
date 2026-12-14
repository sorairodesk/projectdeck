//! 判断待ちの「あとで見る」（スヌーズ）の画面側。決め事は [`crate::snooze`]。
//!
//! スヌーズの表と時計はアプリが持つ（画面の Owner に属さない）。時計は1分ごとと、画面が前面に戻った
//! ときに進め、時刻が来た判断待ちはそのとき一覧に戻る。判断待ちごとのタイマーは持たない。
//! 判断待ちの数は、どこでも [`count`]（スヌーズ中を除く）で数える。
//!
//! 保存先（localStorage）は、ほかのタブと分け合う。書くときはいつも保存先を読み直し、その操作だけを
//! 当てて書く（[`change`]、表をまるごと上書きして、ほかのタブの変更を消さない）。ほかのタブが書いたら
//! `storage` の出来事で読み直す。書けなかった（容量切れ）スヌーズは、画面の中だけで続ける（[`UNSAVED`]）。

use std::cell::{Cell, RefCell};

use deck_api::{AttentionId, AttentionItem, Rev, StateSnapshot, Timestamp};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::Closure;

use crate::browser;
use crate::snooze::{self, Later, Snoozes};
use crate::sync::Shared;
use crate::view::answer;
use crate::view::attention::display;
use crate::view::attention::lazy_part::{LazyPart, extra_part};
use crate::view::time::{now, utc_offset_secs};

/// 時計を進める間（ミリ秒）。
const TICK_MS: i32 = 60_000;

/// 前面に戻ってからこの間（ミリ秒）は、「もう開いていない」でスヌーズを捨てない（時刻で捨てるだけにする）。
/// 戻ったばかりの画面の状態は、まだ取り直す前で古いことがあるため。
const WAKE_GRACE_MS: f64 = 30_000.0;

/// ボタンの読み上げに入れる、判断待ちの題の長さの上限（文字）。
const TITLE_CHARS: usize = 30;

thread_local! {
    /// この端末でスヌーズ中の判断待ち。アプリが開いている間ずっと持つ。
    static SNOOZES: ArcRwSignal<Snoozes> =
        ArcRwSignal::new(browser::stored_snoozes().unwrap_or_default());
    /// この画面で覚えたが、保存先に書けなかったスヌーズ。保存先を読み直したときに足す。
    static UNSAVED: RefCell<Snoozes> = RefCell::new(Snoozes::default());
    /// スヌーズの時刻が来たかを決める時計。1分ごとに進む。
    static CLOCK: ArcRwSignal<Timestamp> = ArcRwSignal::new(now());
    /// 全体の状態（[`install`] が受け取る）。スヌーズしたときの状態の版を読む。
    static SNAPSHOT: Cell<Option<RwSignal<Option<StateSnapshot>>>> = const { Cell::new(None) };
    /// 最後に前面に戻った時刻（`Date.now()` のミリ秒）。
    static WOKE_MS: Cell<Option<f64>> = const { Cell::new(None) };
    /// 選び方の欄に付ける、ページの中で重ならない番号。
    static PANEL_SEQ: Cell<u32> = const { Cell::new(0) };
    /// [`install`] を済ませたか。
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// スヌーズの表と今の時計で読む。読んだところは、表が変わったときと時計が進んだときに描き直す。
pub fn with<R>(read: impl FnOnce(&Snoozes, Timestamp) -> R) -> R {
    let now = CLOCK.with(|clock| clock.get());
    SNOOZES.with(|snoozes| snoozes.with(|snoozes| read(snoozes, now)))
}

/// 判断待ちの数（スヌーズ中を除く）。札と見出しの数は、どれもこれで数える。
pub fn count(snapshot: &StateSnapshot) -> usize {
    with(|snoozes, now| snooze::shown_count(&snapshot.attention, snoozes, now))
}

/// 一覧に出す判断待ち（スヌーズ中を除く、並びは [`snooze::sort`]）。
pub fn shown(snapshot: &StateSnapshot) -> Vec<&AttentionItem> {
    with(|snoozes, now| snooze::shown(&snapshot.attention, snoozes, now))
}

/// 画面の中の表を `table` にする（違うときだけ描き直す）。
fn replace(all: &ArcRwSignal<Snoozes>, table: Snoozes) {
    all.try_maybe_update(|snoozes| {
        let changed = *snoozes != table;
        if changed {
            *snoozes = table;
        }
        (changed, ())
    });
}

/// 保存先を読み直し、`update` だけを当てて書く（ほかのタブの変更を消さない）。`update` が何か変えたら
/// （その戻り値が `true` なら）保存し、`true` を返す。保存先が使えない、読めないときは、画面の中の表に当てる。
/// 書けなかったときは、書けなかった分を画面の中だけで続ける。
fn change(update: impl FnOnce(&mut Snoozes) -> bool) -> bool {
    let all = SNOOZES.with(Clone::clone);
    let stored = browser::stored_snoozes();
    let mut table = match &stored {
        Some(stored) => UNSAVED.with_borrow(|unsaved| stored.merged(unsaved)),
        None => all.try_with_untracked(Clone::clone).unwrap_or_default(),
    };
    let changed = update(&mut table);
    if changed && let Some(stored) = &stored {
        let unsaved = if browser::store_snoozes(&table) {
            Snoozes::default()
        } else {
            table.unsaved_against(stored)
        };
        UNSAVED.replace(unsaved);
    }
    replace(&all, table);
    changed
}

/// ほかのタブが書いたスヌーズを読み直す。保存先が読めなければ、画面の中の表をそのまま使う。
fn reload() {
    let Some(stored) = browser::stored_snoozes() else {
        return;
    };
    let table = UNSAVED.with_borrow(|unsaved| stored.merged(unsaved));
    SNOOZES.with(|all| replace(all, table));
}

/// いま画面が持っている状態の版。まだ無ければ 0。
fn current_rev() -> Rev {
    SNAPSHOT
        .get()
        .and_then(|snapshot| snapshot.try_with_untracked(|s| s.as_ref().map(|s| s.rev)))
        .flatten()
        .unwrap_or(Rev(0))
}

/// `until` まで一覧から外す。時刻が過ぎていたなど、外せなかったら `false`。
fn snooze_until(id: &AttentionId, until: Timestamp) -> bool {
    let rev = current_rev();
    change(|snoozes| snoozes.snooze(id, until, now(), rev))
}

/// いますぐ一覧に戻す。
pub fn wake(id: &AttentionId) {
    change(|snoozes| snoozes.wake(id));
}

/// 時計を進める。
fn tick() {
    CLOCK.with(|clock| clock.try_set(now()));
}

/// 前面に戻ったばかりか（[`WAKE_GRACE_MS`]）。
fn just_woke() -> bool {
    WOKE_MS
        .get()
        .is_some_and(|at| browser::now_ms() - at < WAKE_GRACE_MS)
}

/// 時計と片付けの見張りを付ける。アプリの初めに、画面ごとの Owner より上（[`crate::view::root::Root`]）で
/// 1度だけ呼ぶ。
///
/// - 時計を1分ごとと、画面が前面に戻ったときに進める。前面に戻ったときと、ほかのタブが保存先を書いた
///   とき（`storage` の出来事）は、スヌーズを読み直す。
/// - 時刻が来たもの、古すぎるもの、もう開いていない判断待ちのスヌーズを捨てる。開いているかで捨てるのは、
///   サービスから取った今の状態で、前面に戻ったばかりでないときだけで、スヌーズしたときより新しい版の
///   状態に無いものだけ（[`Snoozes::prune`]）。
pub fn install(shared: Shared) {
    if INSTALLED.replace(true) {
        return;
    }
    SNAPSHOT.set(Some(shared.snapshot));
    if let Some(window) = web_sys::window() {
        let callback = Closure::<dyn FnMut()>::new(tick);
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            TICK_MS,
        );
        callback.forget();
    }
    browser::watch_storage(snooze::STORAGE_KEY, reload);
    browser::watch_wake(|_| {
        WOKE_MS.set(Some(browser::now_ms()));
        reload();
        tick();
    });
    Effect::new(move |_| {
        let Some(now) = CLOCK.with(|clock| clock.try_get()) else {
            return;
        };
        let live = shared.cached.try_get() == Some(false) && !just_woke();
        shared.snapshot.try_with(|s| {
            let open = s
                .as_ref()
                .filter(|_| live)
                .map(|s| (s.attention.as_slice(), s.rev));
            change(|snoozes| snoozes.prune(open, now));
        });
    });
}

/// ボタンの読み上げに入れる、判断待ちの題（1行目を短くしたもの）。
fn short_title(item: &AttentionItem) -> String {
    let title = display(item).title;
    let line = title
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut short: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        short.push('…');
    }
    short
}

/// 判断待ち1件の「あとで見る」。スヌーズ中なら、戻る時刻と「今すぐ戻す」を出す。
#[component]
pub fn SnoozeControl(item: AttentionItem) -> impl IntoView {
    let id = item.id.clone();
    let until = Memo::new(move |_| with(|snoozes, now| snoozes.until(&id, now)));
    move || match until.get() {
        Some(until) => view! { <SnoozedNote item=item.clone() until=until /> }.into_any(),
        None => view! { <SnoozePicker item=item.clone() /> }.into_any(),
    }
}

/// スヌーズ中の判断待ちの、戻る時刻と「今すぐ戻す」。相手が止まったままなら、そう添える。
#[component]
fn SnoozedNote(item: AttentionItem, until: Timestamp) -> impl IntoView {
    let when = snooze::when_label(until, now(), utc_offset_secs());
    let stopped = if snooze::holds_agent(&item) {
        "相手は止まっています。"
    } else {
        ""
    };
    view! {
        <div class="snooze snooze-on" data-ui="snooze-on">
            <span class="snooze-text">{format!("あとで見る：{when} に一覧へ戻ります。{stopped}")}</span>
            <WakeButton item=item />
        </div>
    }
}

/// 「今すぐ戻す」。並ぶことがあるので、読み上げには判断待ちの題を入れる。
#[component]
pub fn WakeButton(item: AttentionItem) -> impl IntoView {
    let label = format!("「{}」を今すぐ一覧へ戻す", short_title(&item));
    let id = item.id;
    view! {
        <button
            type="button"
            class="snooze-button"
            data-ui="snooze-wake"
            aria-label=label
            on:click=move |_| wake(&id)
        >
            "今すぐ戻す"
        </button>
    }
}

/// 「あとで見る」のボタンと、押すと出す時刻の選び方。1タップの答えを持っている・送っているあいだは
/// 押せない（外すと取り消しが見えなくなるのに、答えは送られるため）。
#[component]
fn SnoozePicker(item: AttentionItem) -> impl IntoView {
    let open = RwSignal::new(false);
    // 押したときに時刻が過ぎていた。開いたまま選び直してもらう。
    let expired = RwSignal::new(false);
    let title = short_title(&item);
    let panel = format!(
        "snooze-pick-{}",
        PANEL_SEQ.replace(PANEL_SEQ.get().wrapping_add(1))
    );
    let busy = {
        let id = item.id.clone();
        Memo::new(move |_| answer::is_pending(&id))
    };
    // 答えを持ち始めたら、開いていた選び方を閉じる（送れなかったときに、急に開き直さない）。
    Effect::new(move |_| {
        if busy.try_get() == Some(true) {
            open.try_set(false);
        }
    });
    let stored = StoredValue::new(item);
    // 時刻の選び方は、開いたときだけ要る欄の WASM から読む（#748）。
    let picker = {
        let title = title.clone();
        move || {
            (open.get() && !busy.get()).then(|| {
                let title = title.clone();
                view! {
                    // 注意の1行、説明の1行、時刻のボタンの並び。
                    <LazyPart
                        height=4.5
                        load=move || snooze_pick_part(stored, open, expired, title.clone())
                    />
                }
            })
        }
    };
    view! {
        <div class="snooze">
            <button
                type="button"
                class="snooze-button snooze-open"
                aria-expanded=move || (open.get() && !busy.get()).to_string()
                aria-controls=panel.clone()
                aria-label=format!("「{title}」をあとで見る")
                title=move || busy.get().then_some("答えを送るまでは、あとで見るにはできません")
                disabled=move || busy.get()
                data-ui="snooze-open"
                on:click=move |_| {
                    expired.try_set(false);
                    open.try_update(|open| *open = !*open);
                }
            >
                "あとで見る"
            </button>
            <div id=panel>{picker}</div>
        </div>
    }
}

extra_part! {
    /// 「あとで見る」の時刻の選び方を、開いたときだけ要る欄の WASM から描く（#748）。
    fn snooze_pick_part(
        stored: StoredValue<AttentionItem>,
        open: RwSignal<bool>,
        expired: RwSignal<bool>,
        title: String,
    ) {
        snooze_pick(stored, open, expired, title)
    }
}

/// 「あとで見る」の時刻の選び方。時刻が過ぎて選び直してもらうときは、その知らせも出す。
fn snooze_pick(
    stored: StoredValue<AttentionItem>,
    open: RwSignal<bool>,
    expired: RwSignal<bool>,
    title: String,
) -> impl IntoView {
    move || {
        let item = stored.try_get_value()?;
        let now = now();
        let offset = utc_offset_secs();
        let choices = snooze::choices_for(&item, now, offset);
        let note = snooze::picker_note(&item, now, offset)
            .map(|text| view! { <p class="snooze-warn" role="note">{text}</p> });
        let retry = expired.get().then(|| {
            view! {
                <p class="snooze-warn" role="alert">"時刻が過ぎました。選び直してください。"</p>
            }
        });
        let hint = if choices.is_empty() {
            "答えの期限まで間がないので、あとで見るにはできません。"
        } else {
            "この端末の一覧から外し、選んだ時刻に戻します。"
        };
        let buttons = choices
            .into_iter()
            .map(|choice| {
                let id = item.id.clone();
                let later = choice.later;
                view! {
                    <button
                        type="button"
                        class="snooze-button"
                        data-ui="snooze-choice"
                        on:click=move |_| {
                            let done = stored
                                .try_with_value(|item| fresh_until(item, later))
                                .flatten()
                                .is_some_and(|until| snooze_until(&id, until));
                            if done {
                                expired.try_set(false);
                                open.try_set(false);
                            } else {
                                expired.try_set(true);
                            }
                        }
                    >
                        {choice.label}
                    </button>
                }
            })
            .collect_view();
        Some(view! {
            <div class="snooze-pick" role="group" aria-label=format!("「{title}」をあとで見る")>
                {note}
                {retry}
                <p class="snooze-hint weak">{hint}</p>
                <div class="snooze-choices">
                    {buttons}
                    <button type="button" class="snooze-button" on:click=move |_| { open.try_set(false); }>
                        "やめる"
                    </button>
                </div>
            </div>
        })
    }
}

/// 押したときの時刻で、選んだ戻す時刻を決め直す（選び方を開いたまま時間がたつことがある）。
/// 選び方がもう無ければ（夕方や期限が近づいた）`None`。
fn fresh_until(item: &AttentionItem, later: Later) -> Option<Timestamp> {
    snooze::choices_for(item, now(), utc_offset_secs())
        .into_iter()
        .find(|choice| choice.later == later)
        .map(|choice| choice.until)
}
