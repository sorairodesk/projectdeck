//! 会話の入力欄。セッション・dot・スレッドの3つの会話が、同じこの部品を使う。
//!
//! 入力欄の右下に丸い送るボタンを置き、その下に「挿入」メニュー、写真を添えるボタンと、会話ごとの
//! 道具（プレビュー、中断など）を並べる。送るキーは Ctrl+Enter（Mac は Cmd+Enter）で、Enter だけでは
//! 改行になる。
//! 欄は書いた量に合わせて伸ばし、上限（CSS の `max-height`）を超えたら欄の中をスクロールさせる。
//! 伸ばすのは、使えるブラウザでは CSS（`field-sizing: content`）に任せ、ほかでは部品が測って決める。
//!
//! 書きかけの文と添える写真は [`Draft`] が持つ。送った文をどう扱うか（順番待ちに入れる、すぐ送る）は
//! 会話ごとに違うので、送る操作は `on_send` で持ち主に任せる。
//!
//! 外から欄へ文を入れるとき（発言の「引用して返す」、右の欄で選んだ要素の引用など）は
//! [`Draft::insert`]（焦点を移す）か [`Draft::insert_quietly`]（移さない）を使う。カーソルの所か
//! 先頭・末尾へ入れ、入れる位置と形は [`composer::insert`] が決める。会話の画面は [`ComposerSlot`] を
//! 渡しておけば、発言の側から、その会話で開いている欄へ入れられる。欄の下の「挿入」メニュー
//! （[`InsertMenu`]、コードの囲み・引用）は、選んだ文に記号を付ける [`Draft::mark`] を、定型文の札は
//! [`Draft::quick_reply`] を使う。

use std::ops::Range;

use leptos::html::Textarea;
use leptos::prelude::*;

use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::{HtmlTextAreaElement, ResizeObserver};

use crate::annotate;
use crate::browser;
use crate::composer::{
    self, Carried, InsertAt, InsertShape, Inserted, Keystroke, Measured, SEND_SHORTCUTS, can_send,
    fit_height, is_send_key, kept_on_leave, parse_px, put_back, sized_by_css,
};
use crate::draft_store;
use crate::insert_menu::{self, Markup};
use crate::outbox::{MAYBE_SENT_NOTE, Outbox, Unsent};
use crate::quick_reply;
use crate::view::attach::{AttachBar, Staged, on_dragover, on_drop, on_paste};
use crate::view::icons::send_icon;
use crate::view::insert_menu::InsertMenu;
use crate::view::markdown::markdown_view;
use crate::view::session::PaneScroll;
use crate::view::small::{Show, change_fn, click_fn, effect};

/// 1つの会話の、書きかけの文と添える写真。
///
/// 会話ごとの鍵（[`crate::composer::DraftKey`]）があれば、書きかけの文を会話ごとにブラウザへ残す
/// （下書きの自動保存）：作るとき（[`Draft::new`]）に残した文を読んで欄へ戻し、文が変わったら
/// 少し待ってから残し、送る文を順番待ちに入れて欄を空にしたとき（[`Draft::clear`]）や送れたとき
/// 残すのは文だけで、添える写真は残さない。省データモードでも残す。
#[derive(Clone, Copy)]
pub struct Draft {
    text: RwSignal<String>,
    staged: Staged,
    key: StoredValue<Option<String>>,
    /// 戻した下書きが長すぎて、頭の部分だけだった。欄の下に知らせる。
    cut: RwSignal<bool>,
    /// 先に届いているかもしれない文が入っている（#1639）。欄を空にするか送るまで、欄の下に知らせる
    /// （[`maybe_sent_note`]）。下書きと一緒に残す。
    maybe_sent: RwSignal<bool>,
    /// 注意が付いた欄から送った文の控え。戻すときに注意を付け直す（#2343）。
    carried: StoredValue<Carried>,
    /// 書く欄（`textarea`）。プレビューを出している間も、隠して残す（押した操作の中で焦点を移せる
    /// ように）。欄が片付いても、つないだ要素は外れない（tachys の `NodeRef` は消えない）ので、
    /// 読むときは [`Draft::area`] で、ページにあるかを確かめる。
    input: NodeRef<Textarea>,
    /// 欄が Markdown の見た目（プレビュー）を出しているか。[`Composer`] がつなぐ。
    preview: StoredValue<Option<RwSignal<bool>>>,
}

impl Draft {
    /// 欄。`key` は会話ごとに下書きを分ける鍵で、残した下書きがあれば、それを入れておく。
    pub fn new(key: Option<String>) -> Self {
        let saved = key.as_deref().map(draft_store::storage_key);
        let restored = saved.as_deref().and_then(browser::stored_draft);
        let cut = RwSignal::new(restored.as_ref().is_some_and(|r| r.cut));
        let maybe_sent = RwSignal::new(restored.as_ref().is_some_and(|r| r.maybe_sent));
        let restored = restored.map(|r| r.text).unwrap_or_default();
        let text = RwSignal::new(restored.clone());
        let draft = Self {
            text,
            staged: Staged::new(),
            key: StoredValue::new(key),
            cut,
            maybe_sent,
            carried: StoredValue::new(Carried::default()),
            input: NodeRef::new(),
            preview: StoredValue::new(None),
        };
        if let Some(saved) = saved {
            // 文が変わったら残す（打つたびには書かず、止まってから書く）。最初の1回は、いま戻した文と
            // 同じなら書かない（作ってから最初に動くまでに、引用などで文が変わっていれば書く）。
            let name = saved.clone();
            effect(move |first: Option<()>| {
                let now = text.get();
                if now.trim().is_empty() && maybe_sent.get_untracked() {
                    maybe_sent.set(false);
                }
                if first.is_some() || now != restored {
                    browser::save_draft(name.clone(), now, maybe_sent.get_untracked());
                }
            });
            on_cleanup(move || {
                // 画面を移って欄が片付くときは、待たずに書く。
                browser::flush_drafts();
            });
        }
        draft
    }

    /// いま書いてある文（追わない）。
    pub fn text(self) -> String {
        self.text.get_untracked()
    }

    /// 添える写真。
    pub fn staged(self) -> Staged {
        self.staged
    }

    /// 欄へ文を入れる（引用、定型文など）。入れる場所と形は [`composer::insert`] が決める。
    ///
    /// プレビューを出していたら書く欄へ戻し、欄へ焦点を移して、入れた文の後ろにカーソルを置く。
    /// 欄の高さと下書きの保存は、文が変わったのを見て欄が自分で合わせる。押されたボタンの中から呼ぶ
    /// （スマホは、押した操作の中で焦点を移さないとキーボードを出さない）。[`InsertAt::Cursor`] は、
    /// 押す直前に欄へ焦点があったとき（[`Draft::focused`]）だけ渡す（焦点が外れても欄のカーソルの
    /// 位置は残るので、前に触った古い位置へ入ってしまう）。欄が片付いていたら何もせず `false` を返す。
    ///
    /// 欄の文は丸ごと入れ替えるので、ブラウザの「元に戻す」（Ctrl+Z）の履歴には残らない（入れた引用を
    /// Ctrl+Z では消せず、それより前に打った分の履歴も消えることがある）。`execCommand("insertText")`
    /// なら残せるが、非推奨で、ブラウザによって動きが違うので使わない。
    pub fn insert(self, piece: &str, at: InsertAt, shape: InsertShape) -> bool {
        self.put(piece, at, shape, true)
    }

    /// 焦点を移さずに欄へ文を入れる（[`Draft::insert`]）。押された操作の外で入れるとき（右の欄で
    /// 選んだ要素の引用が届いたときなど）に使う。プレビューを出していれば、そのまま（見た目に入る）。
    pub fn insert_quietly(self, piece: &str, at: InsertAt, shape: InsertShape) -> bool {
        self.put(piece, at, shape, false)
    }

    /// 欄で選んだ文に記号を付ける（「挿入」メニューのコードの囲み・引用。[`insert_menu::mark`]）。
    /// `at_cursor` は押す直前に欄へ焦点があったか（[`Draft::focused`]）で、無ければ選んだ範囲は
    /// 古いので使わず、末尾に入れる。焦点の移し方とカーソルの置き方は [`Draft::insert`] と同じで、
    /// 同じく欄の文を丸ごと入れ替えるので、ブラウザの「元に戻す」の履歴には残らない。
    pub fn mark(self, markup: Markup, at_cursor: bool) -> bool {
        self.edit(at_cursor, true, |current, selection| {
            insert_menu::mark(current, selection, markup)
        })
    }

    /// 定型文を入れる（「挿入」メニューの定型文の札。[`quick_reply::put`]）。送りはしない。
    /// `at_cursor` の扱い、焦点の移し方とカーソルの置き方は [`Draft::mark`] と同じ。
    pub fn quick_reply(self, item: &str, at_cursor: bool) -> bool {
        self.edit(at_cursor, true, |current, selection| {
            quick_reply::put(current, selection, item)
        })
    }

    /// 写真への注釈の段落（#263）を置く。前に入れた段落 `old` が欄にそのまま残っていれば置き換え、
    /// なければ末尾に足す。`new` が `None` なら前の段落を消すだけ。決め方は [`annotate::place`]。
    /// 焦点は移さない（注釈の欄から戻ったところなので、キーボードを勝手に出さない）。
    pub fn put_annotation(self, old: Option<&str>, new: Option<&str>) -> bool {
        self.edit(false, false, |current, _| {
            annotate::place(current, old, new)
        })
    }

    fn put(self, piece: &str, at: InsertAt, shape: InsertShape, focus: bool) -> bool {
        self.edit(at == InsertAt::Cursor, focus, |current, selection| {
            composer::insert(current, selection.map(|r| r.start), at, shape, piece)
        })
    }

    /// 欄の文を `change` で書き換える。`change` は今の文と、欄で選んでいる範囲（バイト。何も選んで
    /// いなければカーソルの位置の空の範囲）を受け取る。範囲は `use_selection` のときだけ読み、
    /// 分からなければ `None`。`focus` なら欄へ焦点を移して、書き換えたあとのカーソルを置く。
    fn edit(
        self,
        use_selection: bool,
        focus: bool,
        change: impl FnOnce(&str, Option<Range<usize>>) -> Inserted,
    ) -> bool {
        let Some(current) = self.text.try_get_untracked() else {
            return false;
        };
        // 欄の `value` は改行を \n にして返すので、手元の文もそろえて比べる（戻した下書きが \r\n でも
        // 選んだ範囲を使える）。
        let current = composer::lf_newlines(&current, 0).text;
        let area = self.area();
        // 選んでいる範囲は、欄の文が手元の文と同じときだけ使う（食い違っていたら、位置がずれるので
        // 使わない）。
        let selection = area
            .as_ref()
            .filter(|_| use_selection)
            .filter(|area| area.value() == current)
            .and_then(|area| {
                let start = area.selection_start().ok().flatten()?;
                let end = area.selection_end().ok().flatten().unwrap_or(start);
                Some(composer::byte_range(&current, start, end))
            });
        // 入れた文（引用など）の改行もそろえ、書き換えたあとも欄の文と手元の文が同じになるようにする。
        let done = change(&current, selection);
        let done = composer::lf_newlines(&done.text, done.caret);
        let caret = composer::utf16_index(&done.text, done.caret);
        if focus {
            if let Some(preview) = self.preview.try_get_value().flatten() {
                preview.try_set(false);
            }
            // 隠している欄（プレビューの間）は、焦点を移せるよう、ここで出しておく（描画を待つと、
            // 押した操作の外になってスマホがキーボードを出さない）。
            if let Some(area) = &area {
                area.set_hidden(false);
                let _ = area.focus();
            }
        }
        self.text.try_set(done.text);
        if focus {
            // 文が欄に入ってから、カーソルを置く。
            let input = self.input;
            request_animation_frame(move || {
                let Some(area) = input
                    .try_get_untracked()
                    .flatten()
                    .filter(|area| area.is_connected())
                else {
                    return;
                };
                let _ = area.focus();
                let _ = area.set_selection_range(caret, caret);
            });
        }
        true
    }

    /// 書く欄。ページに無ければ（欄が片付いた）`None`。
    fn area(self) -> Option<HtmlTextAreaElement> {
        self.input
            .try_get_untracked()
            .flatten()
            .filter(|area| area.is_connected())
    }

    /// 欄の文を `done` に入れ替え、焦点を欄に置く（技能の一覧で選んだ文。#2431）。送りはしない。
    ///
    /// [`Draft::insert`] と違い、欄の値とカーソルはこの場で決める（次の描画を待ってカーソルを置くと、
    /// その前に打った文字より手前へ戻り、文字の順が入れ替わる）。欄が片付いていたら何もせず `false`。
    pub fn complete(self, done: Inserted) -> bool {
        let Some(area) = self.area() else {
            return false;
        };
        let caret = composer::utf16_index(&done.text, done.caret);
        area.set_value(&done.text);
        let _ = area.focus();
        let _ = area.set_selection_range(caret, caret);
        self.text.try_set(done.text);
        true
    }

    /// 書く欄へ焦点を戻す（押したボタンへ焦点が移ってしまうブラウザで、押す前に欄にあったとき）。
    /// 欄が片付いていたら何もしない。
    pub fn refocus(self) {
        if let Some(area) = self.area() {
            let _ = area.focus();
        }
    }

    /// 書く欄に焦点があるか。
    pub fn focused(self) -> bool {
        self.area().is_some_and(|area| {
            let active = document().active_element();
            area.is_same_node(active.as_ref().map(AsRef::as_ref))
        })
    }

    /// 送る文を受け取った（順番待ちに入れた）ので、欄と残した下書きを空にする。
    pub fn clear(self) {
        let sent = self.text.try_get_untracked().unwrap_or_default();
        let maybe_sent = self.maybe_sent.try_get_untracked().unwrap_or_default();
        self.carried
            .try_update_value(|carried| carried.sent_from_field(&sent, maybe_sent));
        self.text.try_set(String::new());
        self.cut.try_set(false);
        self.maybe_sent.try_set(false);
        if let Some(saved) = self.saved() {
            browser::forget_draft(&saved);
        }
    }

    /// 送れなかった文を欄へ戻す。書きかけの文があれば、その前に置く。戻した文は下書きとして残る。
    pub fn put_back(self, back: &Unsent) {
        let carried = self
            .carried
            .try_with_value(|carried| carried.found_in(&back.text))
            .unwrap_or_default();
        if back.maybe_sent || carried {
            self.maybe_sent.try_set(true);
        }
        self.text.try_update(|t| *t = put_back(t, &back.text));
    }

    /// 画面を移って欄が片付くときに、まだ送っていない文（`outbox` に残った文）を、書きかけの文の前に
    /// 置いて下書きとして残す（[`crate::composer::kept_on_leave`]）。戻ってきたら欄に戻る。`in_flight`
    /// なら先頭の文は送っている途中で、初めて送る文なら残さない（送り直している文は残す）。欄が片付く処理
    /// （`on_cleanup`）から呼ぶ。
    pub fn keep_unsent(self, outbox: RwSignal<Outbox>, in_flight: bool) {
        let Some(saved) = self.saved() else {
            return;
        };
        let now = self.text.try_get_untracked().unwrap_or_default();
        let maybe_sent = self.maybe_sent.try_get_untracked().unwrap_or_default();
        let Some(kept) = outbox
            .try_with_untracked(|o| {
                self.carried
                    .try_with_value(|c| kept_on_leave(&now, maybe_sent, c, o, in_flight))
                    .flatten()
            })
            .flatten()
        else {
            return;
        };
        browser::save_draft(saved, kept.text, kept.maybe_sent);
        browser::flush_drafts();
    }

    /// 欄の文。自前の `textarea` で書く欄（スレッドの返信の欄）が、下書きの保存だけを使うときに読み書きする。
    pub fn field(self) -> RwSignal<String> {
        self.text
    }

    /// 文か上げ済みの写真があり、写真を上げている途中でなく、止められていないか（追う）。
    pub fn ready(self, blocked: bool) -> bool {
        let has_images = self.staged.has_ready();
        let uploading = self.staged.uploading();
        self.text
            .with(|t| can_send(t, has_images, uploading, blocked))
    }

    fn key(self) -> Option<String> {
        self.key.get_value()
    }

    /// 下書きの保存先の名前。欄が片付いていたら `None`。
    fn saved(self) -> Option<String> {
        self.key
            .try_get_value()
            .flatten()
            .map(|key| draft_store::storage_key(&key))
    }
}

/// 会話の発言から、その会話の入力欄へ文を入れる口。
///
/// 会話の画面（発言の一覧と入力欄の両方を持つ所）が [`ComposerSlot::provide`] で渡し、中の入力欄
/// （[`Composer`]）が開いている間だけ自分をつなぐ。発言の「引用して返す」などは、これで欄へ入れる。
/// 入力欄の無い会話（観測しているだけのセッションなど）では、つながる欄が無いので何もしない。
/// 1つの口に欄がいくつかつながったら（作り直す間に新旧が重なったときなど）、最後につないだ欄へ
/// 入れ、欄が片付くときは自分だけを外す。
#[derive(Clone, Copy)]
pub struct ComposerSlot {
    open: RwSignal<Vec<Attached>>,
}

/// 口につないだ欄。
#[derive(Clone, Copy)]
struct Attached {
    draft: Draft,
    /// 書くことも送ることもできない（[`Composer`] の `disabled`）。
    disabled: Signal<bool>,
    /// 書けるが、まだ送れない（送っている途中など。[`Composer`] の `blocked` と `sending`）。
    blocked: Signal<bool>,
}

impl ComposerSlot {
    /// 口を作って、この部品の下へ渡す。
    pub fn provide() -> Self {
        let slot = Self {
            open: RwSignal::new(Vec::new()),
        };
        provide_context(slot);
        slot
    }

    /// いま入れる先の欄（最後につないだ欄。追う）。
    fn top(self) -> Option<Attached> {
        self.open.try_with(|open| open.last().copied()).flatten()
    }

    /// 書ける欄がつながっているか（追う）。送っている途中でも、書けるなら `true`。
    pub fn attached(self) -> bool {
        self.top()
            .is_some_and(|top| top.disabled.try_get() == Some(false))
    }

    /// つながっている欄が、送っている途中などで、まだ送れないか（追う）。
    pub fn blocked(self) -> bool {
        self.top()
            .is_some_and(|top| top.blocked.try_get() != Some(false))
    }

    /// つながっている欄に焦点があるか（追わない）。
    pub fn focused(self) -> bool {
        untrack(|| self.top()).is_some_and(|top| top.draft.focused())
    }

    /// つながっている欄へ文を入れる（[`Draft::insert`]）。書ける欄が無いか、送っている途中など
    /// （`blocked`）なら入れずに `false`。
    pub fn insert(self, piece: &str, at: InsertAt, shape: InsertShape) -> bool {
        let Some(top) = untrack(|| self.top()) else {
            return false;
        };
        if top.disabled.try_get_untracked() != Some(false)
            || top.blocked.try_get_untracked() != Some(false)
        {
            return false;
        }
        top.draft.insert(piece, at, shape)
    }

    /// 欄をつなぐ。欄が片付くときに、自分だけを外す（ほかにつながっている欄は残す）。
    fn attach(self, draft: Draft, disabled: Signal<bool>, blocked: Signal<bool>) {
        self.open.try_update(|open| {
            open.push(Attached {
                draft,
                disabled,
                blocked,
            });
        });
        on_cleanup(move || {
            self.open
                .try_update(|open| open.retain(|other| other.draft.text != draft.text));
        });
    }
}

/// 打つ途中の欄に候補を出すもの（技能の一覧。[`crate::view::skill_menu`]）。欄は打った文、キー、焦点を
/// 渡し、候補の一覧を欄の上に置く。書けない間とプレビューの間は、キーを渡さず一覧も出さない。
#[derive(Clone)]
pub struct Completion {
    /// 打って欄の文が変わった（前の文と後の文）。
    pub typed: Callback<(String, String)>,
    /// 欄で押されたキー。候補が受け取ったら `true` を返し、欄は何もしない。
    pub key: Callback<web_sys::KeyboardEvent, bool>,
    /// 欄の焦点が入った・外れた。
    pub focus: Callback<bool>,
    /// 欄が操っている一覧の `id`（`aria-controls`）。一覧がなければ `None`。
    pub controls: Signal<Option<String>>,
    /// 選んでいる項目の `id`（`aria-activedescendant`）。
    pub active: Signal<Option<String>>,
    /// 欄の上に置く一覧。
    pub above: ViewFn,
}

/// 指で触る端末か（`(pointer: coarse)`。幅では決めない。350-touch.css と同じ見方）。
pub fn is_touch() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let Ok(match_media) = js_sys::Reflect::get(&window, &"matchMedia".into()) else {
        return false;
    };
    let Ok(match_media) = match_media.dyn_into::<js_sys::Function>() else {
        return false;
    };
    match_media
        .call1(&window, &"(pointer: coarse)".into())
        .and_then(|list| js_sys::Reflect::get(&list, &"matches".into()))
        .is_ok_and(|matches| matches.as_bool() == Some(true))
}

/// 先に届いているかもしれない文が入っている間、欄の下に出す注意（#1639）。[`Composer`] を使わない欄は自分で置く。
pub fn maybe_sent_note(draft: Draft) -> impl IntoView {
    move || {
        draft.maybe_sent.get().then(|| {
            view! { <p class="notice notice-amber" role="status" data-ui="maybe-sent">{MAYBE_SENT_NOTE}</p> }
        })
    }
}

/// 入力欄と丸い送るボタン、写真を添えるボタン。`children` は写真のボタンの横に並べる道具。
#[component]
pub fn Composer(
    draft: Draft,
    /// 送る。押せるとき（文か写真があり、止められていないとき）だけ呼ぶ。
    on_send: Callback<()>,
    /// 入力欄の読み上げ名。
    label: &'static str,
    placeholder: &'static str,
    /// 何も書いていないときの行数。書くとここから伸びる。
    #[prop(default = 2)]
    rows: u32,
    /// 書くことも送ることもできない（終わったセッションなど）。
    #[prop(into, default = Signal::stored(false))]
    disabled: Signal<bool>,
    /// 書けるが、まだ送れない（送り先が分からないなど）。送っている途中は `sending` で渡す。
    #[prop(into, default = Signal::stored(false))]
    blocked: Signal<bool>,
    /// 送っている途中（送れたら、送った文を欄から外す）。`blocked` と同じく送れなくし、加えて
    /// 「挿入」メニューも止める（送り終えるまでに欄の文を組み替えると、送った文を外せなくなる）。
    #[prop(into, default = Signal::stored(false))]
    sending: Signal<bool>,
    /// 送るボタンの読み上げ名と見出し。
    #[prop(into, default = Signal::stored("送る"))]
    send_label: Signal<&'static str>,
    /// あれば、true のあいだ入力欄の代わりに Markdown の見た目を出す。
    #[prop(optional)]
    preview: Option<RwSignal<bool>>,
    /// あれば、打つ途中の欄に候補を出す。
    #[prop(optional_no_strip)]
    completion: Option<Completion>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let staged = draft.staged;
    let input = draft.input;
    draft.preview.set_value(preview);
    // 送れないのは、止められているときと送っている途中。
    let blocked = Signal::derive(move || blocked.get() || sending.get());
    // 会話の画面が口を渡していれば、発言の側から（引用など）この欄へ入れられるようにする。
    if let Some(slot) = use_context::<ComposerSlot>() {
        slot.attach(draft, disabled, blocked);
    }
    // 会話を欄の中でスクロールしているとき（dot の欄）の、その欄。
    let pane = use_context::<PaneScroll>();

    // 送れるか（追う）。送るボタンとキーの両方がここだけで決める。
    let sendable = move || draft.ready(disabled.get() || blocked.get());
    let send = move || {
        if untrack(sendable) {
            on_send.run(());
        }
    };

    // 書いた量に合わせて欄を伸ばす。上限は CSS の max-height で決め、超えたら中をスクロールさせる。
    // 描画の前（request_animation_frame）や大きさが変わったときにも呼ぶので、画面を移って欄が
    // 片付いたあとでも読み書きで落ちないよう、信号はすべて try_ で触る。
    let measured = StoredValue::new(None::<Measured>);
    let fit = move || {
        let Some(area) = draft.area() else {
            return;
        };
        fit_area(&area, pane, measured);
    };
    let previewing = move || preview.is_some_and(|p| p.try_get() == Some(true));
    // 送って空にしたとき、引用や戻した文が入ったとき、プレビューから戻ったときにも測り直す。
    // 文が欄に入るのを待ってから測る（打ったときは入力の場で測ってあるので、ここでは測り直さない）。
    // プレビューの間は欄を隠している（幅が無いので測らない）。
    effect(move |_| {
        draft.text.track();
        input.track();
        previewing();
        request_animation_frame(fit);
    });

    // 欄の大きさが変わったとき。幅が変わって折り返しが変わったとき（画面や欄の幅を変えた、畳んだ欄を
    // 開いた）に測り直し、欄が伸び縮みしたときは、会話の一番下を見ていればそのまま一番下に置く。
    let last_height = StoredValue::new(None::<i32>);
    let on_resize = Closure::<dyn FnMut()>::new(move || {
        let Some(area) = draft.area() else {
            return;
        };
        let height = area.offset_height();
        let previous = last_height.try_get_value().flatten();
        last_height.try_set_value(Some(height));
        if let Some(pane) = pane
            && previous.is_some_and(|previous| previous != height)
        {
            pane.keep_bottom();
        }
        // 大きさを知らせる場の中で欄の高さを変えると、ブラウザが知らせを次へ回して警告を出すので、
        // 測り直しは次の描画の前にする。
        request_animation_frame(fit);
    });
    let observer = ResizeObserver::new(on_resize.as_ref().unchecked_ref()).ok();
    // 欄が片付くときに見張りをやめてから、呼び出し先を捨てる。
    let watch = StoredValue::new_local(observer.map(|observer| (observer, on_resize)));
    effect(move |_| {
        let Some(area) = input.get() else {
            return;
        };
        // 作り直した欄はまだ伸ばしていないので、文と幅が前と同じでも測り直す（欄はプレビューの間も
        // 隠して残すので、ふつうは最初の1度だけ）。
        measured.set_value(None);
        watch.with_value(|watch| {
            if let Some((observer, _)) = watch {
                // 前の欄があれば、その見張りはやめる。
                observer.disconnect();
                observer.observe(&area);
            }
        });
    });
    on_cleanup(move || {
        watch.try_update_value(|watch| {
            if let Some((observer, _)) = watch.take() {
                observer.disconnect();
            }
        });
    });

    // 送るボタンを押しても、入力欄から焦点を移さない（スマホでキーボードを閉じない）。
    // 焦点が移ってしまうブラウザでは、送ったあとで入力欄へ戻す。
    let refocus = StoredValue::new(false);
    let on_press = move |ev: leptos::ev::PointerEvent| {
        ev.prevent_default();
        refocus.try_set_value(draft.focused());
    };
    let on_click = move |_| {
        send();
        if refocus.try_update_value(std::mem::take) == Some(true)
            && let Some(area) = draft.area()
        {
            let _ = area.focus();
        }
    };

    // 候補を出せるのは、書けて、プレビューでないときだけ。
    let completing = move || !disabled.get() && !previewing();
    let completion = StoredValue::new(completion);
    let (controls, active, above) = completion.with_value(|c| {
        c.as_ref().map_or_else(Default::default, |c| {
            (Some(c.controls), Some(c.active), Some(c.above.clone()))
        })
    });
    let controls = move || controls.and_then(|c| c.get());
    let active = move || active.and_then(|a| a.get());

    let field = move || {
        view! {
            <textarea
                node_ref=input
                class="draft-text composer-input"
                rows=rows.to_string()
                // CSS で伸ばすときの、何も書いていないときの行数。
                style=format!("--composer-rows: {rows}")
                aria-label=label
                aria-autocomplete=move || controls().map(|_| "list")
                aria-controls=controls
                aria-activedescendant=active
                on:focus=move |_| {
                    if let Some(c) = completion.get_value() {
                        c.focus.run(true);
                    }
                }
                on:blur=move |_| {
                    if let Some(c) = completion.try_get_value().flatten() {
                        c.focus.try_run(false);
                    }
                }
                placeholder=crate::composer::placeholder_for(placeholder, is_touch())
                // プレビューの間も欄は残し、隠すだけにする（引用を入れるとき、押した操作の中で
                // 焦点を移せるように）。
                hidden=previewing
                // 書けないとき（終わったセッション）でも、戻した下書きは選んで写せるよう、文があれば
                // 読むだけにする。
                disabled=move || disabled.get() && draft.text.with(|t| t.is_empty())
                readonly=move || disabled.get()
                prop:value=move || draft.text.get()
                on:input=change_fn(move |ev| {
                    let before = draft.text.get_untracked();
                    let after = event_target_value(&ev);
                    draft.text.set(after.clone());
                    if let Some(c) = completion.get_value() {
                        c.typed.run((before, after));
                    }
                    fit();
                })
                on:paste=move |ev| {
                    if !disabled.get_untracked() {
                        on_paste(staged, ev);
                    }
                }
                on:dragover=on_dragover
                on:drop=move |ev| {
                    if disabled.get_untracked() {
                        // 読むだけの欄に置いた写真を、ブラウザが開いてしまわないように。
                        ev.prevent_default();
                    } else {
                        on_drop(staged, ev);
                    }
                }
                on:keydown=move |ev| {
                    if untrack(completing)
                        && completion.get_value().is_some_and(|c| c.key.run(ev.clone()))
                    {
                        return;
                    }
                    let key = ev.key();
                    let stroke = Keystroke {
                        key: &key,
                        ctrl: ev.ctrl_key(),
                        meta: ev.meta_key(),
                        composing: ev.is_composing(),
                        key_code: ev.key_code(),
                    };
                    if is_send_key(&stroke) {
                        ev.prevent_default();
                        send();
                    }
                }
            ></textarea>
        }
    };

    view! {
        <div class="composer-field" data-draft-key=draft.key()>
            <Show when=move || draft.cut.get()>
                <p class="notice notice-amber" role="status">
                    "長すぎたので、下書きは先頭の部分だけを残しています。"
                </p>
            </Show>
            {above.map(|above| view! {
                <div class="skill-menu-slot" hidden=move || !completing()>{above.run()}</div>
            })}
            <div class="composer-row">
                {field()}
                {move || previewing().then(|| view! {
                    <div class="card composer-preview">{markdown_view(&draft.text.get())}</div>
                })}
                <button
                    type="button"
                    class="send-button"
                    title=move || format!("{}（Ctrl+Enter）", send_label.get())
                    aria-label=move || send_label.get()
                    aria-keyshortcuts=SEND_SHORTCUTS
                    disabled=move || !sendable()
                    on:pointerdown=on_press
                    on:click=click_fn(on_click)
                >
                    {send_icon()}
                </button>
            </div>
            {maybe_sent_note(draft)}
            <div class="composer-tools">
                <InsertMenu
                    draft=draft
                    disabled=disabled
                    off=Signal::derive(move || disabled.get() || sending.get() || previewing())
                />
                <AttachBar
                    staged=staged
                    disabled=disabled
                    on_annotated=Callback::new(move |(old, new): (Option<String>, Option<String>)| {
                        draft.put_annotation(old.as_deref(), new.as_deref());
                    })
                />
                {children.map(|children| children())}
            </div>
        </div>
    }
}

/// 欄を内容に合わせた高さにする。CSS で伸ばせるブラウザでは何もしない。
///
/// 中身の高さは、欄を一度縮めて（`height: auto`、`rows` の行数の高さ）測る。縮めた間はページや
/// 会話の欄が短くなり、ブラウザがそのスクロールの位置を詰めてしまう（一番下を追いかけていたのに、
/// 上へ戻ったと見なされる）ので、測る前の位置を覚えておき、高さを書いたあとで戻す。
fn fit_area(
    area: &HtmlTextAreaElement,
    pane: Option<PaneScroll>,
    measured: StoredValue<Option<Measured>>,
) {
    let style = web_sys::HtmlElement::style(area);
    let computed = window().get_computed_style(area).ok().flatten();
    let property = |name: &str| {
        computed
            .as_ref()
            .and_then(|computed| computed.get_property_value(name).ok())
            .unwrap_or_default()
    };
    if sized_by_css(&property("field-sizing")) {
        return;
    }
    // 畳んだ欄の中（狭い画面の bot の欄など）では測れない。開いて幅が付いたら測り直す。
    let width = area.offset_width();
    if width == 0 {
        let _ = style.remove_property("height");
        measured.try_set_value(None);
        return;
    }
    let now = Measured {
        text: area.value(),
        width,
        max: parse_px(&property("max-height")),
    };
    // 同じ文・幅・上限で測ってあれば測り直さない（打つたびに、入力の場と描画の前で2度測らない）。
    // 欄が片付いていたら（`None`）何もしない。
    if measured.try_with_value(|last| now.changed_from(last.as_ref())) != Some(true) {
        return;
    }

    let page = document().scrolling_element();
    let page_top = page.as_ref().map(web_sys::Element::scroll_top);
    let pane_node = pane.and_then(|pane| pane.node.try_get_untracked().flatten());
    let pane_top = pane_node.as_ref().map(|node| node.scroll_top());
    let own_top = area.scroll_top();

    // 欄の中のスクロールバーで幅が狭まり、折り返しが増えて測り違えないよう、隠してから測る。
    let _ = style.set_property("overflow-y", "hidden");
    let _ = style.set_property("height", "auto");
    let content = f64::from(area.scroll_height());
    let frame = f64::from(area.offset_height() - area.client_height());
    let fit = fit_height(content, frame, now.max);
    let _ = style.set_property("height", &format!("{}px", fit.height));
    let _ = style.set_property("overflow-y", fit.overflow());

    area.set_scroll_top(own_top);
    if let (Some(page), Some(top)) = (page, page_top) {
        page.set_scroll_top(top);
    }
    if let (Some(node), Some(top)) = (pane_node, pane_top) {
        node.set_scroll_top(top);
    }
    measured.try_set_value(Some(now));
}
