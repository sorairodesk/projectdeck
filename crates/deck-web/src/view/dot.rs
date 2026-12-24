//! 企画の dot（統括のセッション）への入口と、dot の報告欄。
//!
//! 報告欄の中身（進捗の報告と、注意が要るもの）はサービスが `DotReport` にまとめて返す。
//! ここはそれを描くだけにする。

pub(crate) mod ask;

use deck_api::{AttentionItem, CoordinatorList, DotProgressKind, DotReport, ProjectId};
use leptos::prelude::*;

use crate::answer::ask_or_label;
use crate::cards;
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::view::dot_channel::DotChannel;
use crate::view::load::{Loaded, load, paced};
use crate::view::parts::{BackLink, PageHead, PageTitle};
use crate::view::pick::Pick;
use crate::view::small::{Show, click_fn, effect, follow, memo};
use crate::view::snooze as snoozing;
use crate::view::time::local_time;
use crate::view::ui_pick::{QuoteClose, QuotePane, Quotes};

/// 「注意が要るもの」の1行。正式パックの対象（`display.explained`、#246）は、問いの代わりに種類と作業を出す。
fn ask_line(shared: Shared, item: &AttentionItem) -> String {
    let origin = shared.snapshot.with_untracked(|s| {
        s.as_ref()
            .map(|s| cards::attention_origin(s, item))
            .unwrap_or_default()
    });
    ask_or_label(item, &origin)
}

/// 企画の画面の上に置く dot の報告欄。dot の名前、進捗の報告、注意が要るものを並べる。
#[component]
pub fn DotPanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let coordinators: Loaded<CoordinatorList> = load(client::fetch_coordinators);
    let who = memo({
        let project = project.clone();
        move |_| {
            coordinators.data.with(|list| {
                list.as_ref().map(|list| {
                    cards::project_dot(&list.coordinators, &project)
                        .map(|dot| (dot.name.clone(), dot.handing_off))
                })
            })
        }
    });
    // スナップショットにある判断待ち。報告の中身には使わず、変わったら報告を取り直すきっかけにする。
    let asks = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| {
                        snoozing::with(|snoozes, now| {
                            cards::project_attention(s, &project, 3, &|item| {
                                snoozes.is_snoozed(&item.id, now)
                            })
                        })
                    })
                    .unwrap_or_default()
            })
        }
    });
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    // 出来事が届くたびに変わる値。引き継ぎも判断待ちも出来事になるので、報告を取り直すきっかけにする。
    let pulse = memo(move |_| {
        shared
            .timeline
            .with(|live| (live.generation, live.entries.len()))
    });
    let changed = paced(shared, move || {
        follow(asks);
        follow(pulse);
    });
    // 省通信の間は、開いたときの1回だけ取る。
    let report: Loaded<DotReport> = load({
        let project = project.clone();
        move || {
            if !saver.get() {
                changed.track();
            }
            let project = project.clone();
            async move { client::fetch_dot_report(&project).await }
        }
    });
    let dot = route::dot_href(&project);
    let who_label = memo(move |_| match who.get() {
        Some(Some((name, _))) => format!("bot を開く（{name}）"),
        _ => "bot を開く".to_owned(),
    });
    view! {
        <section class="dot-panel" aria-label="bot の報告">
            <a class="dot-who" href=dot title="bot を開く" aria-label=move || who_label.get()>
                {dot_icon()}
                {move || match who.get() {
                    None => match coordinators.error.get() {
                        Some(error) => view! { <span class="weak">{format!("bot の一覧を取れません：{error}")}</span> }.into_any(),
                        None => view! { <span class="weak">"読み込み中…"</span> }.into_any(),
                    },
                    Some(None) => view! { <span class="weak">"bot はまだいない"</span> }.into_any(),
                    Some(Some((name, handing_off))) => view! {
                        <span class="dot-name">{name}{handing_off.then_some("（引き継ぎ中）")}</span>
                    }
                    .into_any(),
                }}
            </a>
            <div class="dot-progress">
                <h2>"進捗の報告"</h2>
                {move || {
                    report.data.with(|data| match data {
                        None => match report.error.get() {
                            Some(error) => view! { <p class="weak">{format!("報告を取れません：{error}")}</p> }.into_any(),
                            None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                        },
                        Some(DotReport { progress: None, .. }) => view! { <p class="weak">"まだない"</p> }.into_any(),
                        Some(DotReport { progress: Some(progress), .. }) => view! {
                            <ul>
                                {progress
                                    .lines
                                    .iter()
                                    .map(|line| {
                                        let (class, mark) = match line.kind {
                                            DotProgressKind::Done => ("chip dot-done", "済"),
                                            DotProgressKind::Open => ("chip", "残"),
                                        };
                                        view! {
                                            <li title=line.text.clone()>
                                                <span class=class>{mark}</span>
                                                {line.text.clone()}
                                            </li>
                                        }
                                    })
                                    .collect_view()}
                            </ul>
                            <span class="weak">{format!("{} の引き継ぎから", local_time(progress.at))}</span>
                        }
                        .into_any(),
                    })
                }}
            </div>
            <div class="dot-asks">
                <h2>"注意が要るもの"</h2>
                {move || {
                    report.data.with(|data| match data {
                        None => match report.error.get() {
                            Some(_) => view! { <p class="weak">"取れません"</p> }.into_any(),
                            None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                        },
                        Some(report) if report.attention.is_empty() => view! { <p class="weak">"ない"</p> }.into_any(),
                        Some(report) => {
                            let shown = u32::try_from(report.attention.len()).unwrap_or(u32::MAX);
                            let rest = report.attention_total.saturating_sub(shown);
                            view! {
                                <ul>
                                    {report
                                        .attention
                                        .iter()
                                        .map(|item| {
                                            let line = ask_line(shared, item);
                                            let title = line.clone();
                                            view! { <li title=title>{line}</li> }
                                        })
                                        .collect_view()}
                                </ul>
                                <span class="dot-more">
                                    {(rest > 0).then(|| view! { <span class="weak">{format!("ほか {rest} 件")}</span> })}
                                    <a href=route::ATTENTION_HREF>"判断待ちを開く"</a>
                                </span>
                            }
                            .into_any()
                        }
                    })
                }}
            </div>
        </section>
    }
}

/// dot の画面。会話だけを置く。チャンネルとスレッドの形では、会話を置き換える。
#[component]
pub fn DotPage(shared: Shared, project: ProjectId, pick: Pick) -> impl IntoView {
    let name = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
            })
        }
    });
    let deck = route::works_href(&project);
    // 右に Deck の画面の欄を開き、選んだ要素を会話の入力欄へ引用する。
    let quotes = Quotes::new();
    provide_context(quotes);
    // 欄は上の帯の照準のボタンから開く（#639）。押されたら、頼まれた画面を欄に開いて選び始める。
    // この画面にいる間に押されたときも同じ（欄を開いていれば、選ぶのだけを始める）。
    let pane_open = RwSignal::new(false);
    // 狭い幅では、会話と欄のどちらかを前に出す。
    let chat_front = RwSignal::new(true);
    let width = RwSignal::new(50_u32);
    let start = RwSignal::new(route::works_href(&project));
    effect(move |_| {
        if let Some(requested) = pick.take_request() {
            if !pane_open.get_untracked() {
                start.set(requested);
                pane_open.set(true);
            }
            pick.picking.set(true);
        }
    });
    // 欄を閉じたとき・画面を離れたときは、選ぶのを終える（照準のボタンの押した状態も戻す）。
    effect(move |_| {
        if !pane_open.get() {
            pick.picking.set(false);
        }
    });
    on_cleanup(move || {
        pick.picking.try_set(false);
    });
    effect(move |_| {
        if pane_open.get() {
            chat_front.set(false);
        } else {
            chat_front.set(true);
        }
    });
    view! {
        <PageHead>
            <BackLink href=deck.clone() label=Signal::derive(move || name.get().unwrap_or_default()) />
            <PageTitle>"bot"</PageTitle>
            <QuoteClose open=pane_open />
        </PageHead>
        <div
            class="dot-split"
            class:with-pane=move || pane_open.get()
            class:chat-front=move || chat_front.get()
        >
            <div class="dot-main">
                <Show when=move || pane_open.get()>
                    <button type="button" class="button quote-to-pane" on:click=click_fn(move |_| chat_front.set(false))>
                        "画面へ →"
                    </button>
                </Show>
                <DotChannel shared=shared project=project />
            </div>
            <Show when=move || pane_open.get()>
                <QuotePane
                    quotes=quotes
                    start=start.get_untracked()
                    width=width
                    show_chat=Callback::new(move |()| chat_front.set(true))
                    picking=pick.picking
                />
            </Show>
        </div>
    }
}

/// dot の印。二重丸（外の輪と中の点）で、dot の欄と入口に使う。
fn dot_icon() -> impl IntoView {
    view! {
        <svg class="glyph dot-glyph" viewBox="0 0 24 24" aria-hidden="true">
            <circle cx="12" cy="12" r="9" />
            <circle class="dot-core" cx="12" cy="12" r="4" />
        </svg>
    }
}
