//! 実行の記録（トレース、#523）。セッションの画面の「実行の記録」と、Agent の画面の
//! 「遅い・失敗した・止まったままの呼び出し」。並べ方と文は [`crate::trace`]。
//!
//! 記録は Deck が起動したセッションにだけある。見ているだけのセッションでは何も出さない。

use std::collections::HashMap;

use deck_api::{ProjectId, SessionId, StateSnapshot, TraceList};
use leptos::prelude::*;

use crate::browser;
use crate::client;
use crate::subagents::{self, AgentNode};
use crate::trace::{self, SpanFilter, SpanRow, TraceRow, TurnView};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};

/// 1回に読むターンの数。
const TURNS: u32 = 20;

/// 金額の目安（#98）の説明。どちらへずれるかの詳しい理由は、計算する側
/// （`deck-service/src/host_status/claude_usage/trace_cost.rs`）に書いてある。
const COST_HINT: &str = "「約$」の金額は、記録のモデルとトークン数を API の単価に直した目安で、サブスクリプションで払う額ではありません。ターンの金額は、中で呼んだサブエージェントの分を含みます。サブエージェントの分は、出力のほとんどと最後の返事が Claude Code から届かないので、実際の額よりかなり低く出ます。サブエージェントを呼んだターンの金額も、その分だけ低くなります。会話の圧縮にかかった分は入りません。古い記録と、まだ動いている呼び出しは、本体の分も低く出ます。単価の分からないモデルの分は足さず、「一部不明」と出します。";

/// セッションの画面の「実行の記録」。`shown` が真になるたびに取り直す（隠れている間に進んだ分を映す）。
#[component]
pub fn SessionTraceView(
    session: StoredValue<SessionId>,
    #[prop(into)] shown: Signal<bool>,
    /// サブエージェントを呼んだツールの ID ごとの説明（会話に残っている分。[`subagents::labels`]）。
    /// ないときは、呼んだツールの名前で出す（スレッドの会話から開くときなど）。
    #[prop(optional)]
    labels: Option<Signal<HashMap<String, String>>>,
) -> impl IntoView {
    let list = RwSignal::new(None::<TraceList>);
    let error = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    let load = move || {
        if loading.try_get_untracked() != Some(false) {
            return;
        }
        let Some(id) = session.try_get_value() else {
            return;
        };
        loading.try_set(true);
        spawn_local(async move {
            match client::fetch_session_traces(&id, TURNS).await {
                Ok(found) => {
                    list.try_set(Some(found));
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("実行の記録を取得できません：{failure}")));
                }
            }
            loading.try_set(false);
        });
    };
    effect(move |_| {
        if shown.get() {
            load();
        }
    });
    let turns = memo(move |_| {
        list.with(|l| {
            l.as_ref().map(|l| {
                trace::turns(
                    &l.spans,
                    l.llm_cost_micro_usd.as_ref(),
                    browser::now_ms() as i64,
                    now(),
                    utc_offset_secs(),
                )
            })
        })
    });
    let agents = memo(move |_| {
        let labels = labels.map(|l| l.get()).unwrap_or_default();
        list.with(|l| {
            l.as_ref()
                .map(|l| {
                    subagents::tree(
                        &l.spans,
                        l.llm_cost_micro_usd.as_ref(),
                        &labels,
                        browser::now_ms() as i64,
                    )
                })
                .unwrap_or_default()
        })
    });
    // 金額の説明は、金額が届いたとき（前の版のサービスでないとき）だけ出す。
    let has_costs =
        memo(move |_| list.with(|l| l.as_ref().is_some_and(|l| l.llm_cost_micro_usd.is_some())));
    view! {
        <div class="trace-view" data-ui="session-trace">
            <div class="trace-head">
                <p class="hint">
                    "ターンごとに、LLM の呼び出しとツールの実行を、かかった長さの横棒で並べます。サブエージェントの呼び出しは、呼んだツールの下に出ます。権限の確認で待った分は、棒の中の薄い部分です。Claude Code から細かい記録が届いた呼び出しには、最初の応答までの時間、再試行の回数、失敗の種類、待ちと実際に動いた長さの内訳も出します。"
                    {move || has_costs.get().then_some(COST_HINT)}
                </p>
                <button type="button" disabled=move || loading.get() on:click=click_fn(move |_| load())>
                    "取り直す"
                </button>
            </div>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || {
                let rows = agents.get();
                (!rows.is_empty())
                    .then(|| {
                        view! {
                            <section class="agent-tree" data-ui="agent-tree" aria-label="サブエージェント">
                                <h3 class="agent-tree-title">"サブエージェント"</h3>
                                <p class="hint">
                                    "読み込んだターンの中で、どのエージェントがどのサブエージェントを呼んだか。数はそれぞれ自身の呼び出しだけで、中で呼んだサブエージェントの分は含みません。"
                                </p>
                                <ul class="agent-tree-rows">
                                    {rows.into_iter().map(agent_view).collect_view()}
                                </ul>
                            </section>
                        }
                    })
            }}
            {move || match turns.get() {
                None => view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                }
                .into_any(),
                Some(turns) if turns.is_empty() => view! {
                    <p class="weak">"実行の記録はまだありません。Deck が起動したセッションのターンから記録します。"</p>
                }
                .into_any(),
                Some(turns) => view! {
                    <ol class="trace-turns">{turns.into_iter().map(turn_view).collect_view()}</ol>
                }
                .into_any(),
            }}
        </div>
    }
}

fn agent_view(node: AgentNode) -> impl IntoView {
    let AgentNode {
        key,
        depth,
        label,
        state,
        usage,
        tools,
    } = node;
    let class = state.as_ref().map_or("agent-main", |s| s.class);
    view! {
        <li
            class=format!("agent-node {class}")
            style=format!("--trace-depth: {depth}")
            data-ui="agent-node"
            data-ui-key=key
        >
            <div class="trace-label">
                <span class="agent-name">{label}</span>
                {state.map(|s| {
                    view! {
                        <span class="trace-duration">{s.duration}</span>
                        <span class="trace-status">{s.status}</span>
                    }
                })}
            </div>
            <p class="trace-detail">{usage}</p>
            {tools.map(|t| view! { <p class="trace-detail agent-tools">{format!("道具：{t}")}</p> })}
        </li>
    }
}

fn turn_view(turn: TurnView) -> impl IntoView {
    let TurnView {
        key,
        title,
        class,
        rows,
    } = turn;
    view! {
        <li class=format!("trace-turn {class}") data-ui="trace-turn" data-ui-key=key>
            <p class="trace-turn-title">{title}</p>
            <ul class="trace-rows">{rows.into_iter().map(row_view).collect_view()}</ul>
        </li>
    }
}

fn row_view(row: TraceRow) -> impl IntoView {
    let TraceRow {
        key,
        depth,
        kind,
        name,
        class,
        status,
        left,
        width,
        wait,
        duration,
        detail,
        more,
    } = row;
    let indent = format!("--trace-depth: {depth}");
    let bar = format!("left: {left:.2}%; width: {width:.2}%");
    let waited = format!("width: {wait:.2}%");
    view! {
        <li class=format!("trace-row {class}") style=indent data-ui="trace-row" data-ui-key=key>
            <div class="trace-label">
                <span class="trace-kind">{kind}</span>
                <span class="trace-name">{name}</span>
                <span class="trace-duration">{duration}</span>
                <span class="trace-status">{status}</span>
            </div>
            <div class="trace-track" aria-hidden="true">
                <div class="trace-bar" style=bar>
                    {(wait > 0.0).then(|| view! { <div class="trace-wait" style=waited.clone()></div> })}
                </div>
            </div>
            {detail.map(|text| view! { <p class="trace-detail">{text}</p> })}
            {more
                .into_iter()
                .map(|text| view! { <p class="trace-detail" data-ui="trace-more">{text}</p> })
                .collect_view()}
        </li>
    }
}

/// Agent の画面の「遅い・失敗した・止まったままの呼び出し」。開いたときに読み、絞り方や企画を
/// 替えたら読み直す。
#[component]
pub fn SlowCallsView(snapshot: RwSignal<Option<StateSnapshot>>) -> impl IntoView {
    let open = RwSignal::new(false);
    let filter = RwSignal::new(SpanFilter::Slow);
    let project = RwSignal::new(None::<ProjectId>);
    let list = RwSignal::new(None::<TraceList>);
    let error = RwSignal::new(None::<String>);
    // 読み込みの番号。古い問い合わせの答えが新しいものを上書きしないようにする。
    let serial = StoredValue::new(0u64);
    let load = move || {
        let query = filter.get_untracked().query(project.get_untracked());
        let Some(mine) = serial.try_update_value(|n| {
            *n += 1;
            *n
        }) else {
            return;
        };
        list.try_set(None);
        spawn_local(async move {
            let result = client::fetch_trace_spans(&query).await;
            if serial.try_get_value() != Some(mine) {
                return;
            }
            match result {
                Ok(found) => {
                    list.try_set(Some(found));
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("呼び出しの一覧を取得できません：{failure}")));
                }
            }
        });
    };
    effect(move |_| {
        filter.track();
        project.track();
        if open.get() {
            load();
        }
    });
    let projects = memo(move |_| {
        snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.projects
                        .iter()
                        .map(|p| (p.id.clone(), p.name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let rows = memo(move |_| {
        list.with(|l| {
            l.as_ref().map(|l| {
                snapshot.with(|s| {
                    let name = |id: &SessionId| {
                        s.as_ref()
                            .and_then(|s| s.sessions.iter().find(|x| &x.id == id))
                            .and_then(|x| x.name.clone())
                            .unwrap_or_else(|| "セッション".to_owned())
                    };
                    trace::span_rows(
                        &l.spans,
                        &name,
                        browser::now_ms() as i64,
                        now(),
                        utc_offset_secs(),
                    )
                })
            })
        })
    });
    let on_project = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        project.set((!value.is_empty()).then_some(ProjectId(value)));
    };
    view! {
        <details
            class="fold slow-calls"
            data-ui="slow-calls"
            on:toggle=move |ev| {
                let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
                open.set(details.has_attribute("open"));
            }
        >
            <summary>"遅い・失敗した・止まったままの呼び出し"</summary>
            <div class="slow-calls-body">
                <div class="slow-calls-filters">
                    <div class="tabs" role="group" aria-label="絞り方">
                        {SpanFilter::ALL
                            .into_iter()
                            .map(|f| view! {
                                <button
                                    type="button"
                                    class="tab"
                                    class:on=move || filter.get() == f
                                    aria-pressed=move || (filter.get() == f).to_string()
                                    on:click=click_fn(move |_| filter.set(f))
                                >
                                    {f.label()}
                                </button>
                            })
                            .collect_view()}
                    </div>
                    <label class="slow-calls-project">
                        "企画"
                        <select on:change=change_fn(on_project)>
                            <option value="" selected=move || project.with(Option::is_none)>"すべて"</option>
                            {move || projects
                                .get()
                                .into_iter()
                                .map(|(id, name)| {
                                    let value = id.0.clone();
                                    let picked = id.clone();
                                    view! {
                                        <option
                                            value=value
                                            selected=move || project.with(|p| p.as_ref() == Some(&picked))
                                        >
                                            {name}
                                        </option>
                                    }
                                })
                                .collect_view()}
                        </select>
                    </label>
                </div>
                {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
                {move || match rows.get() {
                    None if error.with(Option::is_some) => ().into_any(),
                    None => view! {
                        <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                    }
                    .into_any(),
                    Some(rows) if rows.is_empty() => {
                        view! { <p class="weak">"当てはまる呼び出しはありません（直近の7日）。"</p> }.into_any()
                    }
                    Some(rows) => view! {
                        <ul class="pick-lines">{rows.into_iter().map(span_row).collect_view()}</ul>
                    }
                    .into_any(),
                }}
            </div>
        </details>
    }
}

fn span_row(row: SpanRow) -> impl IntoView {
    let SpanRow {
        key,
        href,
        what,
        session,
        class,
        status,
        duration,
        meta,
    } = row;
    view! {
        <li>
            <a class=format!("plate slow-call {class}") href=href data-ui="slow-call" data-ui-key=key>
                <span class="work-row">
                    <span class="pick-title">{what}</span>
                    <span class="trace-duration">{duration}</span>
                    <span class="badge">{status}</span>
                </span>
                <span class="meta">{format!("{session}・{meta}")}</span>
            </a>
        </li>
    }
}
