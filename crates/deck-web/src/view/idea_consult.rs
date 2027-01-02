//! 看板の Idea から相談のスレッドを開き、スレッドからカードへ戻って決める（#166）。
//!
//! - 「相談する」（[`IdeaConsultButton`]）は、Idea のカードを開いた所と「1枚ずつ見る」に置く。前の相談が
//!   あればそれを開き、なければ作って開く。Claude は、スレッドの下の欄から送ったときに初めて動く。
//! - Track のスレッドの上（[`IdeaConsultHead`]）に、カードへ戻る道と、まだ Idea なら「Todo に上げる」と
//!   「保留・見送り」を出す。どれも利用者が押したときだけ動く。
//!
//! 題・最初の投稿・開くスレッドの選び方は [`crate::idea_consult`]。

use std::cell::RefCell;

use deck_api::{ChannelRef, Column, ProjectId, ThreadAnchor, TrackId};
use leptos::prelude::*;
use leptos::wasm_bindgen::JsCast;
use leptos::web_sys;

use crate::base::{ClientError, RetryKey};
use crate::cards;
use crate::client;
use crate::idea_consult::{Consult, card_now, consult, consult_thread};
use crate::route;
use crate::sync::Shared;
use crate::view::idea_triage::IdeaTriagePanel;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{click_fn, effect, memo, spawn_local};
use crate::view::time::local_date;

thread_local! {
    /// 「カードへ戻る」で看板へ移るときの、見せるカード。看板が開いたときに1回だけ取り出す。
    static RETURN_TO: RefCell<Option<TrackId>> = const { RefCell::new(None) };
    /// スレッドを開いている途中の Track。待つ間にカードが作り直されてボタンの信号が新しくなっても、
    /// 続けて押して二重に作らないように、ボタンの外に置く。
    static OPENING: RefCell<Vec<TrackId>> = const { RefCell::new(Vec::new()) };
}

/// 看板のカードが並ぶのを待つ間隔（ミリ秒）と回数。
const CARD_WAIT_MS: i32 = 50;
const CARD_WAIT_TRIES: u32 = 20;

/// Idea の相談のスレッドを開くボタン。
#[component]
pub fn IdeaConsultButton(shared: Shared, track: String) -> impl IntoView {
    let track = StoredValue::new(TrackId(track));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 結果の分からない送り直しで二重に作らないよう、同じ中身には同じ鍵を使う。
    let retry = StoredValue::new(RetryKey::<Consult>::default());

    let open = move |_| {
        let id = track.get_value();
        if OPENING.with_borrow(|opening| opening.contains(&id)) {
            return;
        }
        let made = shared
            .snapshot
            .with_untracked(|s| s.as_ref().and_then(|s| consult(s, &id)));
        let Some(made) = made else {
            error.set(Some("看板にこの Track がありません".to_owned()));
            return;
        };
        OPENING.with_borrow_mut(|opening| opening.push(id.clone()));
        busy.set(true);
        error.set(None);
        let from = current_hash();
        spawn_local(async move {
            match open_or_create(made, retry).await {
                // 待っている間に別の画面へ移っていたら、引き戻さない。
                Ok(href) if current_hash() == from => {
                    let moved = web_sys::window().map(|w| w.location().set_hash(&href));
                    if !matches!(moved, Some(Ok(()))) {
                        error.try_set(Some("スレッドの画面へ移れません".to_owned()));
                    }
                }
                Ok(_) => {}
                Err(failed) => {
                    error.try_set(Some(format!("スレッドを開けません：{failed}")));
                }
            }
            OPENING.with_borrow_mut(|opening| opening.retain(|x| x != &id));
            busy.try_set(false);
        });
    };

    view! {
        <div class="idea-consult">
            <button
                type="button"
                data-ui="idea-consult"
                title="この Idea のスレッドを開いて Claude に相談する。まだなければ作る（送るまで Claude は動かない）"
                // `disabled` にすると焦点が落ち、続けて押した Enter が「1枚ずつ見る」の画面に取られる。
                aria-disabled=move || busy.get().to_string()
                on:click=click_fn(open)
                // 「1枚ずつ見る」で、押下をスワイプの判定に使わない。
                on:pointerdown=|ev| ev.stop_propagation()
                on:pointerup=|ev| ev.stop_propagation()
            >
                {move || if busy.get() { "開いています…" } else { "相談する" }}
            </button>
            {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
        </div>
    }
}

/// 前の相談のスレッドがあればその `href`、なければ作って、その `href` を返す。
async fn open_or_create(
    made: Consult,
    retry: StoredValue<RetryKey<Consult>>,
) -> Result<String, ClientError> {
    let page = client::fetch_threads(&made.project).await?;
    if let Some(found) = consult_thread(&page.threads, &made.track) {
        return Ok(route::thread_href(&found.id));
    }
    // 待っている間にカードが作り直されていれば、覚えた鍵はないので新しい鍵で送る。
    let key = retry
        .try_update_value(|retry| retry.key_for(&made, client::new_key))
        .unwrap_or_else(client::new_key);
    let anchor = ThreadAnchor {
        channel: ChannelRef::Track(made.track),
        message: None,
    };
    let created =
        client::create_channel_thread(&made.project, anchor, &made.title, &made.body, key).await?;
    retry.try_update_value(RetryKey::clear);
    Ok(route::thread_href(&created.thread))
}

fn current_hash() -> Option<String> {
    web_sys::window().and_then(|w| w.location().hash().ok())
}

/// Track のスレッドの上に置く、カードへ戻る道と Idea の判断。
#[component]
pub fn IdeaConsultHead(shared: Shared, project: ProjectId, track: TrackId) -> impl IntoView {
    let board = route::works_href(&project);
    let track = StoredValue::new(track);
    // 外側の `None` は、まだ状態が届いていない。内側の `None` は、看板にない。
    let card = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| track.with_value(|track| card_now(s, track)))
        })
    });
    let on_board = move || card.with(|c| matches!(c, Some(Some(_))));
    let idea = memo(move |_| card.with(|c| matches!(c, Some(Some(c)) if c.column == Column::Idea)));
    // 保留を書いても欄を作り直さない（書けた知らせを残す）ので、出すかどうかだけを見る。
    let can_triage =
        memo(move |_| idea.get() && card.with(|c| matches!(c, Some(Some(c)) if c.has_issue)));
    let state = move || {
        card.with(|c| match c {
            None => None,
            Some(None) => Some("看板にありません（見送ったか、しまった Track）".to_owned()),
            Some(Some(now)) => Some(match now.held_until {
                Some(until) => {
                    let day = local_date(until);
                    let day = cards::day_value(day.year, day.month, day.day);
                    format!("{}・保留（{day} に戻る）", cards::column_label(now.column))
                }
                None => cards::column_label(now.column).to_owned(),
            }),
        })
    };

    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let adopt = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let track = track.get_value();
        spawn_local(async move {
            // 上がると、出来事が届いて札が Todo になり、このボタンは消える。
            if let Err(failed) = client::move_track(&track, Column::Todo).await {
                error.try_set(Some(format!("Todo に上げられません：{failed}")));
            }
            busy.try_set(false);
        });
    };

    // 決めると、押したボタンが欄ごと消えて焦点が文書の頭へ落ちる。欄の中を触っていたなら、戻る道に移す。
    let touched = RwSignal::new(false);
    let back = NodeRef::<leptos::html::A>::new();
    effect(move |was: Option<bool>| {
        let now = idea.get();
        if !now {
            // ほかの道で Todo に上がったら、前の失敗の知らせは残さない。
            error.set(None);
        }
        if was == Some(true) && !now && touched.get_untracked() {
            spawn_local(async move {
                client::sleep(0).await;
                if focus_is_lost()
                    && let Some(link) = back.try_get_untracked().flatten()
                {
                    let _ = link.focus();
                }
            });
        }
        now
    });

    let leave = move |ev: web_sys::MouseEvent| {
        // 新しいタブで開くときは、この画面の行き先を変えない。
        if ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key() {
            return;
        }
        RETURN_TO.set(Some(track.get_value()));
    };

    view! {
        <section
            class="idea-consult-head"
            aria-label="この Track のカード"
            data-ui="idea-consult-head"
            on:focusin=move |_| touched.set(true)
        >
            <div class="actions">
                <a class="button" href=board node_ref=back data-ui="idea-consult-back" on:click=click_fn(leave)>
                    {move || if on_board() { "カードへ戻る" } else { "看板へ戻る" }}
                </a>
                {move || idea.get().then(|| view! {
                    <button
                        type="button"
                        class="primary"
                        data-ui="idea-consult-adopt"
                        title="この Idea を採用し、看板の Todo に移す"
                        // 失敗しても焦点がボタンに残るように、`disabled` にしない。
                        aria-disabled=move || busy.get().to_string()
                        on:click=click_fn(adopt)
                    >
                        "Todo に上げる"
                    </button>
                })}
                <span class="weak" role="status" data-ui="idea-consult-state">{state}</span>
            </div>
            // 上がった知らせのあとに要求の失敗が届いても、Idea でなければ出さない。
            {move || idea.get().then(|| error.get()).flatten().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
            {move || can_triage.get().then(|| {
                let held_until = card.with_untracked(|c| c.flatten().and_then(|c| c.held_until));
                view! { <IdeaTriagePanel track=track.get_value().0 held_until=held_until /> }
            })}
        </section>
    }
}

/// 焦点が文書から落ちているか（頭の `body` か、何もない）。
fn focus_is_lost() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_none_or(|doc| {
            doc.active_element()
                .is_none_or(|at| doc.body().is_some_and(|body| *body == at))
        })
}

/// 看板を開いたときに呼ぶ。スレッドの「カードへ戻る」で来たなら、そのカードの列を出し、カードが見える所まで
/// 送って焦点を置く。Idea と Done の列は普段は畳んであるので、開かないと戻る先がない。
pub fn show_returned_card(
    shared: Shared,
    project: &ProjectId,
    show_more: RwSignal<bool>,
    picked: RwSignal<Option<Column>>,
    done_all: RwSignal<bool>,
) {
    let Some(track) = RETURN_TO.take() else {
        return;
    };
    let column = shared.snapshot.with_untracked(|s| {
        s.as_ref()?
            .tracks
            .iter()
            .find(|c| c.track.id == track && &c.track.project == project)
            .map(|c| c.track.column)
    });
    let Some(column) = column else {
        return;
    };
    if matches!(column, Column::Idea | Column::Done) {
        show_more.set(true);
    }
    // 戻り先が、今日より前に完了したカードでも出す（#2295）。
    if column == Column::Done {
        done_all.set(true);
    }
    picked.set(Some(column));
    let from = current_hash();
    spawn_local(async move {
        for _ in 0..CARD_WAIT_TRIES {
            client::sleep(CARD_WAIT_MS).await;
            if current_hash() != from {
                return;
            }
            if let Some(card) = find_card(&track) {
                let options = web_sys::ScrollIntoViewOptions::new();
                options.set_block(web_sys::ScrollLogicalPosition::Center);
                card.scroll_into_view_with_scroll_into_view_options(&options);
                // Issue のないカードの本体はリンクでないので、カードに焦点を置けるようにする。
                let target = card
                    .query_selector("a.work-body")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| {
                        let _ = card.set_attribute("tabindex", "-1");
                        card
                    });
                if let Ok(target) = target.dyn_into::<web_sys::HtmlElement>() {
                    let _ = target.focus();
                }
                return;
            }
        }
    });
}

/// 看板に並んだカードのうち、`track` のもの。
fn find_card(track: &TrackId) -> Option<web_sys::Element> {
    let found = web_sys::window()?
        .document()?
        .query_selector_all("[data-ui='work-card']")
        .ok()?;
    (0..found.length())
        .filter_map(|at| found.item(at)?.dyn_into::<web_sys::Element>().ok())
        .find(|el| el.get_attribute("data-ui-key").as_deref() == Some(track.0.as_str()))
}
