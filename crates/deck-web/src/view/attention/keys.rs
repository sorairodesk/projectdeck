//! 判断待ちをキーボードで回す（#383）ときの、画面とのつなぎ。どのキーで何をするかは
//! [`crate::attention_keys`]。判断待ちの画面と、右の欄の判断待ちが使う。

use deck_api::{AttentionId, AttentionItem};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, HtmlElement, HtmlTextAreaElement, KeyboardEvent};

use crate::attention_keys::{self, Act, KEYS, Place, Stroke};
use crate::view::time::now;

/// キーを自分で使う要素。
const FIELDS: &str = "input, textarea, select, video, audio, iframe, [contenteditable]";
/// `Enter` を自分で使う要素。
const CONTROLS: &str = r#"button, a, summary, [role="button"]"#;
/// 開いている間、後ろの判断待ちのキーを止めるもの（コマンドパレット、その他の欄など）。
const DIALOG: &str = r#"[role="dialog"]"#;
/// 画面を移っても残る、行き先の並び（左の欄と、狭い画面の下のタブ）。ここから判断待ちの画面へ来ると、
/// 焦点は押したリンクに残る。
pub(super) const NAV: &str = ".deck-nav, .tab-bar";
/// 拒否の理由の欄（[`crate::view::answer`] の権限の確認）。
const DENY_REASON: &str = r#"textarea[aria-label="拒否する理由"]"#;
/// 「拒否」のボタン。
const DENY: &str = r#"[data-ui="answer-deny"]"#;
/// `R` で理由の欄へ移った印。欄を次に Tab で出るときに使う。
const BY_KEY: &str = "data-by-key";

/// キーが押されたときの画面の様子。
pub(in crate::view) struct Keys<'a> {
    /// 判断待ちの一覧と答える欄を含む要素。
    pub root: &'a Element,
    /// 一覧の並び。
    pub ids: &'a [AttentionId],
    /// 今開いている（最後に開いていた）判断待ち。
    pub open: Option<&'a AttentionId>,
    /// 今開いている判断待ちの中身。答えて消えていれば `None`。
    pub item: Option<&'a AttentionItem>,
    /// 開いていた1件が一覧にあった、最後の位置。
    pub last: usize,
    /// 答える欄のある要素。
    pub answer: Option<Element>,
    /// 元の会話の行き先。
    pub conversation: Option<String>,
}

/// 画面が自分でする動き。ほかの動き（答える、理由の欄へ移る、会話を開く）は [`press`] が済ませる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::view) enum Move {
    /// この判断待ちを開く。
    Open(AttentionId),
    /// 一覧へ戻る。
    List,
}

/// 押されたキーを当てる。画面がすることがあれば返す。使ったキーは、ブラウザの元の動きを止める。
pub(in crate::view) fn press(event: &KeyboardEvent, keys: Keys) -> Option<Move> {
    if event.default_prevented() || dialog_is_open() {
        return None;
    }
    if tab_to_deny(event) {
        event.prevent_default();
        return None;
    }
    let (place, focused) = place_of(event, keys.root, keys.open);
    let act = attention_keys::act(Stroke {
        key: &event.key(),
        modified: event.ctrl_key() || event.alt_key() || event.meta_key() || event.shift_key(),
        composing: event.is_composing(),
        repeat: event.repeat(),
        place,
    })?;
    match act {
        Act::Next | Act::Prev => {
            // 端で止まったときも、一覧の代わりにページが動かないようにする。
            event.prevent_default();
            // 書きかけの答えは、別の判断待ちへ移ると消える。
            if keys.answer.as_ref().is_some_and(has_draft) {
                return None;
            }
            attention_keys::step(
                keys.ids,
                keys.open,
                focused.as_ref(),
                keys.last,
                act == Act::Next,
            )
            .cloned()
            .map(Move::Open)
        }
        Act::Recommend => {
            if !attention_keys::can_recommend(keys.item?, now()) {
                return None;
            }
            // 画面で「推奨」の付いたボタンを押すのと同じにする（押せない間は何も起きず、取り消せる数秒も付く）。
            let answer = keys.answer?;
            let choice = first(&answer, ".answer .choice-recommended")?;
            event.prevent_default();
            choice.click();
            // 数秒のうちに取り消せるよう、「取り消す」へ焦点を移す。
            let (root, id) = (keys.root.clone(), keys.open.cloned());
            request_animation_frame(move || {
                if let Some(undo) = first(&answer, ".answer .answer-hold button") {
                    let _ = undo.focus();
                    back_to_row_after(undo, root, id);
                }
            });
            None
        }
        Act::DenyReason => {
            let field = first(&keys.answer?, DENY_REASON)?;
            // 押した文字が欄に入らないようにする。
            event.prevent_default();
            let _ = field.set_attribute(BY_KEY, "");
            let _ = field.focus();
            None
        }
        Act::Conversation => {
            // つながる会話がなくても、開いている行のボタンの元の動き（右の欄では閉じる）は起こさない。
            event.prevent_default();
            let _ = window().location().set_hash(&keys.conversation?);
            None
        }
        Act::List => {
            event.prevent_default();
            // もう行にいて、戻る先の開いている行がなければ動かさない（続きの位置を失わない）。
            let open_row = keys.open.is_some_and(|open| keys.ids.contains(open));
            (open_row || place != Place::OtherRow || focused.is_none()).then_some(Move::List)
        }
    }
}

/// `R` で入った理由の欄から Tab で出るときに、「拒否」へ移す。欄の次に並ぶのは「許可」なので、理由を書いて
/// Tab・Enter と続けて押したときに、誤って許可してしまわないようにする（#383）。移したら `true`。
fn tab_to_deny(event: &KeyboardEvent) -> bool {
    if event.key() != "Tab"
        || event.is_composing()
        || event.shift_key()
        || event.ctrl_key()
        || event.alt_key()
        || event.meta_key()
    {
        return false;
    }
    let Some(field) = event
        .target()
        .and_then(|target| target.dyn_into::<Element>().ok())
        .filter(|target| target.has_attribute(BY_KEY))
    else {
        return false;
    };
    let _ = field.remove_attribute(BY_KEY);
    field
        .closest(".answer")
        .ok()
        .flatten()
        .and_then(|answer| first(&answer, DENY))
        .is_some_and(|deny| deny.focus().is_ok())
}

/// 答える欄に、書きかけの文があるか。
pub(in crate::view) fn has_draft(answer: &Element) -> bool {
    let Ok(fields) = answer.query_selector_all(".answer textarea") else {
        return false;
    };
    (0..fields.length())
        .filter_map(|index| fields.item(index)?.dyn_into::<HtmlTextAreaElement>().ok())
        .any(|field| !field.value().trim().is_empty())
}

/// 「取り消す」（`undo`）を押すと、そのボタンは消えて焦点が落ちる。`id` の行へ戻し、続けてキーで回せるように
/// する。
fn back_to_row_after(undo: HtmlElement, root: Element, id: Option<AttentionId>) {
    let button = undo.clone();
    let clicked = Closure::once_into_js(move || {
        request_animation_frame(move || {
            if !undo.is_connected() {
                focus_row(&root, id.as_ref());
            }
        });
    });
    let _ = button.add_event_listener_with_callback("click", clicked.unchecked_ref());
}

/// 上に重なる欄が出ているか。焦点が欄の外（文書の地）に落ちていても、後ろの判断待ちには答えない。
fn dialog_is_open() -> bool {
    let Ok(dialogs) = document().query_selector_all(DIALOG) else {
        return false;
    };
    (0..dialogs.length())
        .filter_map(|index| dialogs.item(index)?.dyn_into::<Element>().ok())
        .any(|dialog| dialog.get_bounding_client_rect().height() > 0.0)
}

/// 押したときに焦点のあった所と、それが判断待ちの行（か、その行に付いたボタン）なら、その判断待ち。
fn place_of(
    event: &KeyboardEvent,
    root: &Element,
    open: Option<&AttentionId>,
) -> (Place, Option<AttentionId>) {
    let Some(target) = event
        .target()
        .and_then(|target| target.dyn_into::<Element>().ok())
    else {
        return (Place::Blank, None);
    };
    if !root.contains(Some(&target)) {
        let place = if target.closest(NAV).ok().flatten().is_none() {
            Place::Blank
        } else if target.matches(FIELDS).unwrap_or(true) {
            Place::Field
        } else if target
            .matches(r##"a[href^="#/attention"]"##)
            .unwrap_or(false)
        {
            // この画面を開いたリンク。Enter だけはリンクのもの。
            Place::Control
        } else {
            // ほかの行き先に焦点があるときは、移るだけにして、答えない。
            Place::OtherRow
        };
        return (place, None);
    }
    let inside = |selector: &str| {
        target
            .closest(selector)
            .ok()
            .flatten()
            .filter(|found| root.contains(Some(found)))
    };
    if inside(FIELDS).is_some() {
        return (Place::Field, None);
    }
    // 行そのものと、行の下に付いたボタン（権限の確認の欄、「今すぐ戻す」など）。似た判断待ちの組の行も含む。
    let row = inside(".attention-items > li")
        .and_then(|li| li.query_selector(".attention-item").ok().flatten())
        .or_else(|| {
            inside(".merge-row")?
                .query_selector(".merge-member")
                .ok()
                .flatten()
        });
    if let Some(id) = row
        .as_ref()
        .and_then(|row| row.get_attribute("data-ui-key"))
        .map(AttentionId)
    {
        let place = if Some(&id) != open {
            Place::OtherRow
        } else if row.is_some_and(|row| row.contains(Some(&target))) {
            Place::OpenRow
        } else {
            Place::Control
        };
        return (place, Some(id));
    }
    let place = if inside(CONTROLS).is_some() {
        Place::Control
    } else if target.scroll_height() > target.client_height() + 1
        || target.scroll_width() > target.client_width() + 1
    {
        Place::Scroller
    } else {
        Place::Blank
    };
    (place, None)
}

/// `root` の中で `selector` に合う最初の要素。
fn first(root: &Element, selector: &str) -> Option<HtmlElement> {
    root.query_selector(selector).ok()??.dyn_into().ok()
}

/// `root` の中の、`id` の判断待ちの行へ焦点を移す。`id` の行がなければ先頭の行へ。
/// ID を CSS の選び方に埋めないよう、行を集めて比べる。
pub(in crate::view) fn focus_row(root: &Element, id: Option<&AttentionId>) {
    let Ok(rows) = root.query_selector_all(".attention-item") else {
        return;
    };
    let rows = (0..rows.length())
        .filter_map(|index| rows.item(index)?.dyn_into::<HtmlElement>().ok())
        .collect::<Vec<_>>();
    let row = rows
        .iter()
        .find(|row| row.get_attribute("data-ui-key").as_ref() == id.map(|id| &id.0))
        .or(rows.first());
    if let Some(row) = row {
        let _ = row.focus();
    }
}

/// キーの一覧。畳んでおく。指だけの端末では出さない（`palette-keys`）。
#[component]
pub(super) fn KeyHelp() -> impl IntoView {
    view! {
        <details class="weak palette-keys" data-ui="attention-keys">
            <summary>"キーボードの操作"</summary>
            <ul>
                {KEYS
                    .into_iter()
                    .map(|(key, what)| view! { <li><kbd>{key}</kbd>{format!("：{what}")}</li> })
                    .collect_view()}
            </ul>
            <p>"文を書いている間は効きません。右の欄では、判断待ちの行かその中に焦点があるときに使えます。"</p>
        </details>
    }
}
