//! 表示の速さの画面（#243 の②）。操作ごとの回数・p50・p95・最大と、p95 の目標を表に出し、目標を
//! 超えた操作に印を付ける。目標の決め方は [`crate::perf_budget`]。開いたときと、日数を変えたとき・
//! 「読み直す」を押したときに取る。

use crate::view::small::{change_fn, click_fn, effect, spawn_local};
use deck_api::PerfReport;
use leptos::prelude::*;

use crate::client;
use crate::perf_budget::{self, PerfRow, Verdict};
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle};

#[component]
pub fn PerfPage() -> impl IntoView {
    let days = RwSignal::new(perf_budget::DEFAULT_DAYS);
    let report: RwSignal<Option<PerfReport>> = RwSignal::new(None);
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
            let result = client::fetch_perf(days).await;
            if report.is_disposed() || latest.get_value() != id {
                return;
            }
            loading.set(false);
            match result {
                Ok(fresh) => {
                    report.set(Some(fresh));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    });

    view! {
        <div class="load-page perf-page" data-ui="perf-page">
            <PageHead>
                <PageTitle>"表示の速さ"</PageTitle>
                <span class="load-updated">
                    <select
                        aria-label="数える日数"
                        prop:value=move || days.get().to_string()
                        on:change=change_fn(move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse() {
                                days.set(value);
                            }
                        })
                    >
                        {perf_budget::DAY_CHOICES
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
                "この端末やほかの端末で、操作してから中身が描かれるまでにかかった時間です。p95（遅いほうから 5% の境目）が目標を超えた操作に印を付けます。"
                {perf_budget::budget_hint()}
            </p>
            {move || error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("表示の速さの記録を読めません：{error}")}</Notice>
            })}
            {move || match report.with(|r| r.as_ref().map(perf_budget::rows)) {
                None => error.with(Option::is_none).then(|| view! { <Loading /> }).into_any(),
                Some(rows) => {
                    let alert = perf_budget::over_count(&rows) > 0;
                    view! {
                    <p class="perf-summary" class:perf-alert=alert>
                        {perf_budget::summary(&rows)}
                    </p>
                    {(!rows.is_empty()).then(|| perf_table(rows))}
                    }
                    .into_any()
                }
            }}
        </div>
    }
}

fn perf_table(rows: Vec<PerfRow>) -> impl IntoView {
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label="操作ごとの表示の速さの表">
            <table>
                <thead>
                    <tr>
                        <th>"操作"</th>
                        <th class="num">"回数"</th>
                        <th class="num">"うちスマホ"</th>
                        <th class="num">"p50"</th>
                        <th class="num">"p95"</th>
                        <th class="num">"目標"</th>
                        <th class="num">"最大"</th>
                        <th>"判定"</th>
                    </tr>
                </thead>
                <tbody>
                    {rows.into_iter().map(perf_row).collect_view()}
                </tbody>
            </table>
        </div>
    }
}

fn perf_row(row: PerfRow) -> impl IntoView {
    let over = row.verdict == Verdict::Over;
    view! {
        <tr class=row.verdict.class() data-ui="perf-row">
            <td>{row.label}</td>
            <td class="num">{row.count}</td>
            <td class="num">{row.narrow}</td>
            <td class="num">{perf_budget::duration(row.p50_ms)}</td>
            <td class="num" class:perf-over-value=over>{perf_budget::duration(row.p95_ms)}</td>
            <td class="num">{perf_budget::duration(row.budget_ms)}</td>
            <td class="num">{perf_budget::duration(row.max_ms)}</td>
            <td><span class="perf-verdict">{row.verdict.text()}</span></td>
        </tr>
    }
}
