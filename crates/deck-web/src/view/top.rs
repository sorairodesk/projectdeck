//! どの画面にも出す右上の道具（要素を選ぶ部品、企画の設定の歯車、取り直す）と、本文の上の知らせ。
//! 企画へは左の欄（スマホ幅では下のタブの Deck）から移る。全体の画面と通信の設定は、
//! 決めた画面の形のとおり左の欄の「その他」に置く（view/nav.rs）。

use std::collections::HashSet;

use deck_api::{FetchState, StateSnapshot};
use leptos::prelude::*;

use crate::base::Connection;
use crate::cards;
use crate::client;
use crate::deck;
use crate::route::{self, Page};
use crate::sync::Shared;
use crate::view::bot_control::BotControlButton;
use crate::view::icons::settings_icon;
use crate::view::overnight::OvernightButton;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::pick::{Pick, PickButton};
use crate::view::small::{For, Show, click_fn, effect, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};

/// 更新の操作の状態。上のバーと知らせの両方から読むので、画面の外で1つだけ持つ。
#[derive(Clone, Copy)]
pub struct Refresh {
    pub running: RwSignal<bool>,
    pub error: RwSignal<Option<String>>,
    /// 取り直さなかったときの、サービスの説明。
    pub skipped: RwSignal<Option<String>>,
}

impl Refresh {
    pub fn new() -> Self {
        Self {
            running: RwSignal::new(false),
            error: RwSignal::new(None),
            skipped: RwSignal::new(None),
        }
    }

    /// GitHub の取り直しをサービスに頼む。変わった内容は出来事のストリームで届く。
    /// 取得の失敗は、応答の状態を手元に当てて取得元の知らせに出す。
    fn start(self, snapshot: RwSignal<Option<StateSnapshot>>) {
        if self.running.get_untracked() {
            return;
        }
        self.running.set(true);
        self.skipped.set(None);
        spawn_local(async move {
            match client::refresh_sources().await {
                Ok(status) => {
                    self.error.set(None);
                    // 取得できた状態の説明は、取り直さなかったことだけ。失敗は取得元の知らせに出る。
                    if status.state == FetchState::Ok {
                        self.skipped.set(status.message.clone());
                    }
                    snapshot.update(|s| {
                        if let Some(s) = s {
                            deck::put_source(s, status);
                        }
                    });
                }
                Err(error) => self.error.set(Some(error.to_string())),
            }
            self.running.set(false);
        });
    }
}

/// 循環する矢印（更新）。Feather の refresh-cw と同じ線画。
fn refresh_icon() -> impl IntoView {
    view! {
        <svg class="glyph" viewBox="0 0 24 24" aria-hidden="true">
            <polyline points="23 4 23 10 17 10" />
            <polyline points="1 20 1 14 7 14" />
            <path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15" />
        </svg>
    }
}

/// 右上の道具。照準（UI pick）と取り直す。歯車のメニューの中身は左の欄の「その他」へ移した。
/// 企画の画面では、その企画の設定への歯車も置く（どの画面からも企画の設定へ2回で行ける。#350）。
/// 取り直すは記号だけだと何のボタンか分からないので、名前を添える（#311）。
#[component]
pub fn TopBar(shared: Shared, refresh: Refresh, pick: Pick, page: Signal<Page>) -> impl IntoView {
    let Shared {
        snapshot,
        connection,
        ..
    } = shared;
    let fetching = move || refresh.running.get() || connection.get() == Connection::Connecting;
    let project = memo(move |_| page.with(|p| p.project().cloned()));
    let on_settings = move || page.with(|p| matches!(p, Page::ProjectSettings(_)));
    view! {
        <header class="top" data-ui="top-bar">
            <div class="top-end">
                {move || matches!(connection.get(), Connection::Offline(_)).then(|| {
                    view! {
                        <button
                            type="button"
                            class="link-state offline"
                            title="今すぐつなぐ"
                            on:click=click_fn(move |_| shared.connect_now.update(|n| *n = n.wrapping_add(1)))
                        >
                            "オフライン"
                        </button>
                    }
                })}
                <Show when=fetching>
                    <span class="spinner" role="progressbar" aria-label="取得中"></span>
                </Show>
                <BotControlButton />
                <OvernightButton />
                <PickButton pick=pick />
                {move || project.get().map(|project| view! {
                    <a
                        class="button icon-button top-settings"
                        class:on=on_settings
                        href=route::settings_href(&project)
                        title="企画の設定"
                        aria-label="企画の設定"
                        aria-current=move || on_settings().then_some("page")
                        data-ui="top-settings"
                    >
                        {settings_icon()}
                    </a>
                })}
                <button
                    type="button"
                    class="top-refresh"
                    title="GitHub から企画・Issue・PR を取り直す"
                    on:click=click_fn(move |_| refresh.start(snapshot))
                    disabled=move || refresh.running.get()
                    data-ui="top-refresh"
                >
                    {refresh_icon()}
                    <span class="top-refresh-label">"取り直す"</span>
                </button>
            </div>
        </header>
    }
}

/// 本文の上の知らせ。オフラインと GitHub Projects への書き込みの停止（琥珀）、取得の失敗と
/// 取得元ごとの失敗（赤）、取り直さなかったこと。
#[component]
pub fn Notices(shared: Shared, refresh: Refresh) -> impl IntoView {
    let Shared {
        snapshot,
        cached,
        connection,
        retry_in,
        connect_now,
        ..
    } = shared;
    // 前回保存した状態を出していて、まだつながっていない（つながらずにオフラインになったら下の知らせに任せる）。
    let from_cache = move || {
        (cached.get() && connection.get() == Connection::Connecting)
            .then(|| {
                snapshot.with(|s| {
                    s.as_ref().map(|s| {
                        format!(
                            "前回 {} の状態を表示しています。つないでいます。",
                            cards::clock(s.generated_at, now(), utc_offset_secs())
                        )
                    })
                })
            })
            .flatten()
            .map(|text| view! { <p class="notice" role="status">{text}</p> })
    };
    let offline = move || match connection.get() {
        Connection::Offline(reason) => {
            let shown = snapshot.with(|s| match s {
                Some(s) => format!(
                    "{} に取得した内容を表示しています。",
                    cards::clock(s.generated_at, now(), utc_offset_secs())
                ),
                None => "まだ何も取得できていません。".to_owned(),
            });
            Some(view! {
                <Notice kind=NoticeKind::Warn title=reason>
                    {format!("オフライン：サービスに届きません。{shown}")}
                    {move || retry_in.get().map(|n| format!("{n}秒後にもう一度つなぎます。"))}
                    <button
                        type="button"
                        class="notice-action"
                        on:click=click_fn(move |_| connect_now.update(|n| *n = n.wrapping_add(1)))
                    >
                        "今すぐつなぐ"
                    </button>
                </Notice>
            })
        }
        _ => None,
    };
    let failures = memo(move |_| {
        snapshot.with(|s| {
            s.as_ref()
                .map(|s| cards::source_failures(s, now(), utc_offset_secs()))
                .unwrap_or_default()
        })
    });
    let held = memo(move |_| snapshot.with(|s| s.as_ref().and_then(cards::held_writes)));
    // 閉じた取得元の失敗の鍵。ページを開き直すと、まだ失敗していれば帯をもう一度出す。
    let closed = RwSignal::new(HashSet::<&'static str>::new());
    // 失敗でなくなった取得元は忘れる。いったん直ってまた失敗したら、帯をもう一度出す。
    effect(move |_| {
        let failing: HashSet<&'static str> = failures.with(|f| f.iter().map(|f| f.key).collect());
        if closed.with_untracked(|c| c.iter().any(|k| !failing.contains(k))) {
            closed.update(|c| c.retain(|k| failing.contains(k)));
        }
    });
    view! {
        {from_cache}
        {offline}
        {move || {
            refresh.skipped.get().map(|text| {
                view! { <p class="notice" role="status">{text}</p> }
            })
        }}
        {move || {
            held.get()
                .map(|text| view! { <Notice kind=NoticeKind::Warn>{text}</Notice> })
        }}
        {move || {
            refresh.error.get().map(|error| {
                view! {
                    <div class="notice notice-error notice-stack" role="alert">
                        <p>"取り直しを頼めませんでした。少し待ってからもう一度押してください。"</p>
                        <details>
                            <summary>"詳しく"</summary>
                            <p>{error}</p>
                        </details>
                    </div>
                }
            })
        }}
        <For
            each=move || failures.get()
            key=|failure| (failure.key, failure.text.clone(), failure.detail.clone())
            let:failure
        >
            <SourceFailureNotice failure=failure closed=closed />
        </For>
    }
}

/// 取得元の失敗の帯。閉じると、どの取得元が失敗しているかだけを1行で残す（どの画面でも上を占めないように）。
/// 失敗が続くあいだは閉じたままにし、いったん直ってまた失敗したら開き直す（#310）。
#[component]
fn SourceFailureNotice(
    failure: cards::SourceFailure,
    closed: RwSignal<HashSet<&'static str>>,
) -> impl IntoView {
    let cards::SourceFailure {
        key,
        name,
        text,
        remedy,
        detail,
    } = failure;
    let is_closed = move || closed.with(|c| c.contains(key));
    view! {
        <Show
            when=is_closed
            fallback=move || {
                let detail = detail.clone();
                view! {
                    <div class="notice notice-error notice-stack" role="alert" data-ui="source-failure">
                        <p>
                            {text.clone()}
                            <button
                                type="button"
                                class="notice-action"
                                on:click=click_fn(move |_| closed.update(|c| { c.insert(key); }))
                            >
                                "閉じる"
                            </button>
                        </p>
                        <p>{remedy}</p>
                        {detail.map(|detail| view! {
                            <details>
                                <summary>"詳しく"</summary>
                                <p>{detail}</p>
                            </details>
                        })}
                    </div>
                }
            }
        >
            <p class="notice notice-error" data-ui="source-failure-closed">
                {format!("{name}に失敗しています。")}
                <button
                    type="button"
                    class="notice-action"
                    on:click=click_fn(move |_| closed.update(|c| { c.remove(key); }))
                >
                    "開く"
                </button>
            </p>
        </Show>
    }
}
