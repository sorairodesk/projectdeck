//! チャットの右に置く欄。全体の流れ（新しい出来事）と判断待ちを並べ、判断待ちはその場で答えられる。
//!
//! 中身は「全体の流れ」と「判断待ち」のタブと同じ値を使う。判断待ちはスナップショットから、
//! 全体の流れは最初のページを取ってストリームで届いた行を足す。省通信の間は取り直さない。
//! 畳んだことはブラウザに覚える。

use deck_api::{AttentionId, AttentionItem};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::sync::Shared;
use crate::timeline::Timeline;
use crate::view::answer::{AnswerPanel, HeldNotices};
use crate::view::attention::{
    Keys, Move, conversation_href, display, focus_row, has_draft, last_place, press, watch_seen,
};
use crate::view::icons::sidebar_icon;
use crate::view::parts::ColumnHeading;
use crate::view::small::{For, Show, click_fn, effect, memo, spawn_local};
use crate::view::snooze::{self as snoozing, SnoozeControl};
use crate::view::time::now;
use crate::view::timeline_page::TimelineRow;
use crate::{attention_merge, browser, cards, client, route};

/// 欄に出す判断待ちの件数。残りは「判断待ち」のタブで読む。
const RAIL_ASKS: usize = 5;
/// 行に出す識別名の最大文字数。
const RAIL_ASK_CHARS: usize = 120;
/// 欄に出す出来事の件数。
const RAIL_EVENTS: usize = 12;

/// 畳んでいるかを持つ。画面を移っても同じ値を使う。
#[derive(Clone, Copy)]
pub struct RailState {
    pub hidden: RwSignal<bool>,
}

impl RailState {
    pub fn new() -> Self {
        Self {
            hidden: RwSignal::new(browser::stored_side_rail_hidden()),
        }
    }

    fn set_hidden(self, hidden: bool) {
        browser::store_side_rail_hidden(hidden);
        self.hidden.set(hidden);
    }
}

/// チャットの画面と右の欄を横に並べる。
///
/// 欄を畳んでいる間は、右の端に開くための印（記号のボタン1つ）だけを残す。左の欄を畳んだときと
/// 同じ記号（左右を反転）・同じ大きさにし、開け閉めのボタンも同じ位置（欄の頭）に置く（#638）。
/// 文字のボタンにしないのは、畳んだのに欄の名前だけがチャットの右上に残り、何のためのものか
/// 分からなくなるため。
#[component]
pub fn WithSideRail(shared: Shared, state: RailState, children: Children) -> impl IntoView {
    view! {
        <div class="with-rail" class:rail-hidden=move || state.hidden.get()>
            <div class="rail-main">{children()}</div>
            <Show
                when=move || !state.hidden.get()
                fallback=move || view! {
                    <div class="rail-edge" data-ui="side-rail-edge">
                        <RailToggle state=state />
                    </div>
                }
            >
                <aside class="side-rail" aria-label="全体の流れと判断待ち" data-ui="side-rail">
                    <div class="rail-head">
                        <RailToggle state=state />
                    </div>
                    <RailAttention shared=shared />
                    <RailTimeline shared=shared />
                </aside>
            </Show>
        </div>
    }
}

/// 右の欄の開け閉めのボタン。左の欄の「バーを畳む」と同じ記号を左右反転して使う。
#[component]
fn RailToggle(state: RailState) -> impl IntoView {
    let hidden = state.hidden;
    let label = move || {
        if hidden.get() {
            "全体の流れと判断待ちを開く"
        } else {
            "全体の流れと判断待ちを畳む"
        }
    };
    view! {
        <button
            type="button"
            class="icon-button rail-toggle"
            title=label
            aria-label=label
            aria-expanded=move || (!hidden.get()).to_string()
            data-ui=move || if hidden.get() { "side-rail-open" } else { "side-rail-close" }
            on:click=click_fn(move |_| state.set_hidden(!hidden.get_untracked()))
        >
            {sidebar_icon()}
        </button>
    }
}

/// 判断待ち。判断待ちの画面と同じ並びで数件を出し、行を押すと下で答えられる。スヌーズ中のものは出さない。
/// 開いて回答の欄が出たら「見た」と知らせ、この欄に焦点があれば判断待ちの画面と同じキーで答えられる。
#[component]
pub fn RailAttention(shared: Shared) -> impl IntoView {
    let items = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map(|s| {
                snoozing::shown(s)
                    .into_iter()
                    .map(|item| (item.clone(), attention_merge::origin(s, item)))
                    .collect::<Vec<(AttentionItem, String)>>()
            })
        })
    });
    let count = Signal::derive(move || items.with(|items| items.as_ref().map_or(0, Vec::len)));
    let open = RwSignal::new(None::<AttentionId>);
    let shown = move || {
        items.with(|items| {
            items
                .as_ref()
                .map(|items| items.iter().take(RAIL_ASKS).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    let ids = memo(move |_| {
        shown()
            .into_iter()
            .map(|(item, _)| item.id)
            .collect::<Vec<_>>()
    });
    let section = NodeRef::<leptos::html::Section>::new();
    // 開いている1件。欄の外へ押し出されたもの（後から急ぐものが来た）は、開いていないものとして扱う。
    let opened = memo(move |_| open.get().filter(|id| ids.with(|ids| ids.contains(id))));
    // 中身（回答の欄）は開いたときだけ出る。正式パックの提示版を取っている間は、どれもまだない。
    watch_seen(
        opened,
        StoredValue::new(None),
        move || section.try_get_untracked().flatten().map(Into::into),
        ".answer .choices, .answer .preview, .answer textarea",
    );
    let last = last_place(ids, open.read_only());
    // 焦点のある行（その下の回答の欄を含む）と、その位置。答えて消えたら、同じ位置に詰まってきた行（なければ
    // 前の行）へ焦点を移し、続けてキーで回せるようにする。開きはしない。
    let focused = StoredValue::new(None::<(AttentionId, usize)>);
    let on_focus = move |event: web_sys::FocusEvent| {
        let id = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|target| target.closest(".attention-items > li").ok().flatten())
            .and_then(|li| li.query_selector(".attention-item").ok().flatten())
            .and_then(|row| row.get_attribute("data-ui-key"))
            .map(AttentionId);
        focused.set_value(id.and_then(|id| {
            let index = ids.with_untracked(|ids| ids.iter().position(|x| x == &id))?;
            Some((id, index))
        }));
    };
    // 利用者が欄の外へ移ったら忘れる。押したボタンが消えて焦点が落ちただけなら覚えておく。
    let on_blur = move |event: web_sys::FocusEvent| {
        let Some(left) = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        request_animation_frame(move || {
            let inside = section
                .try_get_untracked()
                .flatten()
                .is_some_and(|section| section.contains(document().active_element().as_deref()));
            if left.is_connected() && !inside {
                focused.try_set_value(None);
            }
        });
    };
    effect(move |_| {
        let list = ids.get();
        let Some((_, index)) = focused
            .try_update_value(|focused| focused.take_if(|(id, _)| !list.contains(id)))
            .flatten()
        else {
            return;
        };
        let next = list.get(index).or(list.last()).cloned();
        request_animation_frame(move || {
            if let (true, Some(next), Some(section)) =
                (focus_is_lost(), next, section.try_get_untracked().flatten())
            {
                focus_row(&section, Some(&next));
            }
        });
    });
    // 判断待ちの画面と同じキー（#383）。どの画面にも出る欄なので、焦点がこの欄の中にあるときだけ受ける。
    let on_key = move |event: web_sys::KeyboardEvent| {
        let Some(root) = section.get_untracked() else {
            return;
        };
        let list = ids.get_untracked();
        let now_open = open.get_untracked();
        let item = items.with_untracked(|items| {
            items
                .as_ref()?
                .iter()
                .map(|(item, _)| item)
                .find(|item| opened.with_untracked(|open| open.as_ref() == Some(&item.id)))
                .cloned()
        });
        let moved = press(
            &event,
            Keys {
                root: &root,
                ids: &list,
                open: now_open.as_ref(),
                item: item.as_ref(),
                last: last.get_value(),
                answer: Some(root.clone().into()),
                conversation: item
                    .as_ref()
                    .and_then(|item| conversation_href(shared, item)),
            },
        );
        match moved {
            Some(Move::Open(id)) => {
                focus_row(&root, Some(&id));
                open.set(Some(id));
                // 開いた回答の欄が下に隠れたら、見える所まで動かす。
                request_animation_frame(move || {
                    if let Some(row) = document()
                        .active_element()
                        .and_then(|active| active.closest("li").ok().flatten())
                    {
                        let options = web_sys::ScrollIntoViewOptions::new();
                        options.set_block(web_sys::ScrollLogicalPosition::Nearest);
                        row.scroll_into_view_with_scroll_into_view_options(&options);
                    }
                });
            }
            // 開いている欄を閉じて、その行へ戻る。書きかけの答えがあれば、消さないよう閉じない。
            Some(Move::List) => {
                focus_row(&root, now_open.as_ref());
                if !has_draft(&root) {
                    open.set(None);
                }
            }
            None => {}
        }
    };
    let rest = move || count.get().saturating_sub(RAIL_ASKS);
    view! {
        <section
            class="rail-section"
            aria-label="判断待ち"
            node_ref=section
            on:keydown=on_key
            on:focusin=on_focus
            on:focusout=on_blur
        >
            <ColumnHeading name="判断待ち" class="ses-waiting" count=count />
            <HeldNotices snapshot=shared.snapshot />
            {move || {
                items.with(|items| match items {
                    None => Some("読み込み中…"),
                    Some(items) if items.is_empty() => Some("判断待ちはありません。"),
                    Some(_) => None,
                })
                .map(|text| view! { <p class="weak">{text}</p> })
            }}
            <ul class="attention-items">
                <For
                    each=shown
                    key=|(item, _)| crate::answer::row_key(item)
                    children=move |(item, origin)| view! { <RailAsk item=item origin=origin open=open /> }
                />
            </ul>
            <span class="rail-more">
                {move || (rest() > 0).then(|| view! { <span class="weak">{format!("ほか {} 件", rest())}</span> })}
                <a href=route::ATTENTION_HREF>"判断待ちを開く"</a>
            </span>
        </section>
    }
}

/// 焦点がどこにもないか（文書の頭へ落ちている）。
fn focus_is_lost() -> bool {
    document()
        .active_element()
        .is_none_or(|active| active.tag_name() == "BODY" || !active.is_connected())
}

/// 判断待ち1件。押すと回答の欄を開き、もう一度押すと閉じる。
#[component]
fn RailAsk(
    item: AttentionItem,
    origin: String,
    open: RwSignal<Option<AttentionId>>,
) -> impl IntoView {
    // 正式パックの対象（`display.explained`）の行は、問い・推奨をライブの値で出さず識別表示に留める。問い・推奨は
    // 開いた後のカード（提示版）だけから描く。対象外の行は従来の表示のまま。
    let shown = display(&item);
    let live = crate::answer::shows_live_question(&item);
    let ago = cards::ago(item.created_at, now());
    let meta = if live {
        format!("{}{origin}・{ago}", shown.kind_label)
    } else {
        ago
    };
    let label = if live {
        shown.title.clone()
    } else {
        crate::answer::row_label(&item, &origin, RAIL_ASK_CHARS)
    };
    let id = item.id.clone();
    let key = id.0.clone();
    let on = {
        let id = id.clone();
        move || open.with(|open| open.as_ref() == Some(&id))
    };
    let toggle = {
        let id = id.clone();
        move |_| {
            open.update(|open| {
                *open = if open.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id.clone())
                }
            })
        }
    };
    let answer = {
        let on = on.clone();
        move || {
            on().then(|| {
                view! {
                    <div class="card">
                        <AnswerPanel item=item.clone() />
                        <SnoozeControl item=item.clone() />
                    </div>
                }
            })
        }
    };
    view! {
        <li>
            <button
                type="button"
                class="plate attention-item ses-waiting"
                class:on=on.clone()
                aria-expanded=move || on().to_string()
                data-ui="side-rail-ask"
                data-ui-key=key
                on:click=click_fn(toggle)
            >
                <span class="weak">{meta}</span>
                <span class="attention-ask">{label}</span>
                {shown.recommendation.filter(|_| live).map(|text| view! { <span class="weak">{text}</span> })}
            </button>
            {answer}
        </li>
    }
}

/// 全体の流れ。新しい出来事を数件出す。全体を取り直した（途中が抜けた）ときだけ取り直す。
#[component]
fn RailTimeline(shared: Shared) -> impl IntoView {
    let live = shared.timeline;
    let list = RwSignal::new(None::<Timeline>);
    let error = RwSignal::new(None::<String>);
    let loaded = RwSignal::new(0_u32);
    let generation = memo(move |_| live.with(|live| live.generation));
    let saver = memo(move |_| shared.mode.get().mode.is_saver());

    let load_first = move || {
        let wanted = live.with_untracked(|live| live.generation);
        spawn_local(async move {
            let result = client::fetch_timeline(None).await;
            if list.is_disposed() || live.with_untracked(|live| live.generation) != wanted {
                return;
            }
            match result {
                Ok(page) => {
                    let mut timeline = Timeline::new(page);
                    live.with_untracked(|live| timeline.merge(&live.entries));
                    list.set(Some(timeline));
                    loaded.set(wanted);
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };
    effect(move |_| {
        let current = generation.get();
        if current == 0 || current == loaded.get_untracked() {
            return;
        }
        // 省通信の間は、一度取れていれば取り直さない。
        if saver.get() && list.with_untracked(Option::is_some) {
            return;
        }
        load_first();
    });
    effect(move |_| {
        live.with(|live| {
            list.update(|list| {
                if let Some(list) = list {
                    list.merge(&live.entries);
                }
            });
        });
    });
    let rows = move || {
        list.with(|list| {
            list.as_ref()
                .map(|list| list.latest(RAIL_EVENTS).to_vec())
                .unwrap_or_default()
        })
    };
    let status = move || {
        if let Some(error) = error.get() {
            return Some(format!("取れません：{error}"));
        }
        list.with(|list| match list {
            None => Some("読み込み中…".to_owned()),
            Some(list) if list.entries().is_empty() => Some("まだ出来事がありません。".to_owned()),
            Some(_) => None,
        })
    };
    view! {
        <section class="rail-section" aria-label="全体の流れ">
            <h2 class="rail-title">"全体の流れ"</h2>
            {move || status().map(|text| view! { <p class="weak">{text}</p> })}
            <ul class="rail-events" aria-label="出来事">
                <For
                    each=rows
                    key=|entry| entry.rev.0
                    children=move |entry| view! { <TimelineRow shared=shared entry=entry /> }
                />
            </ul>
            <span class="rail-more">
                <a href=route::TIMELINE_HREF>"全体の流れを開く"</a>
            </span>
        </section>
    }
}
