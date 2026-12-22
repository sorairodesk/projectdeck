//! Idea を1枚ずつ捌く画面（#163）。精査の要約を見て、採用・見送り・保留をその場で決める。
//!
//! 操作（#163 のコメントの決め）：
//! - 右（→、指で右へスワイプ）：採用。Todo に移す（列を戻せば取り消せる）。
//! - 左（←、指で左へスワイプ）：見送り。Issue に書くと取り消しにくいので、数秒待ってから書き、その間は
//!   「取り消す」で止められる。待っている間に画面を閉じたり移ったりしたら、その場で書く。
//! - 上下（↑↓、指で上下へスワイプ）：前・次のカードへ。
//! - 指の操作は、この端末の設定で1つずつ切れる。採用と見送りの左右を入れ替えると、キーとボタンの並びも
//!   入れ替わる（#264、[`crate::gestures`]）。
//! - Enter：作業の画面（Issue）を開く。H：2週間の保留。Esc：閉じる。
//!
//! Mac のトラックパッドの2本指の横スワイプは、横の wheel として受ける。マウスのドラッグは文を選ぶ
//! ためのものなので、スワイプとして受けない（キーとボタンで決める）。

use std::sync::{Arc, Mutex};

use deck_api::{Column, TrackId, TriageDecision, TriageDecline, TriageHold};
use leptos::prelude::*;
use leptos::wasm_bindgen::JsCast;
use leptos::web_sys;
use wasm_bindgen_futures::spawn_local;

use crate::cards::{self, IdeaSlide};
use crate::client;
use crate::gestures::{self, Gesture, Place};
use crate::markdown::safe_external;
use crate::sync::Shared;
use crate::view::gestures::current as current_gestures;
use crate::view::idea_consult::IdeaConsultButton;
use crate::view::idea_triage::{day_after, day_start};
use crate::view::markdown::markdown_view;
use crate::view::parts::{Notice, NoticeKind};

/// 見送りを Issue に書くまで待つ時間（ミリ秒）。この間は取り消せる。
const DECLINE_DELAY_MS: i32 = 5000;
/// トラックパッドの横の動きを1回の操作と見なす量。
const WHEEL_PX: f64 = 80.0;
/// 横の wheel がこの間（ミリ秒）途切れたら、次の動きを新しい1回として受ける。慣性で続く出来事は
/// 途切れないので、1回の動きで2回は決まらない。
const WHEEL_QUIET_MS: f64 = 300.0;
/// H で置く保留の長さ（日）。
const QUICK_HOLD_DAYS: i64 = 14;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Adopt,
    Decline,
    Hold,
    Next,
    Prev,
    Open,
}

/// 見送りの待ち。`token` が今のものと同じときだけ書く。
#[derive(Clone, PartialEq, Eq)]
struct Pending {
    token: u64,
    id: String,
    label: String,
}

/// 待っている見送り。画面が外れても読めるよう、信号とは別に持つ。
type PendingCell = Arc<Mutex<Option<Pending>>>;

fn take_pending(cell: &PendingCell) -> Option<Pending> {
    cell.lock().ok().and_then(|mut wait| wait.take())
}

/// 看板の Idea の列に置く「1枚ずつ見る」の入口と、開いた画面。
#[component]
pub fn IdeaSwipeEntry(shared: Shared, project: String) -> impl IntoView {
    let project = StoredValue::new(project);
    let open = RwSignal::new(false);
    let entry = NodeRef::<leptos::html::Button>::new();
    let close = Callback::new(move |()| {
        open.set(false);
        // 閉じたら、入口にフォーカスを戻す。
        if let Some(button) = entry.get_untracked() {
            let _ = button.focus();
        }
    });
    view! {
        <button
            type="button"
            data-ui="idea-swipe-open"
            node_ref=entry
            title="精査の要約を見ながら、Idea を1枚ずつ採用・見送り・保留する"
            on:click=move |_| open.set(true)
        >
            "1枚ずつ見る"
        </button>
        // 看板の列（スマホでは列を左右のスワイプで切り替える）の外、body の直下に出す。
        <Show when=move || open.get()>
            <leptos::portal::Portal>
                <IdeaSwipe shared=shared project=project.get_value() close=close />
            </leptos::portal::Portal>
        </Show>
    }
}

#[component]
fn IdeaSwipe(shared: Shared, project: String, close: Callback<()>) -> impl IntoView {
    // 決めたカード（採用・保留が書けた、見送りを待っている）。出来事が届いて列から消えるまで隠す。
    let acted = RwSignal::new(Vec::<String>::new());
    let slides = Memo::new(move |_| {
        let all = shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| cards::idea_slides(s, &project))
                .unwrap_or_default()
        });
        acted.with(|done| {
            all.into_iter()
                .filter(|slide| !done.contains(&slide.id))
                .collect::<Vec<_>>()
        })
    });
    // 今のカードは ID で覚える。並びにカードが入っても出ても、読んでいるカードは変わらない。
    // 今のカードが並びから消えたら（決めた、ほかで動いた）、同じ位置の次のカードにする。
    let index = RwSignal::new(0usize);
    let shown = RwSignal::new(None::<String>);
    let current = Memo::new(move |_| {
        slides.with(|list| {
            let at = shown
                .with(|id| {
                    id.as_ref()
                        .and_then(|id| list.iter().position(|s| &s.id == id))
                })
                .unwrap_or_else(|| index.get().min(list.len().saturating_sub(1)));
            list.get(at).cloned().map(|slide| (at, slide))
        })
    });
    Effect::new(move |_| {
        let now = current.with(|c| c.as_ref().map(|(at, s)| (*at, s.id.clone())));
        if let Some((at, id)) = now {
            index.set(at);
            if shown.with_untracked(|s| s.as_ref() != Some(&id)) {
                shown.set(Some(id));
            }
        }
    });
    let busy = RwSignal::new(false);
    let pending = RwSignal::new(None::<Pending>);
    let waiting: PendingCell = Arc::new(Mutex::new(None));
    let note = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let next_token = StoredValue::new(0u64);
    // 開いている間は、出したボタンの並びと指の向きが食い違わないよう、開いたときの設定のままにする。
    let setting = current_gestures();
    let swapped = setting.idea_swapped;
    // 上下を切ったら、カードの上でも縦に動かして画面を送れるようにする（送ると pointercancel が来る）。
    let pan = (!setting.is_on(Gesture::IdeaStep)).then_some("touch-action: pan-y");
    let open_link = NodeRef::<leptos::html::A>::new();
    let dialog = NodeRef::<leptos::html::Div>::new();

    // 開いたら、画面にフォーカスを移す。
    Effect::new(move |_| {
        if let Some(el) = dialog.get() {
            let _ = el.focus();
        }
    });

    let go = move |step: isize| {
        let len = slides.with_untracked(Vec::len);
        if len == 0 {
            return;
        }
        let at = index.get_untracked().min(len - 1);
        let to = at.saturating_add_signed(step).min(len - 1);
        let id = slides.with_untracked(|list| list.get(to).map(|s| s.id.clone()));
        index.set(to);
        shown.set(id);
    };
    let act = {
        let waiting = waiting.clone();
        move |what: Act| {
            match what {
                Act::Next => return go(1),
                Act::Prev => return go(-1),
                Act::Open => {
                    if let Some(link) = open_link.get_untracked() {
                        link.click();
                    }
                    return;
                }
                _ => {}
            }
            if busy.get_untracked() {
                return;
            }
            let Some((_, slide)) = current.get_untracked() else {
                return;
            };
            let label = format!("#{} {}", slide.number, slide.title);
            let track = TrackId(slide.id.clone());
            error.set(None);
            // 決めたカードは隠し、同じ位置の次のカードを出す。
            acted.update(|done| done.push(slide.id.clone()));
            shown.set(None);
            match what {
                Act::Adopt => {
                    busy.set(true);
                    spawn_local(async move {
                        match client::move_track(&track, Column::Todo).await {
                            Ok(_) => {
                                note.try_set(Some(format!("採用した：{label}")));
                            }
                            Err(failed) => {
                                acted.try_update(|done| done.retain(|x| x != &track.0));
                                error.try_set(Some(format!("採用できません：{failed}")));
                            }
                        }
                        busy.try_set(false);
                    });
                }
                Act::Hold => {
                    let Some(until) = day_start(&day_after(QUICK_HOLD_DAYS)) else {
                        acted.update(|done| done.retain(|x| x != &track.0));
                        return;
                    };
                    busy.set(true);
                    spawn_local(async move {
                        let decision = TriageDecision::Hold(TriageHold {
                            until,
                            reason: None,
                        });
                        match client::triage_track(&track, decision, client::new_key()).await {
                            Ok(_) => {
                                note.try_set(Some(format!("2週間の保留にした：{label}")));
                            }
                            Err(failed) => {
                                acted.try_update(|done| done.retain(|x| x != &track.0));
                                error.try_set(Some(format!("保留にできません：{failed}")));
                            }
                        }
                        busy.try_set(false);
                    });
                }
                Act::Decline => {
                    // 前の見送りがまだ待っていれば、先に書く（取り消せるのは最後の1件だけ）。
                    if let Some(before) = take_pending(&waiting) {
                        send_decline(before, acted, note, error);
                    }
                    let token = next_token.get_value() + 1;
                    next_token.set_value(token);
                    let wait = Pending {
                        token,
                        id: slide.id.clone(),
                        label,
                    };
                    if let Ok(mut cell) = waiting.lock() {
                        *cell = Some(wait.clone());
                    }
                    pending.set(Some(wait.clone()));
                    note.set(None);
                    let waiting = waiting.clone();
                    spawn_local(async move {
                        client::sleep(DECLINE_DELAY_MS).await;
                        // 取り消したか、次の見送りか画面を閉じたときに先に書いたなら、何もしない。
                        let due = waiting
                            .lock()
                            .ok()
                            .and_then(|mut cell| match cell.as_ref() {
                                Some(p) if p.token == wait.token => cell.take(),
                                _ => None,
                            });
                        if let Some(due) = due {
                            pending.try_set(None);
                            send_decline(due, acted, note, error);
                        }
                    });
                }
                Act::Next | Act::Prev | Act::Open => {}
            }
        }
    };
    let undo = {
        let waiting = waiting.clone();
        move |_| {
            if let Some(wait) = take_pending(&waiting) {
                pending.set(None);
                acted.update(|done| done.retain(|x| x != &wait.id));
                shown.set(Some(wait.id.clone()));
                note.set(Some(format!("見送りを取り消した：{}", wait.label)));
            }
        }
    };
    // 待っている見送りは、画面を閉じたり作業の画面へ移ったりしても捨てず、その場で書く。
    {
        let waiting = waiting.clone();
        on_cleanup(move || {
            if let Some(wait) = take_pending(&waiting) {
                send_decline(wait, acted, note, error);
            }
        });
    }
    // ページを閉じる・読み直すときは、書けないので確かめる。
    let unload = {
        let waiting = waiting.clone();
        window_event_listener(leptos::ev::beforeunload, move |ev| {
            if waiting.lock().is_ok_and(|cell| cell.is_some()) {
                ev.prevent_default();
                ev.set_return_value("見送りをまだ Issue に書いていません");
            }
        })
    };
    on_cleanup(move || unload.remove());

    // キーボード。入力欄の中のキーは欄のもの。ボタンとリンクの上の Enter はそのボタンのもの。
    // 押しっぱなしの繰り返しでは決めない（何枚も続けて決めてしまう）。
    let keys = {
        let act = act.clone();
        window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
            if ev.is_composing() || ev.meta_key() || ev.ctrl_key() || ev.alt_key() {
                return;
            }
            let tag = ev
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .map(|el| el.tag_name());
            if matches!(tag.as_deref(), Some("INPUT" | "TEXTAREA" | "SELECT")) {
                return;
            }
            let what = match ev.key().as_str() {
                "Escape" => {
                    ev.prevent_default();
                    close.run(());
                    return;
                }
                "ArrowRight" | "ArrowLeft" => {
                    let side = if ev.key() == "ArrowRight" {
                        cards::Swipe::Right
                    } else {
                        cards::Swipe::Left
                    };
                    match setting.assigned(Place::Idea, side).and_then(idea_act) {
                        Some(what) => what,
                        None => return,
                    }
                }
                "ArrowDown" => Act::Next,
                "ArrowUp" => Act::Prev,
                "Enter" if matches!(tag.as_deref(), Some("BUTTON" | "A")) => return,
                "Enter" => Act::Open,
                "h" | "H" => Act::Hold,
                _ => return,
            };
            ev.prevent_default();
            if ev.repeat() && matches!(what, Act::Adopt | Act::Decline | Act::Hold | Act::Open) {
                return;
            }
            act(what);
        })
    };
    on_cleanup(move || keys.remove());

    // 指とペンのスワイプ。押した所と離した所の差で決める。マウスは文を選ぶのに使うので受けない。
    let start = StoredValue::new(None::<(i32, f64, f64)>);
    let down = move |ev: web_sys::PointerEvent| {
        if ev.pointer_type() == "mouse" || !ev.is_primary() {
            return;
        }
        if let Some(el) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        start.set_value(Some((
            ev.pointer_id(),
            f64::from(ev.client_x()),
            f64::from(ev.client_y()),
        )));
    };
    let up = {
        let act = act.clone();
        move |ev: web_sys::PointerEvent| {
            let Some((id, x0, y0)) = start.get_value() else {
                return;
            };
            if id != ev.pointer_id() {
                return;
            }
            start.set_value(None);
            let dx = f64::from(ev.client_x()) - x0;
            let dy = f64::from(ev.client_y()) - y0;
            if let Some(what) = setting.swiped(Place::Idea, dx, dy).and_then(idea_act) {
                act(what);
            }
        }
    };
    let cancel = move |_: web_sys::PointerEvent| start.set_value(None);
    // トラックパッドの2本指の横スワイプ。途切れてから次の動きを受け、1回の動きで1回だけ決める。
    let wheel_sum = StoredValue::new(0.0f64);
    let wheel_last = StoredValue::new(0.0f64);
    let wheel_armed = StoredValue::new(true);
    let wheel = {
        let act = act.clone();
        move |ev: web_sys::WheelEvent| {
            let dx = ev.delta_x();
            if dx.abs() <= ev.delta_y().abs() || scrolls_sideways(&ev) {
                return;
            }
            ev.prevent_default();
            let at = js_sys::Date::now();
            if at - wheel_last.get_value() > WHEEL_QUIET_MS {
                wheel_sum.set_value(0.0);
                wheel_armed.set_value(true);
            }
            wheel_last.set_value(at);
            if !wheel_armed.get_value() {
                return;
            }
            let sum = wheel_sum.get_value() + dx;
            if sum.abs() >= WHEEL_PX {
                wheel_sum.set_value(0.0);
                wheel_armed.set_value(false);
                // 指を左へ動かすと deltaX は正。画面のスワイプの向きに合わせる。
                let to = if sum > 0.0 {
                    cards::Swipe::Left
                } else {
                    cards::Swipe::Right
                };
                if let Some(what) = setting.act(Place::Idea, to).and_then(idea_act) {
                    act(what);
                }
            } else {
                wheel_sum.set_value(sum);
            }
        }
    };

    let count = move || {
        let len = slides.with(Vec::len);
        current.with(|c| match c {
            Some((at, _)) if len > 0 => format!("{} / {len}", at + 1),
            _ => String::new(),
        })
    };
    let at_first = move || current.with(|c| c.as_ref().is_none_or(|(at, _)| *at == 0));
    let at_last = move || {
        current.with(|c| {
            c.as_ref()
                .is_none_or(|(at, _)| at + 1 >= slides.with(Vec::len))
        })
    };
    let none = move || current.with(Option::is_none);
    let (act_d, act_p, act_h, act_n, act_a) =
        (act.clone(), act.clone(), act.clone(), act.clone(), act);
    // 採用と見送りのボタンは、指で払う向きと矢印のキーと同じ側に置く。
    let decline = view! {
        <button type="button" data-ui="idea-swipe-decline" disabled=move || busy.get() || none() on:click=move |_| act_d(Act::Decline)>
            {if swapped { "見送る →" } else { "← 見送る" }}
        </button>
    }
    .into_any();
    let adopt = view! {
        <button type="button" class="primary" data-ui="idea-swipe-adopt" disabled=move || busy.get() || none() on:click=move |_| act_a(Act::Adopt)>
            {if swapped { "← 採用" } else { "採用 →" }}
        </button>
    }
    .into_any();
    let (left, right) = if swapped {
        (adopt, decline)
    } else {
        (decline, adopt)
    };
    let (adopt_key, decline_key) = if swapped {
        ("←", "→")
    } else {
        ("→", "←")
    };

    view! {
        <div
            class="idea-swipe"
            role="dialog"
            aria-modal="true"
            aria-label="Idea を1枚ずつ見る"
            tabindex="-1"
            node_ref=dialog
            data-ui="idea-swipe"
        >
            <div class="idea-swipe-head">
                <strong>"Idea を1枚ずつ見る"</strong>
                <span class="weak">{count}</span>
                <button type="button" data-ui="idea-swipe-close" on:click=move |_| close.run(())>"閉じる"</button>
            </div>
            <p class="hint">
                {adopt_key}" 採用、"{decline_key}" 見送り（5 秒のうちは取り消せる）、↑↓ 前と次、Enter 詳しく、H 2週間の保留。保留中と Issue のない Idea は出さない"
            </p>
            {move || match current.get() {
                None => view! {
                    <p class="weak idea-swipe-empty" data-ui="idea-swipe-empty">"捌く Idea はありません"</p>
                }
                .into_any(),
                Some((_, slide)) => {
                    let key = slide.id.clone();
                    view! {
                        <div
                            class="plate idea-swipe-card"
                            style=pan
                            data-ui="idea-swipe-card"
                            data-ui-key=key
                            on:pointerdown=down
                            on:pointerup=up.clone()
                            on:pointercancel=cancel
                            on:wheel=wheel.clone()
                        >
                            {slide_body(shared, slide, open_link)}
                        </div>
                    }
                    .into_any()
                }
            }}
            <div class="actions idea-swipe-actions">
                {left}
                <button type="button" data-ui="idea-swipe-prev" disabled=at_first on:click=move |_| act_p(Act::Prev)>"↑ 前"</button>
                <button type="button" data-ui="idea-swipe-hold" disabled=move || busy.get() || none() on:click=move |_| act_h(Act::Hold)>"2週間保留"</button>
                <button type="button" data-ui="idea-swipe-next" disabled=at_last on:click=move |_| act_n(Act::Next)>"↓ 次"</button>
                {right}
            </div>
            <div aria-live="polite">
                {move || pending.get().map(|wait| view! {
                    <div class="idea-swipe-pending" data-ui="idea-swipe-pending">
                        <span>{format!("見送ります：{}", wait.label)}</span>
                        <button type="button" data-ui="idea-swipe-undo" on:click=undo.clone()>"取り消す"</button>
                    </div>
                })}
                {move || note.get().map(|text| view! { <p class="hint">{text}</p> })}
                {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
            </div>
        </div>
    }
}

/// wheel の出来事が、横にスクロールできる中身（幅の広い表やコード）の上で起きたか。そこでは横の
/// 動きはスクロールに使う。
fn scrolls_sideways(ev: &web_sys::WheelEvent) -> bool {
    let card = ev
        .current_target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    let mut node = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    while let Some(el) = node {
        if card.as_ref() == Some(&el) {
            return false;
        }
        if el.scroll_width() > el.client_width() + 1 {
            return true;
        }
        node = el.parent_element();
    }
    false
}

/// 待っていた見送りを Issue に書く。書けなければカードを戻す（画面を閉じていれば何も出せない）。
fn send_decline(
    wait: Pending,
    acted: RwSignal<Vec<String>>,
    note: RwSignal<Option<String>>,
    error: RwSignal<Option<String>>,
) {
    spawn_local(async move {
        let decision = TriageDecision::Decline(TriageDecline { reason: None });
        match client::triage_track(&TrackId(wait.id.clone()), decision, client::new_key()).await {
            Ok(_) => {
                note.try_set(Some(format!("見送った：{}", wait.label)));
            }
            Err(failed) => {
                acted.try_update(|done| done.retain(|x| x != &wait.id));
                error.try_set(Some(format!("見送れません（{}）：{failed}", wait.label)));
            }
        }
    });
}

/// 指の操作の表の操作を、この画面の操作にする。
fn idea_act(act: gestures::Act) -> Option<Act> {
    Some(match act {
        gestures::Act::Adopt => Act::Adopt,
        gestures::Act::Decline => Act::Decline,
        gestures::Act::Next => Act::Next,
        gestures::Act::Prev => Act::Prev,
        gestures::Act::ColumnForward | gestures::Act::ColumnBack => return None,
    })
}

fn slide_body(
    shared: Shared,
    slide: IdeaSlide,
    open_link: NodeRef<leptos::html::A>,
) -> impl IntoView {
    let IdeaSlide {
        id,
        title,
        number,
        href,
        external,
        review,
        review_text,
        review_by,
        proposed_by,
        ..
    } = slide;
    let (href, target) = if external {
        (safe_external(href), "_blank")
    } else {
        (href, "_self")
    };
    view! {
        <span class="work-title-row">
            <span class=format!("issue {}", cards::column_class(Column::Idea))>{format!("#{number}")}</span>
            <span class="work-title">{title}</span>
        </span>
        <span class="work-chips">
            {proposed_by.map(|name| view! { <span class="chip">{name}</span> })}
            {review.map(|(label, class)| view! { <span class=class>{label}</span> })}
            {review_by.map(|by| view! { <span class="weak">{format!("精査：{by}")}</span> })}
        </span>
        {match review_text {
            Some(text) => view! { <div class="idea-swipe-review">{markdown_view(&text)}</div> }.into_any(),
            None => view! { <p class="weak">"まだ精査がありません。Issue を開いて本文を読んでください"</p> }.into_any(),
        }}
        <a
            class="button"
            href=href
            target=target
            rel="noopener noreferrer"
            node_ref=open_link
            data-ui="idea-swipe-detail"
            // リンクの押下をスワイプの判定に使わない。
            on:pointerdown=|ev| ev.stop_propagation()
            on:pointerup=|ev| ev.stop_propagation()
        >
            "詳しく見る（Enter）"
        </a>
        <IdeaConsultButton shared=shared track=id />
    }
}
