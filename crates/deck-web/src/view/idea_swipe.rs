//! Idea を1枚ずつ捌く画面（#163）。精査の要約を見て、採用・見送り・保留をその場で決める。
//!
//! 操作（#163 のコメントの決め）：
//! - 右（→、右へスワイプ）：採用。Todo に移す（列を戻せば取り消せる）。
//! - 左（←、左へスワイプ）：見送り。Issue に書くと取り消しにくいので、数秒待ってから書き、その間は
//!   「取り消す」で止められる。
//! - 上下（↑↓、上下へスワイプ）：前・次のカードへ。
//! - Enter：作業の画面（Issue）を開く。H：2週間の保留。Esc：閉じる。
//!
//! Mac のトラックパッドの2本指の横スワイプは、横の wheel として受ける。

use deck_api::{Column, TrackId, TriageDecision, TriageDecline, TriageHold};
use leptos::prelude::*;
use leptos::web_sys;
use wasm_bindgen_futures::spawn_local;

use crate::cards::{self, IdeaSlide};
use crate::client;
use crate::markdown::safe_external;
use crate::sync::Shared;
use crate::view::idea_triage::{day_after, day_start};
use crate::view::markdown::markdown_view;
use crate::view::parts::{Notice, NoticeKind};

/// 見送りを Issue に書くまで待つ時間（ミリ秒）。この間は取り消せる。
const DECLINE_DELAY_MS: i32 = 5000;
/// スワイプと見なす指の動き（px）。
const SWIPE_PX: f64 = 60.0;
/// トラックパッドの横スクロールを1回の操作と見なす量と、次の操作までの間（ミリ秒）。
const WHEEL_PX: f64 = 80.0;
const WHEEL_REST_MS: f64 = 700.0;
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

/// 看板の Idea の列の見出しに置く「1枚ずつ見る」の入口と、開いた画面。
#[component]
pub fn IdeaSwipeEntry(shared: Shared, project: String) -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <button
            type="button"
            data-ui="idea-swipe-open"
            title="精査の要約を見ながら、Idea を1枚ずつ採用・見送り・保留する"
            on:click=move |_| open.set(true)
        >
            "1枚ずつ見る"
        </button>
        <Show when=move || open.get()>
            <IdeaSwipe shared=shared project=project.clone() close=Callback::new(move |()| open.set(false)) />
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
    let index = RwSignal::new(0usize);
    let current = Memo::new(move |_| {
        slides.with(|list| {
            let i = index.get().min(list.len().saturating_sub(1));
            list.get(i).cloned()
        })
    });
    let busy = RwSignal::new(false);
    let pending = RwSignal::new(None::<Pending>);
    let note = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let next_token = StoredValue::new(0u64);
    let open_link = NodeRef::<leptos::html::A>::new();

    let forget = move |id: &str| acted.update(|done| done.retain(|x| x != id));
    let act = move |what: Act| {
        if busy.get_untracked() {
            return;
        }
        let len = slides.with_untracked(Vec::len);
        match what {
            Act::Next => {
                index.update(|i| *i = (*i + 1).min(len.saturating_sub(1)));
                return;
            }
            Act::Prev => {
                index.update(|i| *i = i.saturating_sub(1));
                return;
            }
            Act::Open => {
                if let Some(link) = open_link.get_untracked() {
                    link.click();
                }
                return;
            }
            _ => {}
        }
        let Some(slide) = current.get_untracked() else {
            return;
        };
        let label = format!("#{} {}", slide.number, slide.title);
        let track = TrackId(slide.id.clone());
        error.set(None);
        match what {
            Act::Adopt => {
                busy.set(true);
                acted.update(|done| done.push(slide.id.clone()));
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
                    return;
                };
                busy.set(true);
                acted.update(|done| done.push(slide.id.clone()));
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
                // 前の見送りがまだ待っていれば、先に書く（取り消しは最後の1件だけにする）。
                if let Some(before) = pending.get_untracked() {
                    pending.set(None);
                    send_decline(before, acted, note, error);
                }
                let token = next_token.get_value() + 1;
                next_token.set_value(token);
                let wait = Pending {
                    token,
                    id: slide.id.clone(),
                    label,
                };
                acted.update(|done| done.push(slide.id.clone()));
                pending.set(Some(wait.clone()));
                note.set(None);
                spawn_local(async move {
                    client::sleep(DECLINE_DELAY_MS).await;
                    // 取り消したか、次の見送りで先に書いたなら、何もしない。
                    let still = pending
                        .try_get_untracked()
                        .flatten()
                        .is_some_and(|p| p.token == wait.token);
                    if still {
                        pending.try_set(None);
                        send_decline(wait, acted, note, error);
                    }
                });
            }
            Act::Next | Act::Prev | Act::Open => {}
        }
    };
    let undo = move |_| {
        if let Some(wait) = pending.get_untracked() {
            pending.set(None);
            forget(&wait.id);
            note.set(Some(format!("見送りを取り消した：{}", wait.label)));
        }
    };

    // キーボード。入力欄の中の矢印は欄のものなので受けない。
    let keys = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if ev.is_composing() || ev.meta_key() || ev.ctrl_key() || ev.alt_key() {
            return;
        }
        let typing = ev
            .target()
            .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(t).ok())
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT"));
        if typing {
            return;
        }
        let what = match ev.key().as_str() {
            "Escape" => {
                ev.prevent_default();
                close.run(());
                return;
            }
            "ArrowRight" => Act::Adopt,
            "ArrowLeft" => Act::Decline,
            "ArrowDown" => Act::Next,
            "ArrowUp" => Act::Prev,
            "Enter" => Act::Open,
            "h" | "H" => Act::Hold,
            _ => return,
        };
        ev.prevent_default();
        act(what);
    });
    on_cleanup(move || keys.remove());

    // 指とマウスのスワイプ。押した所と離した所の差で決める。
    let start = StoredValue::new(None::<(f64, f64)>);
    let down = move |ev: web_sys::PointerEvent| {
        start.set_value(Some((f64::from(ev.client_x()), f64::from(ev.client_y()))));
    };
    let up = move |ev: web_sys::PointerEvent| {
        let Some((x0, y0)) = start.get_value() else {
            return;
        };
        start.set_value(None);
        let dx = f64::from(ev.client_x()) - x0;
        let dy = f64::from(ev.client_y()) - y0;
        if let Some(what) = swipe(dx, dy, SWIPE_PX) {
            act(what);
        }
    };
    // トラックパッドの2本指の横スワイプ。1回の動きで1回だけ決める。
    let wheel_sum = StoredValue::new(0.0f64);
    let wheel_last = StoredValue::new(0.0f64);
    let wheel = move |ev: web_sys::WheelEvent| {
        let dx = ev.delta_x();
        if dx.abs() <= ev.delta_y().abs() {
            return;
        }
        ev.prevent_default();
        let at = js_sys::Date::now();
        if at - wheel_last.get_value() < WHEEL_REST_MS {
            wheel_sum.set_value(0.0);
            return;
        }
        let sum = wheel_sum.get_value() + dx;
        if sum.abs() >= WHEEL_PX {
            wheel_sum.set_value(0.0);
            wheel_last.set_value(at);
            // 指を左へ動かすと deltaX は正（右へ送る）。画面のスワイプの向きに合わせる。
            act(if sum > 0.0 { Act::Decline } else { Act::Adopt });
        } else {
            wheel_sum.set_value(sum);
        }
    };

    let count = move || {
        let len = slides.with(Vec::len);
        if len == 0 {
            String::new()
        } else {
            format!("{} / {len}", index.get().min(len - 1) + 1)
        }
    };

    view! {
        <div class="idea-swipe" role="dialog" aria-modal="true" aria-label="Idea を1枚ずつ見る" data-ui="idea-swipe">
            <div class="idea-swipe-head">
                <strong>"Idea を1枚ずつ見る"</strong>
                <span class="weak">{count}</span>
                <button type="button" data-ui="idea-swipe-close" on:click=move |_| close.run(())>"閉じる"</button>
            </div>
            <p class="hint">
                "→ 採用、← 見送り（5 秒のうちは取り消せる）、↑↓ 前と次、Enter 詳しく、H 2週間の保留。保留中と Issue のない Idea は出さない"
            </p>
            {move || match current.get() {
                None => view! {
                    <p class="weak idea-swipe-empty" data-ui="idea-swipe-empty">"捌く Idea はありません"</p>
                }
                .into_any(),
                Some(slide) => {
                    let key = slide.id.clone();
                    view! {
                    <div
                        class="plate idea-swipe-card"
                        data-ui="idea-swipe-card"
                        data-ui-key=key
                        on:pointerdown=down
                        on:pointerup=up
                        on:wheel=wheel
                    >
                        {slide_body(slide, open_link)}
                    </div>
                    }
                    .into_any()
                }
            }}
            <div class="actions idea-swipe-actions">
                <button type="button" data-ui="idea-swipe-decline" disabled=move || busy.get() || current.with(Option::is_none) on:click=move |_| act(Act::Decline)>"← 見送る"</button>
                <button type="button" data-ui="idea-swipe-prev" disabled=move || index.get() == 0 on:click=move |_| act(Act::Prev)>"↑ 前"</button>
                <button type="button" data-ui="idea-swipe-hold" disabled=move || busy.get() || current.with(Option::is_none) on:click=move |_| act(Act::Hold)>"2週間保留"</button>
                <button type="button" data-ui="idea-swipe-next" disabled=move || index.get() + 1 >= slides.with(Vec::len) on:click=move |_| act(Act::Next)>"↓ 次"</button>
                <button type="button" class="primary" data-ui="idea-swipe-adopt" disabled=move || busy.get() || current.with(Option::is_none) on:click=move |_| act(Act::Adopt)>"採用 →"</button>
            </div>
            <div aria-live="polite">
                {move || pending.get().map(|wait| view! {
                    <div class="idea-swipe-pending" data-ui="idea-swipe-pending">
                        <span>{format!("見送ります：{}", wait.label)}</span>
                        <button type="button" data-ui="idea-swipe-undo" on:click=undo>"取り消す"</button>
                    </div>
                })}
                {move || note.get().map(|text| view! { <p class="hint">{text}</p> })}
                {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
            </div>
        </div>
    }
}

/// 待っていた見送りを Issue に書く。書けなければカードを戻す。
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

/// 指の動きを操作にする。小さい動きはタップなので何もしない。
fn swipe(dx: f64, dy: f64, threshold: f64) -> Option<Act> {
    Some(match cards::swipe_direction(dx, dy, threshold)? {
        cards::Swipe::Right => Act::Adopt,
        cards::Swipe::Left => Act::Decline,
        // 上へ払うと次のカード（下から次が来る）。
        cards::Swipe::Up => Act::Next,
        cards::Swipe::Down => Act::Prev,
    })
}

fn slide_body(slide: IdeaSlide, open_link: NodeRef<leptos::html::A>) -> impl IntoView {
    let IdeaSlide {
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
            // スワイプの判定にリンクの押下を使わない。
            on:pointerdown=|ev| ev.stop_propagation()
        >
            "詳しく見る（Enter）"
        </a>
    }
}
