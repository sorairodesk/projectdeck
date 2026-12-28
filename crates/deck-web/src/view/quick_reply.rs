//! 定型文（短い返事。#72）の画面側。決め事は [`crate::quick_reply`]。
//!
//! 並べる定型文はアプリが持つ（画面の Owner に属さない）。入力欄の「挿入」メニュー
//! （[`crate::view::insert_menu`]）が [`items`] で読んで札に並べ、「定型文」の画面
//! （[`QuickRepliesPage`]）が1行に1つずつ書いた欄から書き換える。
//!
//! 保存先は端末の中（localStorage）だけで、ほかのタブと分け合う。書き換えは欄の文で丸ごと置き換える
//! ので、書くときに保存先を読み直して混ぜることはしない（後から保存した方が残る）。ほかのタブが書いたら
//! `storage` の出来事で読み直す。欄を書き換えている途中なら、書きかけは消さずに「ほかのタブで変わり
//! ました」と知らせ、「読み直す」で当て直す。書けなかった（容量切れ）ときは、並べる定型文は前のままに
//! し、欄の文も書き換えた印も残して、もう一度保存できるようにする。下書きは消さない
//! （[`browser::store_quick_replies`] の決まり）。保存先に新しい版の deck-web が書いたものがあれば、
//! 画面は読むだけにする（上書きしない）。

use std::cell::Cell;

use leptos::prelude::*;

use crate::browser;
use crate::quick_reply::{self, MAX_CHARS, MAX_ITEMS, QuickReplies};
use crate::route;
use crate::view::parts::{Notice, NoticeKind, PageHead, PageTitle};
use crate::view::small::{change_fn, click_fn, effect, memo};

thread_local! {
    /// 並べる定型文。アプリが開いている間ずっと持つ。保存先が使えなければ既定の定型文。
    static REPLIES: ArcRwSignal<QuickReplies> =
        ArcRwSignal::new(browser::stored_quick_replies().unwrap_or_default());
    /// ほかのタブの書き換えを見張り始めたか。
    static WATCHED: Cell<bool> = const { Cell::new(false) };
}

/// 並べる定型文の信号。初めて使うときに、ほかのタブの書き換えの見張りを付ける。
fn replies() -> ArcRwSignal<QuickReplies> {
    if !WATCHED.replace(true) {
        browser::watch_storage(quick_reply::STORAGE_KEY, reload);
    }
    REPLIES.with(Clone::clone)
}

/// ほかのタブが書いた定型文を読み直す。保存先が読めなければ、画面の中の値をそのまま使う。
fn reload() {
    let Some(stored) = browser::stored_quick_replies() else {
        return;
    };
    REPLIES.with(|all| replace(all, stored));
}

/// 画面の中の値を `next` にする（違うときだけ描き直す）。
fn replace(all: &ArcRwSignal<QuickReplies>, next: QuickReplies) {
    all.try_maybe_update(|now| {
        let changed = *now != next;
        if changed {
            *now = next;
        }
        (changed, ())
    });
}

/// 並べる定型文（追う）。
pub fn items() -> Vec<String> {
    replies()
        .try_with(|replies| replies.items().to_vec())
        .unwrap_or_default()
}

/// 定型文を置き換えて保存する。書けたら画面の中の値も置き換えて `true`。書けなければ画面の中の値は
/// そのままにして `false`（保存していないものを、保存したように見せない）。
fn save(next: QuickReplies) -> bool {
    if !browser::store_quick_replies(&next) {
        return false;
    }
    replace(&replies(), next);
    true
}

/// 保存したあとの知らせ。
#[derive(Clone, PartialEq, Eq)]
enum Saved {
    /// 保存した。外した行があれば、その知らせ。
    Done(Option<String>),
    /// 既定の定型文に戻した。
    Reset,
    /// この端末に書けなかった（並べる定型文は前のまま。欄の文は残す）。
    Failed,
}

/// 「定型文」の画面。1行に1つずつ書く欄と、保存・既定に戻すボタン。
#[component]
pub fn QuickRepliesPage() -> impl IntoView {
    let all = replies();
    let current = Signal::derive(move || all.try_get().unwrap_or_default());
    let text = RwSignal::new(current.get_untracked().text());
    // 欄を書き換えたか。書き換えていなければ、ほかのタブで保存したものを欄にも当てる。
    let edited = RwSignal::new(false);
    // 書き換えている途中に、ほかのタブで定型文が変わった（書きかけは残して知らせる）。
    let elsewhere = RwSignal::new(false);
    let saved = RwSignal::new(None::<Saved>);
    // 書いている文を分けた結果（保存する前に、外す行を知らせる）。
    let parsed = memo(move |_| text.with(|text| quick_reply::parse(text)));
    effect(move |_| {
        let Some(now) = current.try_get() else {
            return;
        };
        if edited.try_get_untracked().unwrap_or(true) {
            let same = parsed
                .try_with_untracked(|parsed| parsed.items == now.items())
                .unwrap_or(false);
            elsewhere.try_set(!same);
        } else {
            text.try_set(now.text());
            elsewhere.try_set(false);
        }
    });
    // 保存先に新しい版の deck-web が書いたものがある（読むだけにする）。
    let newer = memo(move |_| current.with(QuickReplies::is_newer));
    // 並べているものと同じか。保存が無いときは、既定の定型文と同じなら変わっていない。
    let unchanged = memo(move |_| {
        let now = current.get();
        parsed.with(|p| p.items == now.items())
    });

    let on_save = move |_| {
        if newer.try_get_untracked().unwrap_or(true) {
            return;
        }
        let Some(parsed) = parsed.try_get_untracked() else {
            return;
        };
        let note = parsed.dropped.note(true);
        let next = QuickReplies::saved(parsed.items);
        let shown = next.text();
        if save(next) {
            text.try_set(shown);
            edited.try_set(false);
            elsewhere.try_set(false);
            saved.try_set(Some(Saved::Done(note)));
        } else {
            // 欄の文も書き換えた印も残し、もう一度保存できるようにする。
            edited.try_set(true);
            saved.try_set(Some(Saved::Failed));
        }
    };
    let on_reset = move |_| {
        if newer.try_get_untracked().unwrap_or(true) {
            return;
        }
        let next = QuickReplies::default();
        let shown = next.text();
        if save(next) {
            text.try_set(shown);
            edited.try_set(false);
            elsewhere.try_set(false);
            saved.try_set(Some(Saved::Reset));
        } else {
            saved.try_set(Some(Saved::Failed));
        }
    };
    // ほかのタブで変わったものを、欄に当て直す（書きかけは捨てる）。
    let on_reload = move |_| {
        let Some(now) = current.try_get_untracked() else {
            return;
        };
        text.try_set(now.text());
        edited.try_set(false);
        elsewhere.try_set(false);
        saved.try_set(None);
    };
    // 戻る。このタブに戻る先があれば履歴を戻り、無ければ（この画面を直に開いた）Deck へ。
    // 新しいタブで開くための押し方（修飾キー、中ボタン）は、そのままリンクとして開かせる。
    let on_back = move |ev: leptos::ev::MouseEvent| {
        let plain =
            ev.button() == 0 && !(ev.meta_key() || ev.ctrl_key() || ev.shift_key() || ev.alt_key());
        if plain && browser::go_back() {
            ev.prevent_default();
        }
    };

    view! {
        <PageHead>
            <a class="button" href=route::HOME_HREF on:click=click_fn(on_back)>"← 戻る"</a>
            <PageTitle>"定型文"</PageTitle>
        </PageHead>
        <section class="card quick-replies" aria-labelledby="quick-replies-title">
            <h2 id="quick-replies-title" class="board-title">"入力欄の「挿入」に並べる短い返事"</h2>
            <p class="hint">
                {format!(
                    "1行に1つずつ書きます（{MAX_ITEMS}件まで、1つ{MAX_CHARS}字まで）。押すと入力欄のカーソルの所に入り（選んだ文があれば置き換え）、送るのはいつもの送るボタンです。"
                )}
            </p>
            <p class="hint">
                "この端末（このブラウザ）にだけ保存します。iPhone と Mac では分かれるので、それぞれで書いてください。"
            </p>
            <p class="hint">
                "長い決まった指示（テストを回して結果だけ返す、など）は、エージェント（Claude Code など）の側のスラッシュコマンドに置くと、PC からも同じものを使えます。"
            </p>
            {move || newer.get().then(|| view! {
                <Notice kind=NoticeKind::Warn>
                    "この端末には、新しい版の deck-web が保存した定型文があります。上書きしないよう、この画面では保存できません（新しい版の画面で書き換えてください）。「挿入」には既定の定型文を並べています。"
                </Notice>
            })}
            {move || elsewhere.get().then(|| view! {
                <Notice kind=NoticeKind::Warn>
                    "ほかのタブで変わりました。読み直すと、この欄の書きかけは消えます。"
                    " "
                    <button type="button" on:click=click_fn(on_reload)>"読み直す"</button>
                </Notice>
            })}
            <textarea
                class="draft-text quick-replies-text"
                aria-label="定型文（1行に1つ）"
                aria-describedby="quick-replies-note"
                rows=(MAX_ITEMS + 1).to_string()
                placeholder="了解\n続けて\n違う、止まって聞いて"
                readonly=move || newer.get()
                prop:value=move || text.get()
                on:input=change_fn(move |ev| {
                    text.try_set(event_target_value(&ev));
                    edited.try_set(true);
                    saved.try_set(None);
                })
            ></textarea>
            <p id="quick-replies-note" class="hint" aria-live="polite">
                {move || {
                    let parsed = parsed.get();
                    let count = if parsed.items.is_empty() {
                        "並べる定型文はありません（「挿入」にはコードと引用だけが出ます）。".to_owned()
                    } else {
                        format!("{} 件を並べます。", parsed.items.len())
                    };
                    match parsed.dropped.note(false) {
                        Some(note) => format!("{count}{note}"),
                        None => count,
                    }
                }}
            </p>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || unchanged.get() || newer.get()
                    on:click=click_fn(on_save)
                >
                    "保存"
                </button>
                <button
                    type="button"
                    disabled=move || !current.get().is_saved() || newer.get()
                    title="保存した定型文を消して、既定の定型文に戻す"
                    on:click=click_fn(on_reset)
                >
                    "既定の定型文に戻す"
                </button>
            </div>
            {move || saved.get().map(|saved| match saved {
                Saved::Done(None) => view! {
                    <Notice kind=NoticeKind::Info>"保存しました。"</Notice>
                }
                .into_any(),
                Saved::Done(Some(note)) => view! {
                    <Notice kind=NoticeKind::Warn>{format!("保存しました。{note}")}</Notice>
                }
                .into_any(),
                Saved::Reset => view! {
                    <Notice kind=NoticeKind::Info>"既定の定型文に戻しました。"</Notice>
                }
                .into_any(),
                Saved::Failed => view! {
                    <Notice kind=NoticeKind::Error>
                        "この端末に保存できませんでした（保存先がいっぱいか、使えません）。並べる定型文は前のままです。欄の文は残しているので、もう一度保存できます。"
                    </Notice>
                }
                .into_any(),
            })}
        </section>
    }
}
