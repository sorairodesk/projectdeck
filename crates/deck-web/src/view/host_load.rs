//! 「稼働状況」の画面。ホストごとの空き（サービスの PC と SSH で入れる端末。30秒ごと）と、サービスの PC の
//! CPU・メモリ・GPU・ディスク、Claude の5時間の利用枠、Deck が動かしているもの（セッション・CI・そのほか）の
//! 使用量（5秒ごと）と、費用の台帳（直近7日、開いたときと「取り直す」で取る）を出す。

use std::collections::HashMap;

use deck_api::{
    ClaudeAccountUsage, ClaudeUsage, HostCapacityList, HostStatus, ProjectId, Timestamp, TrackId,
};
use leptos::prelude::*;

use crate::claude_usage::{self, CurrentBlock, FinishedRow, ShareRow, ShareScope, UsageShares};
use crate::client;
use crate::cost_ledger::{self, LedgerTables};
use crate::host_load::{self, Bar, CapacityRow, JobRow, ResourceRow, Segment};
use crate::sync::Shared;
use crate::view::limit_resume::LimitResumePanel;
use crate::view::mcp_calls::McpCallsPanel;
use crate::view::mcp_scopes::McpScopesPanel;
use crate::view::mcp_servers::McpServersPanel;
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle};
use crate::view::poll::{Polled, poll};
use crate::view::run_tally::RunTallyPanel;
use crate::view::small::{Memo, click_fn, effect, memo};
use crate::view::time::utc_offset_secs;

/// 取り直す間隔（秒）。
const EVERY_SECS: u32 = 5;
/// ホストごとの空きを取り直す間隔（秒）。サービスは約1分ごとに測る。
const CAPACITY_EVERY_SECS: u32 = 30;

#[component]
pub fn LoadPage(shared: Shared) -> impl IntoView {
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    let polled: Polled<HostStatus> = poll(EVERY_SECS, saver, client::fetch_host_status);
    let Polled {
        loaded,
        again,
        clock,
        ..
    } = polled;
    let names = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.projects
                        .iter()
                        .map(|p| (p.id.clone(), p.name.clone()))
                        .collect::<HashMap<ProjectId, String>>()
                })
                .unwrap_or_default()
        })
    });
    let tracks = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.tracks
                        .iter()
                        .map(|card| (card.track.id.clone(), card.track.title.clone()))
                        .collect::<HashMap<TrackId, String>>()
                })
                .unwrap_or_default()
        })
    });
    // 5秒ごとに描き直しても、選んだ内訳の範囲を覚えておく。
    let scope = RwSignal::new(ShareScope::Current);
    let head = move || {
        loaded.data.with(|d| {
            d.as_ref().map(|status| {
                let host = status
                    .host_name
                    .clone()
                    .unwrap_or_else(|| status.host.0.clone());
                (
                    host,
                    host_load::clock(status.generated_at, utc_offset_secs()),
                )
            })
        })
    };

    view! {
        <div class="load-page">
            <PageHead>
                <PageTitle>"稼働状況"</PageTitle>
                <span class="load-updated">
                    {move || head().map(|(host, at)| view! {
                        <span class="load-host">{host}</span>
                        <span>"更新 "<b>{at}</b></span>
                    })}
                    <span class="weak">
                        {move || if saver.get() { "通信を抑えるモードでは自動で取り直しません" } else { "5秒ごと" }}
                    </span>
                    <button type="button" class="button" on:click=click_fn(move |_| again.update(|n| *n += 1))>"取り直す"</button>
                </span>
            </PageHead>
            <HostCapacityPanel saver names />
            {move || loaded.error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("稼働状況を読めません：{error}")}</Notice>
            })}
            {move || loaded.data.with(|d| d.as_ref().and_then(|s| s.note.clone())).map(|note| view! {
                <Notice kind=NoticeKind::Warn>{note}</Notice>
            })}
            {move || match loaded.data.get() {
                None => loaded.error.with(Option::is_none).then(|| view! { <Loading /> }).into_any(),
                Some(status) => {
                    let rows = host_load::resource_rows(&status);
                    let usage = status.claude_usage.clone();
                    let accounts = status.claude_accounts.clone();
                    let now = status.generated_at;
                    let projects = names.get();
                    let tracks = tracks.get();
                    view! {
                        <section class="load-panel" data-ui="load-resources">
                            {rows.into_iter().map(resource_row).collect_view()}
                            <Legend />
                        </section>
                        {usage.map(|usage| view! { <ClaudeUsagePanel usage accounts now scope tracks projects /> })}
                    }
                    .into_any()
                }
            }}
            <LimitResumePanel shared saver />
            // 費用の台帳は5秒ごとに描き直す欄の外に置き、開いたときと「取り直す」でだけ取る（#229）。
            <CostLedgerPanel again names />
            <RunTallyPanel again names />
            {move || loaded.data.get().map(|status| {
                let (running, queued) = status.job_counts();
                let jobs = names.with(|names| host_load::job_rows(&status, names, clock.get()));
                view! {
                    <section class="load-jobs" data-ui="load-jobs">
                        <div class="load-jobs-head">
                            <SectionTitle>"Deck が動かしているもの"</SectionTitle>
                            <span class="weak">{format!("動作中 {running}")}</span>
                            {(queued > 0).then(|| view! { <span class="weak">{format!("順番待ち {queued}")}</span> })}
                        </div>
                        <JobTable rows=jobs />
                    </section>
                }
            })}
            <McpCallsPanel />
            <McpScopesPanel />
            <McpServersPanel />
        </div>
    }
}

/// ホストごとの空き。ホストが1台（サービスの PC だけ）で企画の置き場もなければ出さない。
#[component]
fn HostCapacityPanel(saver: Memo<bool>, names: Memo<HashMap<ProjectId, String>>) -> impl IntoView {
    let polled: Polled<HostCapacityList> =
        poll(CAPACITY_EVERY_SECS, saver, client::fetch_host_capacity);
    let loaded = polled.loaded;
    move || {
        loaded.data.get().and_then(|list| {
            if list.hosts.len() < 2 && list.projects.is_empty() {
                return None;
            }
            let rows = host_load::capacity_rows(&list, utc_offset_secs());
            let pools = names.with(|names| host_load::pool_lines(&list, names));
            Some(view! {
                <section class="load-capacity" data-ui="load-capacity">
                    <SectionTitle>"ホストごとの空き"</SectionTitle>
                    <div class="load-table scroll-x" tabindex="0" role="region" aria-label="ホストごとの空きの表">
                        <table>
                            <thead>
                                <tr>
                                    <th>"ホスト"</th>
                                    <th>"CPU"</th>
                                    <th>"作業フォルダのディスク"</th>
                                    <th class="num">"作業"</th>
                                    <th>"CI"</th>
                                </tr>
                            </thead>
                            <tbody>{rows.into_iter().map(capacity_row).collect_view()}</tbody>
                        </table>
                    </div>
                    {(!pools.is_empty()).then(|| view! {
                        <div class="load-pools">
                            <span class="weak">"企画の置き場"</span>
                            {pools.into_iter().map(|line| view! { <span>{line}</span> }).collect_view()}
                        </div>
                    })}
                </section>
            })
        })
    }
}

fn capacity_row(row: CapacityRow) -> impl IntoView {
    let CapacityRow {
        key,
        name,
        service,
        stale,
        cpu,
        disk,
        mount,
        low_disk,
        work_sessions,
        runner,
        error,
    } = row;
    let unreachable = stale.is_some();
    view! {
        <tr class:load-unreachable=unreachable data-ui="load-capacity-host" data-ui-key=key>
            <td class="load-job-name">
                <b>{name}</b>
                {service.then(|| view! { <span class="badge">"サービスの PC"</span> })}
                {stale.map(|text| view! { <span class="load-stale" title=error>{text}</span> })}
            </td>
            <td>{cpu}</td>
            <td class:load-low=low_disk>
                {disk}
                {mount.map(|m| view! { <span class="weak load-mono">{m}</span> })}
            </td>
            <td class="num">{work_sessions}</td>
            <td>{runner}</td>
        </tr>
    }
}

fn resource_row(row: ResourceRow) -> impl IntoView {
    let ResourceRow {
        key,
        name,
        model,
        facts,
        bar,
        sub_bar,
        free,
        side,
    } = row;
    view! {
        <div class="load-row" data-ui="load-row" data-ui-key=key>
            <div class="load-meta">
                <div class="load-name">
                    <b>{name}</b>
                    {model.map(|m| view! { <span class="weak">{m}</span> })}
                </div>
                <div class="load-facts">
                    {facts
                        .into_iter()
                        .map(|(label, value)| view! {
                            <span>{label}" "<b class="load-value">{value}</b></span>
                        })
                        .collect_view()}
                </div>
            </div>
            <div class="load-bars">
                {bar_view(bar, "load-bar")}
                {sub_bar.map(|bar| bar_view(bar, "load-bar load-bar-sub"))}
            </div>
            <div class="load-free">
                <div><b class="load-big">{free.0}</b>" "<span class="load-of">{free.1}</span></div>
                {side.map(|text| view! { <div class="load-of">{text}</div> })}
            </div>
        </div>
    }
}

fn bar_view(bar: Bar, class: &'static str) -> impl IntoView {
    let over = bar.over;
    let label = bar.describe();
    view! {
        <div class=class class:load-over=over role="img" aria-label=label.clone() title=label>
            {bar
                .segments
                .into_iter()
                .map(|(segment, permille)| {
                    let width = format!("width: {}.{}%", permille / 10, permille % 10);
                    view! { <span class=segment.class() style=width></span> }
                })
                .collect_view()}
        </div>
    }
}

/// 棒の色の見方（#316）。色ごとに何を指すかを書き、空きと9割以上は色ではなく文で言う。
#[component]
fn Legend() -> impl IntoView {
    let item = |segment: Segment, text: &'static str| {
        view! { <span><i class=format!("load-swatch {}", segment.class())></i>{text}</span> }
    };
    view! {
        <div class="load-legend">
            {item(Segment::Deck, "Deck が使っている分")}
            {item(Segment::Others, "ほかのプログラムが使っている分")}
            {item(Segment::Used, "使っている分（内訳を分けないディスク・GPU の稼働率・プロセスの数）")}
        </div>
        <p class="hint load-legend-note">
            "棒の色のない残りが空きです。9割以上を使うと、棒の枠が赤くなります。棒にかざすと割合が出ます。"
        </p>
    }
}

/// Claude の5時間の利用枠（#99）。サービスの PC の Claude Code の記録から数えた分。
#[component]
fn ClaudeUsagePanel(
    usage: ClaudeUsage,
    /// アカウントごとの利用枠（#646）。アカウントを書いていなければ空で、今までの見た目のまま。
    accounts: Vec<ClaudeAccountUsage>,
    now: Timestamp,
    scope: RwSignal<ShareScope>,
    tracks: HashMap<TrackId, String>,
    projects: HashMap<ProjectId, String>,
) -> impl IntoView {
    let panel = claude_usage::usage_panel(&usage, now, utc_offset_secs());
    let accounts = claude_usage::account_rows(&accounts, utc_offset_secs());
    let has_current = usage
        .current
        .as_ref()
        .is_some_and(|block| block.breakdown.is_some());
    let shares = move || {
        // いまのブロックがなければ、直近3日を出す。
        let picked = if has_current {
            scope.get()
        } else {
            ShareScope::Range
        };
        claude_usage::usage_shares(&usage, picked, &tracks, &projects)
            .map(|shares| usage_shares(shares, has_current.then_some(scope)))
    };
    view! {
        <section class="load-panel load-usage" data-ui="load-claude-usage">
            <div class="load-jobs-head">
                <SectionTitle>"Claude の利用枠（5時間）"</SectionTitle>
                <span class="weak">"この PC で使った分"</span>
            </div>
            {(!accounts.is_empty()).then(|| usage_table(ACCOUNT_TABLE, accounts))}
            {panel.current.map(current_usage)}
            {panel.idle.map(|line| view! { <p class="weak">{line}</p> })}
            {(!panel.finished.is_empty()).then(|| usage_table(FINISHED_TABLE, panel.finished))}
            {shares}
            <p class="hint load-legend-note">
                "5時間の区切りは ccusage と同じ数え方です（最初に使った時刻の「時」から5時間）。"
                "数えるのはこの PC の Claude Code の分だけで、ほかの PC や claude.ai の分は入りません。"
                "上限の数は公開されていないので、直近3日の終わったブロックで最も多く使った量を目安にしています。"
                "見込みは、今の速さがブロックの終わりまで続いたときの量です。"
                "金額は API の単価に直した目安で、サブスクリプションで払う額ではありません。"
                "単価の分からないモデルの応答は金額に入れず、回数だけ出します。"
            </p>
        </section>
    }
}

fn current_usage(current: CurrentBlock) -> impl IntoView {
    let CurrentBlock {
        total,
        of,
        bar,
        facts,
        breakdown,
        warn,
    } = current;
    let width = |permille: u32| format!("width: {}.{}%", permille / 10, permille % 10);
    view! {
        <div class="load-row" data-ui="load-usage-current">
            <div class="load-meta">
                <div class="load-name"><b>"いまのブロック"</b></div>
                <div class="load-facts">
                    {facts
                        .into_iter()
                        .map(|(label, value)| view! {
                            <span>{label}" "<b class="load-value">{value}</b></span>
                        })
                        .collect_view()}
                </div>
            </div>
            <div class="load-bars">
                <div class="load-bar" class:load-over=warn role="img" aria-label=bar.label.clone() title=bar.label>
                    <span class="load-deck" style=width(bar.used)></span>
                    <span class="load-usage-ahead" style=width(bar.projected)></span>
                </div>
                <div class="load-facts">
                    {breakdown
                        .into_iter()
                        .map(|(label, value)| view! {
                            <span>{label}" "<b class="load-value">{value}</b></span>
                        })
                        .collect_view()}
                </div>
            </div>
            <div class="load-free">
                <div><b class="load-big">{total}</b></div>
                <div class="load-of">{of}</div>
            </div>
        </div>
        <div class="load-legend">
            <span><i class="load-swatch load-deck"></i>"使った分"</span>
            <span><i class="load-swatch load-usage-ahead"></i>"今の速さで終わりまでに増える分"</span>
        </div>
    }
}

/// 利用枠の表の見出し（読み上げの名前、`data-ui`、4つの列）。
type UsageTable = (&'static str, &'static str, [&'static str; 4]);

const FINISHED_TABLE: UsageTable = (
    "終わった5時間枠の表",
    "load-usage-finished",
    ["終わったブロック", "合計", "金額の目安", "応答"],
);

/// アカウントごとの今のブロック（#646）。枠はアカウントごとに別なので、合計しない。
const ACCOUNT_TABLE: UsageTable = (
    "アカウントごとの5時間枠の表",
    "load-usage-account",
    [
        "アカウントといまのブロック",
        "合計",
        "金額の目安",
        "終わりの見込み",
    ],
);

fn usage_table((label, ui, heads): UsageTable, rows: Vec<FinishedRow>) -> impl IntoView {
    let [first, total, cost, last] = heads;
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label=label>
            <table>
                <thead>
                    <tr>
                        <th>{first}</th>
                        <th class="num">{total}</th>
                        <th class="num">{cost}</th>
                        <th class="num">{last}</th>
                    </tr>
                </thead>
                <tbody>
                    {rows
                        .into_iter()
                        .map(|row| view! {
                            <tr data-ui=ui data-ui-key=row.key>
                                <td>
                                    {row.window}
                                    {row.largest.then(|| view! { <span class="badge">"目安"</span> })}
                                </td>
                                <td class="num">{row.total}</td>
                                <td class="num">{row.cost}</td>
                                <td class="num">{row.requests}</td>
                            </tr>
                        })
                        .collect_view()}
                </tbody>
            </table>
        </div>
    }
}

/// 費用の台帳（#229 の②）。Deck が動かしたセッションの直近7日の費用を、企画・Track・実行役ごとに出す。
/// 読めなければ（古いサービスなど）何も出さない。
#[component]
fn CostLedgerPanel(again: RwSignal<u32>, names: Memo<HashMap<ProjectId, String>>) -> impl IntoView {
    let ledger = RwSignal::new(None::<deck_api::CostLedger>);
    effect(move |_| {
        again.track();
        leptos::task::spawn_local(async move {
            if let Ok(fresh) = client::fetch_cost_ledger().await {
                ledger.try_set(Some(fresh));
            }
        });
    });
    let tables = move || {
        ledger.with(|l| {
            l.as_ref().map(|l| {
                names.with(|names| cost_ledger::ledger_tables(l, names, utc_offset_secs()))
            })
        })
    };
    move || {
        tables().map(|tables| view! {
        <section class="load-panel load-usage" data-ui="load-cost-ledger">
            {match tables {
                Some(tables) => ledger_view(tables).into_any(),
                None => view! {
                    <div class="load-jobs-head">
                        <SectionTitle>"費用の台帳"</SectionTitle>
                    </div>
                    <p class="weak">"直近7日に Deck が動かしたセッションの費用はありません。"</p>
                }
                .into_any(),
            }}
        </section>
    })
    }
}

fn ledger_view(tables: LedgerTables) -> impl IntoView {
    let LedgerTables {
        period,
        total,
        by_project,
        by_track,
        by_executor,
    } = tables;
    view! {
        <div class="load-jobs-head">
            <SectionTitle>"費用の台帳"</SectionTitle>
            <span class="weak">{period}</span>
            <span class="weak">{total}</span>
        </div>
        <div class="load-usage-share-tables">
            {share_table("企画", "ターン", "ledger-project", by_project)}
            {share_table("Track", "ターン", "ledger-track", by_track)}
            {share_table("実行役", "ターン", "ledger-executor", by_executor)}
        </div>
        <p class="hint load-legend-note">
            "Deck が動かしたセッションのターンを、企画・Track・実行役（役割とモデル）ごとに数えた目安です。"
            "金額は API の単価に直したもので、請求額とは一致しません。Track に紐づかないセッションは Track の表に入りません。"
        </p>
    }
}

/// 内訳。`scope` はいまのブロックがあるときだけ渡し、範囲を選べるようにする。
fn usage_shares(shares: UsageShares, scope: Option<RwSignal<ShareScope>>) -> impl IntoView {
    let UsageShares {
        total,
        by_track,
        by_session,
        by_model,
    } = shares;
    view! {
        <div class="load-usage-shares" data-ui="load-usage-shares">
            <div class="load-jobs-head">
                <SectionTitle>"使った量の内訳"</SectionTitle>
                {scope.map(scope_tabs)}
                <span class="weak">{total}</span>
            </div>
            <div class="load-usage-share-tables">
                {share_table("Track", "track", "応答", by_track)}
                {share_table("セッション", "session", "応答", by_session)}
                {share_table("モデル", "model", "応答", by_model)}
            </div>
        </div>
    }
}

/// 内訳の範囲を選ぶ。
fn scope_tabs(scope: RwSignal<ShareScope>) -> impl IntoView {
    let tab = move |value: ShareScope, label: &'static str| {
        let on = move || scope.get() == value;
        view! {
            <button
                type="button"
                class="tab"
                class:on=on
                aria-pressed=move || on().to_string()
                on:click=click_fn(move |_| scope.set(value))
            >
                {label}
            </button>
        }
    };
    view! {
        <div class="tabs" data-ui="load-usage-scope">
            {tab(ShareScope::Current, "いまのブロック")}
            {tab(ShareScope::Range, "直近3日")}
        </div>
    }
}

/// 内訳の表。`count` は回数の列の見出し（「応答」「ターン」）。費用の台帳（#229）も同じ表で出す。
fn share_table(
    title: &'static str,
    count: &'static str,
    ui: &'static str,
    rows: Vec<ShareRow>,
) -> impl IntoView {
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label=format!("使った量の内訳（{title}）") data-ui="load-usage-share" data-ui-key=ui>
            <table>
                <thead>
                    <tr>
                        <th>{title}</th>
                        <th class="num">"金額の目安"</th>
                        <th class="num">"トークン"</th>
                        <th class="num">{count}</th>
                    </tr>
                </thead>
                <tbody>
                    {rows
                        .into_iter()
                        .map(|row| {
                            let width = format!("width: {}.{}%", row.share / 10, row.share % 10);
                            view! {
                                <tr class:weak=row.muted data-ui="load-usage-share-row" data-ui-key=row.key>
                                    <td class="load-job-name">
                                        <span>{row.label}</span>
                                        {row.sub.map(|sub| view! { <span class="weak">{sub}</span> })}
                                        <span class="load-share-bar" aria-hidden="true">
                                            <span style=width></span>
                                        </span>
                                    </td>
                                    <td class="num">{row.cost}</td>
                                    <td class="num">{row.tokens}</td>
                                    <td class="num">{row.requests}</td>
                                </tr>
                            }
                        })
                        .collect_view()}
                </tbody>
            </table>
        </div>
    }
}

#[component]
fn JobTable(rows: Vec<JobRow>) -> impl IntoView {
    if rows.is_empty() {
        return view! { <p class="weak">"Deck が動かしているものはありません。"</p> }.into_any();
    }
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label="Deck が動かしているものの表">
            <table>
                <thead>
                    <tr>
                        <th>"状態"</th>
                        <th>"種類"</th>
                        <th>"名前"</th>
                        <th class="num">"CPU（コア）"</th>
                        <th class="num">"メモリ GB"</th>
                        <th class="num">"VRAM GB"</th>
                        <th class="num">"プロセス"</th>
                        <th class="num">"時間"</th>
                        <th>"重いコマンド"</th>
                        <th class="num">"pid"</th>
                    </tr>
                </thead>
                <tbody>
                    {rows.into_iter().map(job_row).collect_view()}
                </tbody>
            </table>
        </div>
    }
    .into_any()
}

fn job_row(row: JobRow) -> impl IntoView {
    let JobRow {
        key,
        state,
        state_text,
        kind_text,
        label,
        href,
        project,
        remote,
        cpu,
        memory,
        gpu,
        processes,
        elapsed,
        busiest,
        pid,
    } = row;
    let name = match href {
        Some(href) => view! { <a href=href>{label}</a> }.into_any(),
        None => view! { <span>{label}</span> }.into_any(),
    };
    view! {
        <tr class=state.class() data-ui="load-job" data-ui-key=key>
            <td class="load-state">{state_text}</td>
            <td><span class="badge">{kind_text}</span></td>
            <td class="load-job-name">
                {name}
                {project.map(|p| view! { <span class="weak">{p}</span> })}
                {remote.map(|h| view! { <span class="weak">{format!("{h} で動作")}</span> })}
            </td>
            <td class="num">{cpu}</td>
            <td class="num">{memory}</td>
            <td class="num">{gpu}</td>
            <td class="num">{processes}</td>
            <td class="num">{elapsed}</td>
            <td class="load-mono">{busiest.unwrap_or_else(|| "—".to_owned())}</td>
            <td class="num load-mono">{pid}</td>
        </tr>
    }
}
