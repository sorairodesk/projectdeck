//! 「稼働状況」の実績表（#247 の③）。決着した Track の作業セッションを、仕事の種類 × 実行役ごとに
//! 数えた表。件数・決着の内訳の割合・費用と時間の中央値を出し、件数の少ない行は薄くする。企画と
//! 期間で絞れる。費用の台帳と同じく、開いたときと「取り直す」でだけ取る。

use std::collections::HashMap;

use deck_api::{ProjectId, RunTallyQuery, RunTallyTable, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::client;
use crate::run_tally::{self, TallyPeriod, TallyRow};
use crate::sort::SmallSort;
use crate::view::parts::{Notice, NoticeKind, SectionTitle};
use crate::view::small::{Memo, change_fn, effect, memo};
use crate::view::time::{local_time, now};

/// 取れた実績表と、取ったときの期間。画面の期間の言葉は、選んだ値ではなくこちらから出す。
#[derive(Clone)]
struct Loaded {
    period: TallyPeriod,
    since: Option<Timestamp>,
    table: RunTallyTable,
}

#[component]
pub fn RunTallyPanel(
    again: RwSignal<u32>,
    names: Memo<HashMap<ProjectId, String>>,
) -> impl IntoView {
    let project = RwSignal::new(None::<ProjectId>);
    let period = RwSignal::new(TallyPeriod::default());
    let table = RwSignal::new(None::<Loaded>);
    let error = RwSignal::new(None::<String>);
    let latest = StoredValue::new(0_u64);
    effect(move |before: Option<(Option<ProjectId>, TallyPeriod)>| {
        again.track();
        let picked = (project.get(), period.get());
        // 絞り方を替えたら前の表を消す。取れるまで（取れなかったときも）前の絞り方の数を残さない。
        if before.is_some_and(|before| before != picked) {
            table.set(None);
            error.set(None);
        }
        let period = picked.1;
        let since = period.since(now());
        let query = RunTallyQuery {
            project: picked.0.clone(),
            since,
            until: None,
        };
        let id = latest.get_value() + 1;
        latest.set_value(id);
        spawn_local(async move {
            let result = client::fetch_run_tally(&query).await;
            if table.is_disposed() || latest.get_value() != id {
                return;
            }
            match result {
                Ok(fresh) => {
                    table.set(Some(Loaded {
                        period,
                        since,
                        table: fresh,
                    }));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
        picked
    });
    // 企画の選ぶ欄は名前の順。
    let choices = memo(move |_| {
        names.with(|names| {
            let mut list: Vec<(ProjectId, String)> = names
                .iter()
                .map(|(id, name)| (id.clone(), name.clone()))
                .collect();
            list.small_sort_by(|a, b| a.1.cmp(&b.1).then(a.0.0.cmp(&b.0.0)));
            list
        })
    });

    view! {
        <section class="load-panel load-usage" data-ui="load-run-tally">
            <div class="load-jobs-head">
                <SectionTitle>"実績表"</SectionTitle>
                <select
                    aria-label="企画で絞る"
                    on:change=change_fn(move |ev| {
                        let value = event_target_value(&ev);
                        project.set((!value.is_empty()).then_some(ProjectId(value)));
                    })
                >
                    <option value="">"すべての企画"</option>
                    {move || choices
                        .get()
                        .into_iter()
                        .map(|(id, name)| view! { <option value=id.0>{name}</option> })
                        .collect_view()}
                </select>
                <select
                    aria-label="期間で絞る"
                    on:change=change_fn(move |ev| period.set(TallyPeriod::from_value(&event_target_value(&ev))))
                >
                    {TallyPeriod::ALL
                        .map(|p| view! { <option value=p.value()>{p.label()}</option> })
                        .collect_view()}
                </select>
                {move || table.with(|t| t.as_ref().and_then(|t| t.since)).map(|since| view! {
                    <span class="weak">{format!("{} 以後に決着した分", local_time(since))}</span>
                })}
            </div>
            <p class="hint load-legend-note">
                "決着した Track の作業セッションを、仕事の種類と実行役（名前・モデル・推論の強さ）ごとに数えた表です。割合は件数から出し、費用と時間は中央値です。期間は最後に決着した時刻で絞ります。件数の少ない行は薄くし、向き不向きの根拠にしません。"
            </p>
            {move || error.get().map(|m| view! {
                <Notice kind=NoticeKind::Error>{format!("実績表を読めません：{m}")}</Notice>
            })}
            // 読み上げに伝わるよう、行はいつも置いて文だけを替える。部品の `Loading` は画面の表示時間（#243）に
            // 数えられるので使わない。表を待たずに稼働状況の画面は使える。
            <p class="weak load-legend-note" role="status">
                {move || table.with(|t| match t {
                    Some(t) => run_tally::status_line(&t.table, t.period),
                    None => error.with(Option::is_none).then(|| "読み込み中…".to_owned()),
                })}
            </p>
            {move || table
                .with(|t| t.as_ref().map(|t| run_tally::rows(&t.table)))
                .filter(|rows| !rows.is_empty())
                .map(tally_table)}
        </section>
    }
}

fn tally_table(rows: Vec<TallyRow>) -> impl IntoView {
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label="実績表">
            <table>
                <thead>
                    <tr>
                        <th>"種類"</th>
                        <th>"実行役"</th>
                        <th class="num">"件数"</th>
                        <th class="num">"採用"</th>
                        <th class="num">"差し戻し"</th>
                        <th class="num">"取りやめ"</th>
                        <th class="num">"失敗"</th>
                        <th class="num">"費用"</th>
                        <th class="num">"時間"</th>
                    </tr>
                </thead>
                <tbody>
                    {rows.into_iter().map(tally_row).collect_view()}
                </tbody>
            </table>
        </div>
    }
}

fn tally_row(row: TallyRow) -> impl IntoView {
    let TallyRow {
        key,
        kind,
        executor,
        model,
        runs,
        adopted,
        reverted,
        abandoned,
        failed,
        cost,
        time,
        thin,
    } = row;
    view! {
        <tr class:run-tally-thin=thin data-ui="run-tally-row" data-ui-key=key>
            <td>{kind}</td>
            <td class="load-job-name">
                <span>{executor}</span>
                {(!model.is_empty()).then(|| view! { <span class="weak">{model}</span> })}
            </td>
            <td class="num">
                {runs}
                {thin.then(|| view! { <span class="weak">" 件数が少ない"</span> })}
            </td>
            <td class="num">{adopted}</td>
            <td class="num">{reverted}</td>
            <td class="num">{abandoned}</td>
            <td class="num">{failed}</td>
            <td class="num">{cost}</td>
            <td class="num">{time}</td>
        </tr>
    }
}
