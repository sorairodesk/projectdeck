//! 「稼働状況」の「利用枠が切れて止まった会話」（#1223）。枠が戻ったら自動で続けるかの全体の設定と、止まった会話の
//! 一覧を出し、会話ごとに自動の続きをやめられる。

use std::future::Future;

use deck_api::{LimitResumeList, LimitStopped, LimitWaiting};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::limit_resume;
use crate::route;
use crate::sync::Shared;
use crate::view::parts::SectionTitle;
use crate::view::poll::{Polled, poll};
use crate::view::small::{Memo, click_fn, memo, spawn_local};
use crate::view::time::local_time;

/// 取り直す間隔（秒）。
const EVERY_SECS: u32 = 30;

#[derive(Clone, Copy)]
struct Panel {
    polled: Polled<LimitResumeList>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl Panel {
    /// 書いて、済んだら一覧を取り直す。
    fn run(self, write: impl Future<Output = Result<LimitResumeList, ClientError>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        spawn_local(async move {
            let failure = write.await.err();
            self.error
                .try_set(failure.map(|failure| format!("変えられませんでした：{failure}")));
            self.busy.try_set(false);
            self.polled.again.try_update(|n| *n += 1);
        });
    }
}

#[component]
pub fn LimitResumePanel(shared: Shared, saver: Memo<bool>) -> impl IntoView {
    let panel = Panel {
        polled: poll(EVERY_SECS, saver, client::fetch_limit_resume),
        busy: RwSignal::new(false),
        error: RwSignal::new(None),
    };
    let loaded = panel.polled.loaded;
    let waits = memo(move |_| {
        shared
            .snapshot
            .with(|s| s.as_ref().map(|s| s.limit_waits.clone()))
            .unwrap_or_default()
    });
    let failure = move || {
        let read = || loaded.error.get();
        let read = || read().map(|error| format!("一覧を取得できません：{error}"));
        panel.error.get().or_else(read)
    };
    view! {
        <section class="card load-mcp-servers" aria-label="利用枠が切れて止まった会話" data-ui="limit-resume">
            <SectionTitle>"利用枠が切れて止まった会話"</SectionTitle>
            <p class="hint">
                "Claude の利用枠が切れて途中で止まった作業と bot は、枠が戻る時刻のあとに、同じ会話で少しずつ続けます。止まってから24時間を過ぎたものは、自動では続けません。"
            </p>
            {move || failure().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
            {move || loaded.data.get().map(|list| {
                let enabled = list.enabled;
                let empty = list.stops.is_empty();
                view! {
                    <div class="actions">
                        <span>{if enabled { "自動で続ける：入" } else { "自動で続ける：切" }}</span>
                        <button
                            type="button"
                            disabled=move || panel.busy.get()
                            on:click=click_fn(move |_| panel.run(client::set_limit_resume(!enabled)))
                        >
                            {if enabled { "自動で続けるのをやめる" } else { "自動で続ける" }}
                        </button>
                    </div>
                    {empty.then(|| view! { <p class="hint">"止まっている会話はありません。"</p> })}
                    <ul class="mcp-server-list">
                        {list.stops.into_iter().map(|stop| row(panel, waits, stop)).collect_view()}
                    </ul>
                }
            })}
        </section>
    }
}

fn row(panel: Panel, waits: Memo<Vec<LimitWaiting>>, stop: LimitStopped) -> impl IntoView {
    let session = stop.session.clone();
    let hold = {
        let id = stop.session.clone();
        move || waits.with(|waits| waits.iter().find(|w| w.session == id)?.hold)
    };
    let (title, label) = (
        limit_resume::title(&stop),
        limit_resume::remove_label(stop.state),
    );
    let (href, since) = (route::session_href(&stop.session), stop.stopped_at);
    view! {
        <li class="mcp-server">
            <div class="mcp-server-head">
                <a href=href>{title}</a>
                <span class="hint">{format!("{} に停止", local_time(since))}</span>
            </div>
            <span>{move || limit_resume::state_text(&stop, hold(), local_time)}</span>
            {label.map(|label| view! {
                <div class="actions">
                    <button
                        type="button"
                        disabled=move || panel.busy.get()
                        on:click=click_fn(move |_| panel.run(client::cancel_limit_resume(session.clone())))
                    >
                        {label}
                    </button>
                </div>
            })}
        </li>
    }
}
