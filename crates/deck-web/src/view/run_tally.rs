//! 「稼働状況」の実績表（#247 の③）。決着した Track の作業セッションを、仕事の種類 × 実行役ごとに
//! 数えた表。件数・決着の内訳の割合・費用と時間の中央値を出し、件数の少ない行は薄くする。企画で
//! 絞れる。費用の台帳と同じく、開いたときと「取り直す」でだけ取る。

use std::collections::HashMap;

use deck_api::{ProjectId, RunTallyQuery, RunTallyTable};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::client;
use crate::run_tally::{self, TallyRow};
use crate::view::parts::{Notice, NoticeKind, SectionTitle};

#[component]
pub fn RunTallyPanel(
    again: RwSignal<u32>,
    names: Memo<HashMap<ProjectId, String>>,
) -> impl IntoView {
    let project = RwSignal::new(None::<ProjectId>);
    let table = RwSignal::new(None::<RunTallyTable>);
    let error = RwSignal::new(None::<String>);
    let latest = StoredValue::new(0_u64);
    Effect::new(move |_| {
        again.track();
        let query = RunTallyQuery {
            project: project.get(),
            ..RunTallyQuery::default()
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
                    table.set(Some(fresh));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    });
    // 企画の選ぶ欄は名前の順。
    let choices = Memo::new(move |_| {
        names.with(|names| {
            let mut list: Vec<(ProjectId, String)> = names
                .iter()
                .map(|(id, name)| (id.clone(), name.clone()))
                .collect();
            list.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.0.cmp(&b.0.0)));
            list
        })
    });

    view! {
        <section class="load-panel load-usage" data-ui="load-run-tally">
            <div class="load-jobs-head">
                <SectionTitle>"実績表"</SectionTitle>
                <select
                    aria-label="企画で絞る"
                    on:change=move |ev| {
                        let value = event_target_value(&ev);
                        project.set((!value.is_empty()).then_some(ProjectId(value)));
                    }
                >
                    <option value="">"すべての企画"</option>
                    {move || choices
                        .get()
                        .into_iter()
                        .map(|(id, name)| view! { <option value=id.0>{name}</option> })
                        .collect_view()}
                </select>
            </div>
            <p class="hint load-legend-note">
                "決着した Track の作業セッションを、仕事の種類と実行役（名前・モデル・推論の強さ）ごとに数えた表です。割合は件数から出し、費用と時間は中央値です。件数の少ない行は薄くし、向き不向きの根拠にしません。"
            </p>
            {move || error.get().map(|m| view! {
                <Notice kind=NoticeKind::Error>{format!("実績表を読めません：{m}")}</Notice>
            })}
            {move || table.with(|t| t.as_ref().map(|t| (run_tally::status_line(t), run_tally::rows(t)))).map(|(status, rows)| view! {
                {status.map(|line| view! { <p class="weak">{line}</p> })}
                {(!rows.is_empty()).then(|| tally_table(rows))}
            })}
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
