//! 検索の質の画面（#218）。場所ごとの検索の数・0件率・開いた率・開いた順位を、その前の同じ日数と
//! 比べて出し、0件だった語と開かれなかった語を並べる。比べ方は [`crate::search_stats`]。
//! 開いたときと、日数を変えたとき・「読み直す」を押したときに取る。

use crate::view::small::{change_fn, click_fn, effect, spawn_local};
use deck_api::{SearchQueryCount, SearchStats};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::search_stats::{self, SurfaceRow, Trend};
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle};

/// 直近の集計と、2倍の日数の集計。
type Pair = (SearchStats, SearchStats);

#[component]
pub fn SearchStatsPage() -> impl IntoView {
    let days = RwSignal::new(search_stats::DEFAULT_DAYS);
    let stats: RwSignal<Option<Pair>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let loading = RwSignal::new(false);
    let again = RwSignal::new(0_u32);
    let latest = StoredValue::new(0_u64);

    effect(move |_| {
        again.track();
        let days = days.get();
        let id = latest.get_value() + 1;
        latest.set_value(id);
        loading.set(true);
        spawn_local(async move {
            let result = async {
                let recent = client::fetch_search_stats(days).await?;
                let wider = client::fetch_search_stats(days * 2).await?;
                Ok::<_, ClientError>((recent, wider))
            }
            .await;
            if stats.is_disposed() || latest.get_value() != id {
                return;
            }
            loading.set(false);
            match result {
                Ok(fresh) => {
                    stats.set(Some(fresh));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    });

    view! {
        <div class="load-page search-stats-page" data-ui="search-stats-page">
            <PageHead>
                <PageTitle>"検索の質"</PageTitle>
                <span class="load-updated">
                    <select
                        aria-label="比べる日数"
                        prop:value=move || days.get().to_string()
                        on:change=change_fn(move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse() {
                                days.set(value);
                            }
                        })
                    >
                        {search_stats::DAY_CHOICES
                            .into_iter()
                            .map(|choice| view! {
                                <option value=choice.to_string()>{format!("{choice} 日")}</option>
                            })
                            .collect_view()}
                    </select>
                    <button type="button" class="button" disabled=move || loading.get() on:click=click_fn(move |_| again.update(|n| *n += 1))>"読み直す"</button>
                </span>
            </PageHead>
            <p class="hint">
                "探す・書類の全文検索・コマンドパレット・ターミナルの横断検索で、何も出なかった割合（0件率）と、出た結果を開いた割合（開いた率）です。かっこの中はその前の同じ日数です。検索が少ない場所には良し悪しの印を付けません。"
            </p>
            {move || error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("検索の記録を読めません：{error}")}</Notice>
            })}
            {move || match stats.with(|pair| pair.as_ref().map(|(recent, wider)| {
                (search_stats::rows(recent, wider), recent.zero_hit_queries.clone(), recent.unopened_queries.clone())
            })) {
                None => error.with(Option::is_none).then(|| view! { <Loading /> }).into_any(),
                Some((rows, zero, unopened)) => {
                    let days = days.get_untracked();
                    view! {
                        <p class="search-stats-summary">{search_stats::summary(&rows, days)}</p>
                        {(!rows.is_empty()).then(|| surface_table(rows))}
                        {query_list("0件だった語", "search-zero-queries", zero)}
                        {query_list("出たのに開かれなかった語", "search-unopened-queries", unopened)}
                    }
                    .into_any()
                }
            }}
        </div>
    }
}

fn surface_table(rows: Vec<SurfaceRow>) -> impl IntoView {
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label="場所ごとの検索の質の表">
            <table>
                <thead>
                    <tr>
                        <th>"場所"</th>
                        <th class="num">"検索"</th>
                        <th class="num">"0件率"</th>
                        <th class="num">"開いた率"</th>
                        <th class="num">"開いた順位（中央）"</th>
                    </tr>
                </thead>
                <tbody>
                    {rows.into_iter().map(surface_row).collect_view()}
                </tbody>
            </table>
        </div>
    }
}

fn surface_row(row: SurfaceRow) -> impl IntoView {
    let opened = match row.opened_trend {
        None => view! { <td class="num">"—"</td> }.into_any(),
        Some(trend) => rate_cell(row.now.opened_rate(), row.before.opened_rate(), trend).into_any(),
    };
    view! {
        <tr data-ui="search-stats-row">
            <td>{row.label}</td>
            <td class="num">{format!("{}（{}）", row.now.searches, row.before.searches)}</td>
            {rate_cell(row.now.zero_hit_rate(), row.before.zero_hit_rate(), row.zero_trend)}
            {opened}
            <td class="num">{row.rank_median.map_or_else(|| "—".to_owned(), |rank| format!("{rank} 番目"))}</td>
        </tr>
    }
}

fn rate_cell(now: Option<u32>, before: Option<u32>, trend: Trend) -> impl IntoView {
    let mark = trend.text();
    view! {
        <td class="num">
            {format!("{}（{}）", search_stats::rate_text(now), search_stats::rate_text(before))}
            {(!mark.is_empty()).then(|| view! { <span class=trend.class()>{mark}</span> })}
        </td>
    }
}

fn query_list(
    title: &'static str,
    ui: &'static str,
    queries: Vec<SearchQueryCount>,
) -> impl IntoView {
    view! {
        <section class="search-queries" data-ui=ui>
            <h2>{title}</h2>
            {if queries.is_empty() {
                view! { <p class="hint">"ありません。"</p> }.into_any()
            } else {
                view! {
                    <ul class="search-query-list">
                        {queries.into_iter().map(|query| view! {
                            <li>
                                <span class="search-query-text">{query.query}</span>
                                <span class="chip">{query.surface.label()}</span>
                                <span class="search-query-count">{format!("{} 回", query.count)}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                }
                .into_any()
            }}
        </section>
    }
}
