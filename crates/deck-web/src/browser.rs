//! ブラウザの持ち物を読み書きする層。保存したモード（localStorage）、タブの間だけの保存（sessionStorage）と、
//! 回線の情報（`navigator.connection`）。
//!
//! どちらも使えないことがある（プライベートブラウズ、iOS の Safari）。そのときは無いものとして扱う。

use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

use deck_api::StateSnapshot;

use std::cell::{Cell, RefCell};

use crate::base::{DataMode, NetworkHint};
use crate::reconnect::Wake;
use crate::theme::{self, ThemeChoice};
use crate::{cache, draft_store, mode, pin, quick_reply, review, snooze, unread};

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// タブを閉じるまで残る保存（sessionStorage）。再読み込みや、裏で捨てられたタブを開き直したときも残る。
fn session_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok().flatten()
}

/// タブの間だけの保存から読む。
pub fn session_item(key: &str) -> Option<String> {
    session_storage()?.get_item(key).ok().flatten()
}

/// タブの間だけの保存に書く。`None` なら消す。書けなくても画面は動く。
pub fn store_session_item(key: &str, value: Option<&str>) {
    if let Some(storage) = session_storage() {
        let _ = match value {
            Some(value) => storage.set_item(key, value),
            None => storage.remove_item(key),
        };
    }
}

/// 保存したモード。
pub fn stored_mode() -> Option<DataMode> {
    let value = storage()?.get_item(mode::STORAGE_KEY).ok().flatten()?;
    mode::from_stored(&value)
}

/// モードを保存する。書けなくても画面は動く。
pub fn store_mode(value: DataMode) {
    if let Some(storage) = storage() {
        let _ = storage.set_item(mode::STORAGE_KEY, mode::to_stored(value));
    }
}

/// 前回保存した状態。読めないもの（形が変わったなど）は消して、無いものとして扱う。
pub fn stored_snapshot() -> Option<StateSnapshot> {
    let storage = storage()?;
    let text = storage.get_item(cache::STORAGE_KEY).ok().flatten()?;
    let snapshot = cache::decode(&text);
    if snapshot.is_none() {
        let _ = storage.remove_item(cache::STORAGE_KEY);
    }
    snapshot
}

/// 状態を保存する。書けないとき（容量切れ）は、まず下書きを古いものから空けて書き直し、それでも
/// 書けなければ前の状態を消してから書き直す（下書きのせいで前の状態を失わない）。
/// 大きすぎるときと、それでも書けないときは、古いものを残さず消す。
pub fn store_snapshot(snapshot: &StateSnapshot) {
    let Some(storage) = storage() else {
        return;
    };
    let Some(text) = cache::encode(snapshot) else {
        let _ = storage.remove_item(cache::STORAGE_KEY);
        return;
    };
    let write = || storage.set_item(cache::STORAGE_KEY, &text).is_ok();
    if write() {
        return;
    }
    // 前の状態より大きくなった分に、ゆとりを足して空ける。
    let old = storage
        .get_item(cache::STORAGE_KEY)
        .ok()
        .flatten()
        .map_or(0, |old| draft_store::units(&old));
    let need = draft_store::units(&text).saturating_sub(old) + SNAPSHOT_SLACK_UNITS;
    let local = Local(Some(storage.clone()));
    if draft_store::evict(&local, now_ms(), None, need) && write() {
        return;
    }
    let _ = storage.remove_item(cache::STORAGE_KEY);
    let _ = write();
}

/// 状態を書けなかったときに、下書きから空けるゆとり（UTF-16 の単位の数）。
const SNAPSHOT_SLACK_UNITS: usize = 64 * 1024;

/// この端末の配色の選び方。保存が無ければ既定（ダーク）。
pub fn stored_theme() -> ThemeChoice {
    let value = storage().and_then(|storage| storage.get_item(theme::STORAGE_KEY).ok().flatten());
    theme::from_storage(value.as_deref())
}

#[wasm_bindgen]
extern "C" {
    /// index.html の先頭のスクリプトが置く、保存した選択から配色を付け直す関数。
    #[wasm_bindgen(js_name = deckApplyTheme, catch)]
    fn deck_apply_theme() -> Result<(), JsValue>;
}

/// 配色の選び方を保存し、画面に当てる。書けなくても画面は動く（当てるのは保存できたときだけ）。
pub fn store_theme(choice: ThemeChoice) {
    store_look(theme::STORAGE_KEY, choice.to_stored());
}

/// この端末の文字の大きさ（#265）。保存が無ければ標準。
pub fn stored_text_size() -> theme::TextSize {
    theme::TextSize::from_storage(stored_look(theme::TEXT_SIZE_KEY).as_deref())
}

/// 文字の大きさを保存し、画面に当てる。
pub fn store_text_size(size: theme::TextSize) {
    store_look(theme::TEXT_SIZE_KEY, size.to_stored());
}

/// この端末のコードのフォント（#265）。保存が無ければ端末の標準。
pub fn stored_code_font() -> theme::CodeFont {
    theme::CodeFont::from_storage(stored_look(theme::CODE_FONT_KEY).as_deref())
}

/// コードのフォントを保存し、画面に当てる。
pub fn store_code_font(font: theme::CodeFont) {
    store_look(theme::CODE_FONT_KEY, font.to_stored());
}

/// この端末の表示の密度（#238）。保存が無ければ標準。
pub fn stored_density() -> theme::Density {
    theme::Density::from_storage(stored_look(theme::DENSITY_KEY).as_deref())
}

/// 表示の密度を保存し、画面に当てる。
pub fn store_density(density: theme::Density) {
    store_look(theme::DENSITY_KEY, density.to_stored());
}

fn stored_look(key: &str) -> Option<String> {
    storage().and_then(|storage| storage.get_item(key).ok().flatten())
}

/// 見た目の設定を1つ保存し、index.html のスクリプトで付け直す。
fn store_look(key: &str, value: &str) {
    if let Some(storage) = storage()
        && storage.set_item(key, value).is_ok()
    {
        let _ = deck_apply_theme();
    }
}

/// チャットの右の欄を畳んだことを覚えるキー。
const SIDE_RAIL_KEY: &str = "deck-web.side-rail-hidden";

/// チャットの右の欄を畳んでいるか。保存がなければ開いておく。
pub fn stored_side_rail_hidden() -> bool {
    storage()
        .and_then(|storage| storage.get_item(SIDE_RAIL_KEY).ok().flatten())
        .is_some_and(|value| value == "1")
}

/// チャットの右の欄を畳んだかを保存する。書けなくても画面は動く。
pub fn store_side_rail_hidden(hidden: bool) {
    if let Some(storage) = storage() {
        let _ = if hidden {
            storage.set_item(SIDE_RAIL_KEY, "1")
        } else {
            storage.remove_item(SIDE_RAIL_KEY)
        };
    }
}

/// 広い画面で、企画の看板の右に bot の欄を開いておくかを覚えるキー（#351）。
const BOT_PANE_KEY: &str = "deck-web.bot-pane-open";

/// 看板の右に bot の欄を並べて出せる広さの画面か（CSS の `min-width: 1280px` と同じ境）。
pub fn wide_screen() -> bool {
    web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|width| width.as_f64())
        .is_some_and(|width| width >= 1280.0)
}

/// 広い画面で bot の欄を開いておくか。保存がなければ閉じておき、看板を広く使う。
pub fn stored_bot_pane_open() -> bool {
    storage()
        .and_then(|storage| storage.get_item(BOT_PANE_KEY).ok().flatten())
        .is_some_and(|value| value == "1")
}

/// 広い画面で bot の欄を開いておくかを保存する。書けなくても画面は動く。
pub fn store_bot_pane_open(open: bool) {
    if let Some(storage) = storage() {
        let _ = if open {
            storage.set_item(BOT_PANE_KEY, "1")
        } else {
            storage.remove_item(BOT_PANE_KEY)
        };
    }
}

/// 左のバーの畳み状態を覚えるキーの前に付ける名前。
const NAV_KEY_PREFIX: &str = "deck-web.nav.";

/// 左のバーの畳み状態（バー全体、節ごと）。保存がなければ開いておく（`false`）。
pub fn stored_nav_collapsed(part: &str) -> bool {
    storage()
        .and_then(|storage| {
            storage
                .get_item(&format!("{NAV_KEY_PREFIX}{part}"))
                .ok()
                .flatten()
        })
        .is_some_and(|value| value == "1")
}

/// 左のバーの畳み状態を保存する。書けなくても画面は動く。
pub fn store_nav_collapsed(part: &str, collapsed: bool) {
    if let Some(storage) = storage() {
        let key = format!("{NAV_KEY_PREFIX}{part}");
        let _ = if collapsed {
            storage.set_item(&key, "1")
        } else {
            storage.remove_item(&key)
        };
    }
}

/// この端末でスヌーズ中の判断待ち。保存が無いもの、形が読めないものは空。保存先が使えない、読めない
/// ときは `None`（画面の中の表をそのまま使う）。
pub fn stored_snoozes() -> Option<snooze::Snoozes> {
    let raw = storage()?.get_item(snooze::STORAGE_KEY).ok()?;
    Some(raw.map_or_else(snooze::Snoozes::default, |raw| {
        snooze::Snoozes::decode(&raw)
    }))
}

/// スヌーズ中の判断待ちを保存する。空なら消す。書けたら `true`（[`store_small`] の決まり）。
pub fn store_snoozes(snoozes: &snooze::Snoozes) -> bool {
    store_small(snooze::STORAGE_KEY, snoozes.encode().as_deref())
}

/// この端末でピン留めした企画（#172）。保存が無いもの、形が読めないものは空。保存先が使えない、
/// 読めないときは `None`（画面の中の表をそのまま使う）。
pub fn stored_pins() -> Option<pin::Pins> {
    let raw = storage()?.get_item(pin::STORAGE_KEY).ok()?;
    Some(raw.map_or_else(pin::Pins::default, |raw| pin::Pins::decode(&raw)))
}

/// ピン留めした企画を保存する。空なら消す。書けたら `true`（[`store_small`] の決まり）。
pub fn store_pins(pins: &pin::Pins) -> bool {
    store_small(pin::STORAGE_KEY, pins.encode().as_deref())
}

/// この端末の既読の位置。保存が無いもの、形が読めないものは空。保存先が使えない、読めないときは
/// `None`（画面の中の表をそのまま使う）。
pub fn stored_read_marks() -> Option<unread::ReadMarks> {
    let raw = storage()?.get_item(unread::STORAGE_KEY).ok()?;
    Some(raw.map_or_else(unread::ReadMarks::default, |raw| {
        unread::ReadMarks::decode(&raw)
    }))
}

/// 既読の位置を保存する。書けたら `true`（[`store_small`] の決まり）。
pub fn store_read_marks(marks: &unread::ReadMarks) -> bool {
    store_small(unread::STORAGE_KEY, marks.encode().as_deref())
}

/// この端末の定型文。保存が無いもの、形が読めないものは既定の定型文。保存先が使えない、読めない
/// ときは `None`（画面の中の値をそのまま使う）。
pub fn stored_quick_replies() -> Option<quick_reply::QuickReplies> {
    let raw = storage()?.get_item(quick_reply::STORAGE_KEY).ok()?;
    Some(quick_reply::QuickReplies::decode(raw.as_deref()))
}

/// 定型文を保存する。既定の定型文なら保存を消す。書けたら `true`（[`store_small`] の決まり）。
/// 保存先に新しい版の deck-web が書いたものがあれば、上書きも消しもせず `false`。
pub fn store_quick_replies(replies: &quick_reply::QuickReplies) -> bool {
    if replies.is_newer() || stored_quick_replies().is_some_and(|now| now.is_newer()) {
        return false;
    }
    store_small(quick_reply::STORAGE_KEY, replies.encode().as_deref())
}

/// この端末に溜めた、セッションの送る前のレビュー。保存が無いもの、読めないものは空。
pub fn stored_review(session: &str) -> review::Review {
    storage()
        .and_then(|storage| {
            storage
                .get_item(&review::storage_key(session))
                .ok()
                .flatten()
        })
        .map_or_else(review::Review::default, |raw| review::Review::decode(&raw))
}

/// セッションの送る前のレビューを保存する。空なら消す。書けたら `true`（[`store_small`] の決まり）。
pub fn store_review(session: &str, value: &review::Review) -> bool {
    store_small(&review::storage_key(session), value.encode().as_deref())
}

/// 同じタブの中で、レビューの保存を直接書き換えたことを知らせる出来事の名前。`storage` の出来事は
/// ほかのタブにしか届かないので、こちらで知らせる。
pub const REVIEW_CHANGED_EVENT: &str = "deck-web.review-changed";

/// 送れたコメント（`ids`）を、保存から直接外す。送っている間に画面を移り、そのセッションの画面が
/// 片付いたあとでも外せるように、画面の信号を通さない。開いている画面へは [`REVIEW_CHANGED_EVENT`] で
/// 知らせ、読み直させる。
pub fn remove_sent_review(session: &str, ids: &[u32]) {
    let mut stored = stored_review(session);
    if stored.remove_all(ids) {
        store_review(session, &stored);
    }
    if let Some(window) = web_sys::window()
        && let Ok(event) = web_sys::Event::new(REVIEW_CHANGED_EVENT)
    {
        let _ = window.dispatch_event(&event);
    }
}

/// ブラウザの履歴を1つ戻る。戻る先が無い（このタブで開いた最初の画面）ときは何もせず `false`。
pub fn go_back() -> bool {
    let Some(history) = web_sys::window().and_then(|window| window.history().ok()) else {
        return false;
    };
    history.length().is_ok_and(|length| length > 1) && history.back().is_ok()
}

/// 見送った外の人の Issue（`owner/repo#番号`）を覚えるキー（#438）。
const OUTSIDE_SKIPPED_KEY: &str = "deck-web.outside-skipped";

/// この端末で見送った外の人の Issue。読めなければ空。
pub fn stored_outside_skipped() -> Vec<String> {
    storage()
        .and_then(|storage| storage.get_item(OUTSIDE_SKIPPED_KEY).ok().flatten())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// 見送った外の人の Issue を保存する。空なら消す。書けなくても画面は動く。
pub fn store_outside_skipped(keys: &[String]) {
    let raw = (!keys.is_empty())
        .then(|| serde_json::to_string(keys).ok())
        .flatten();
    let _ = store_small(OUTSIDE_SKIPPED_KEY, raw.as_deref());
}

/// 端末の小さな表（スヌーズ、既読の位置、定型文、ピン留め）を `key` に書く。`raw` が `None` なら消す。書けたら `true`。
///
/// 書けないとき（容量切れ）は、下書きは消さない。前と比べて増える分を、前回保存した状態
/// （[`cache::STORAGE_KEY`]、サービスから取り直せる）を消して空けられるときだけ、それを消して書き直す。
/// それでも書けなければ諦める（画面の中の表は続け、開き直すと戻る）。
fn store_small(key: &str, raw: Option<&str>) -> bool {
    let Some(storage) = storage() else {
        return false;
    };
    let Some(raw) = raw else {
        return storage.remove_item(key).is_ok();
    };
    let write = || storage.set_item(key, raw).is_ok();
    if write() {
        return true;
    }
    let old = storage
        .get_item(key)
        .ok()
        .flatten()
        .map_or(draft_store::units(key), |old| {
            draft_store::units(key) + draft_store::units(&old)
        });
    let need = (draft_store::units(key) + draft_store::units(raw)).saturating_sub(old);
    let cached = storage
        .get_item(cache::STORAGE_KEY)
        .ok()
        .flatten()
        .map_or(0, |text| {
            draft_store::units(cache::STORAGE_KEY) + draft_store::units(&text)
        });
    if need == 0 || cached < need {
        return false;
    }
    let _ = storage.remove_item(cache::STORAGE_KEY);
    write()
}

/// ほかのタブが localStorage の `key` を書き換えた（消した、全部消した）ときに `on_change` を呼ぶ。
/// 自分のタブが書いたときは呼ばれない。ページが開いている間ずっと続ける。
pub fn watch_storage(key: &'static str, on_change: impl Fn() + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let callback = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
        // `key` が null なのは、ほかのタブが全部消したとき。
        let changed = js_sys::Reflect::get(&event, &"key".into())
            .ok()
            .is_none_or(|name| name.is_null() || name.as_string().is_some_and(|name| name == key));
        if changed {
            on_change();
        }
    });
    let _ = window.add_event_listener_with_callback("storage", callback.as_ref().unchecked_ref());
    callback.forget();
}

/// 下書きを置く localStorage。使えないブラウザでは、読めず書けないものとして扱う。
struct Local(Option<web_sys::Storage>);

impl Local {
    fn open() -> Self {
        Self(storage())
    }
}

impl draft_store::Store for Local {
    fn get(&self, name: &str) -> Option<String> {
        self.0.as_ref()?.get_item(name).ok().flatten()
    }

    fn set(&self, name: &str, value: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|storage| storage.set_item(name, value).is_ok())
    }

    fn remove(&self, name: &str) {
        if let Some(storage) = &self.0 {
            let _ = storage.remove_item(name);
        }
    }

    fn names(&self) -> Vec<String> {
        let Some(storage) = &self.0 else {
            return Vec::new();
        };
        let count = storage.length().unwrap_or(0);
        (0..count)
            .filter_map(|index| storage.key(index).ok().flatten())
            .collect()
    }
}

thread_local! {
    /// 書くのを待っている下書き。打つのが止まってから、まとめて書く。
    static PENDING_DRAFTS: RefCell<draft_store::Pending> = RefCell::new(draft_store::Pending::default());
    /// 待っている書き込みのタイマー。
    static DRAFT_TIMER: Cell<Option<i32>> = const { Cell::new(None) };
    /// 待ち終えたときに呼ぶもの。ページが開いている間ずっと使い回す。
    static DRAFT_TICK: Closure<dyn FnMut()> = Closure::new(flush_drafts);
    /// 画面が隠れるときに書く見張りを付けたか。
    static DRAFT_HIDE_WATCHED: Cell<bool> = const { Cell::new(false) };
}

/// 残した下書き（`name` は [`draft_store::storage_key`]）。書くのを待っているものがあれば、そちらを返す。
/// 読めないもの、古すぎるものは消して、無いものとして扱う。
pub fn stored_draft(name: &str) -> Option<draft_store::Restored> {
    PENDING_DRAFTS.with_borrow(|pending| pending.read(&Local::open(), name, now_ms()))
}

/// 下書きを残す。すぐには書かず、打つのが止まってから（[`draft_store::DEBOUNCE_MS`]）書く。
/// 画面が隠れるとき（裏に回す、閉じる）は待たずに書く。書けなくても入力は止めない。
/// `maybe_sent` は、先に届いているかもしれない文が入っているか（#1639）。
pub fn save_draft(name: String, text: String, maybe_sent: bool) {
    PENDING_DRAFTS.with_borrow_mut(|pending| pending.insert(name, text, maybe_sent));
    let Some(window) = web_sys::window() else {
        return;
    };
    if let Some(timer) = DRAFT_TIMER.take() {
        window.clear_timeout_with_handle(timer);
    }
    let timer = DRAFT_TICK.with(|tick| {
        window
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                tick.as_ref().unchecked_ref(),
                draft_store::DEBOUNCE_MS,
            )
            .ok()
    });
    DRAFT_TIMER.set(timer);
    if !DRAFT_HIDE_WATCHED.replace(true) {
        watch_hide(flush_drafts);
    }
}

/// 下書きを消す（送る文を順番待ちに入れた、送れた）。書くのを待っているものも捨てる。
pub fn forget_draft(name: &str) {
    PENDING_DRAFTS.with_borrow_mut(|pending| pending.forget(&Local::open(), name));
}

/// 書くのを待っている下書きを、いますぐ全部書く。書けないとき（容量切れ）は、ほかの古い下書きを
/// 捨ててもう一度書き、それでも書けなければ古い文を残さないよう消す。
pub fn flush_drafts() {
    if let Some(timer) = DRAFT_TIMER.take()
        && let Some(window) = web_sys::window()
    {
        window.clear_timeout_with_handle(timer);
    }
    if PENDING_DRAFTS.with_borrow(draft_store::Pending::is_empty) {
        return;
    }
    let local = Local::open();
    let now = now_ms();
    PENDING_DRAFTS.with_borrow_mut(|pending| pending.flush(&local, now));
}

/// `navigator.connection`。Safari では無い。
fn connection() -> Option<JsValue> {
    let navigator = web_sys::window()?.navigator();
    let connection = js_sys::Reflect::get(&navigator, &"connection".into()).ok()?;
    (!connection.is_undefined() && !connection.is_null()).then_some(connection)
}

/// いまの回線の情報。
pub fn network_hint() -> NetworkHint {
    let Some(connection) = connection() else {
        return NetworkHint::default();
    };
    let field = |name: &str| js_sys::Reflect::get(&connection, &name.into()).ok();
    NetworkHint {
        save_data: field("saveData").and_then(|v| v.as_bool()).unwrap_or(false),
        effective_type: field("effectiveType").and_then(|v| v.as_string()),
        downlink_kbps: field("downlink")
            .and_then(|v| v.as_f64())
            .filter(|mbps| mbps.is_finite() && *mbps >= 0.0)
            // 見積もりは 10 Mbps で頭打ちなので、u32 に収まる。
            .map(|mbps| (mbps * 1000.0).round() as u32),
    }
}

/// 回線の情報が変わったら `on_change` を呼ぶ。ページが開いている間ずっと続ける。
pub fn watch_network(on_change: impl Fn() + 'static) {
    let Some(target) = connection().and_then(|c| c.dyn_into::<web_sys::EventTarget>().ok()) else {
        return;
    };
    let callback = Closure::<dyn FnMut()>::new(on_change);
    let _ = target.add_event_listener_with_callback("change", callback.as_ref().unchecked_ref());
    callback.forget();
}

/// いまの時刻（ミリ秒）。
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// 画面が見えているか。分からなければ見えているとみなす。
pub fn is_visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_none_or(|d| !d.hidden())
}

/// 画面が前面に戻ったとき、ページが表示されたとき、回線が戻ったときに `on_wake` を呼ぶ。
/// ページが開いている間ずっと続ける。
pub fn watch_wake(on_wake: impl Fn(Wake) + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_wake = std::rc::Rc::new(on_wake);
    let listen = |target: &web_sys::EventTarget, name: &str, wake: Wake| {
        let on_wake = std::rc::Rc::clone(&on_wake);
        let callback = Closure::<dyn FnMut()>::new(move || {
            // 隠れたときの visibilitychange は無視する。
            if wake != Wake::Visible || is_visible() {
                on_wake(wake);
            }
        });
        let _ = target.add_event_listener_with_callback(name, callback.as_ref().unchecked_ref());
        callback.forget();
    };
    if let Some(document) = window.document() {
        listen(&document, "visibilitychange", Wake::Visible);
    }
    listen(&window, "pageshow", Wake::PageShow);
    listen(&window, "online", Wake::Online);
}

/// 画面が隠れるとき（裏に回す、閉じる）に `on_hide` を呼ぶ。iPhone の Safari は裏で止められることがあるので、
/// その前に保存するのに使う。
pub fn watch_hide(on_hide: impl Fn() + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_hide = std::rc::Rc::new(on_hide);
    let listen = |target: &web_sys::EventTarget, name: &str, only_hidden: bool| {
        let on_hide = std::rc::Rc::clone(&on_hide);
        let callback = Closure::<dyn FnMut()>::new(move || {
            if !only_hidden || !is_visible() {
                on_hide();
            }
        });
        let _ = target.add_event_listener_with_callback(name, callback.as_ref().unchecked_ref());
        callback.forget();
    };
    if let Some(document) = window.document() {
        listen(&document, "visibilitychange", true);
    }
    listen(&window, "pagehide", false);
}
