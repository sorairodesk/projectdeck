//! 「稼働状況」の「MCP の呼び出し」（#244）。bot・Duet・クラウドのエージェントが Deck の MCP の窓口で
//! 呼んだ道具を、新しい順に表で出す。入口・呼んだもの・道具・失敗・範囲の外で絞り、古いものを読み足せる。
//! 開いたときと、絞り込みを変えたとき・「読み直す」を押したときに取る（5秒ごとには取らない）。

use deck_api::McpCallPage;
use leptos::prelude::*;

use crate::client;
use crate::mcp_calls::{self, CallRow, Filter, SERVERS};
use crate::view::parts::{Notice, NoticeKind, SectionTitle};
use crate::view::small::{Show, change_fn, click_fn, effect, spawn_local};
use crate::view::time::utc_offset_secs;

#[component]
pub fn McpCallsPanel() -> impl IntoView {
    let filter = RwSignal::new(Filter::default());
    let page: RwSignal<Option<McpCallPage>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let loading = RwSignal::new(false);
    let again = RwSignal::new(0_u32);
    let latest = StoredValue::new(0_u64);

    // 絞り込みを変えたか「読み直す」を押したら、最初のページを取り直す。
    effect(move |_| {
        again.track();
        let query = filter.get().query(None);
        let id = latest.get_value() + 1;
        latest.set_value(id);
        loading.set(true);
        spawn_local(async move {
            let result = client::fetch_mcp_calls(&query).await;
            if page.is_disposed() || latest.get_value() != id {
                return;
            }
            loading.set(false);
            match result {
                Ok(fresh) => {
                    page.set(Some(fresh));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    });
    let load_older = move |_| {
        let Some(before) = page.with_untracked(|p| p.as_ref().and_then(|p| p.next_before.clone()))
        else {
            return;
        };
        let query = filter.get_untracked().query(Some(before.clone()));
        let id = latest.get_value();
        loading.set(true);
        spawn_local(async move {
            let result = client::fetch_mcp_calls(&query).await;
            if page.is_disposed() || latest.get_value() != id {
                return;
            }
            loading.set(false);
            match result {
                Ok(older) => {
                    page.update(|page| {
                        // 取る間に最初のページを取り直していたら、古い起点のページは足さない。
                        if let Some(page) = page
                            .as_mut()
                            .filter(|p| p.next_before.as_ref() == Some(&before))
                        {
                            mcp_calls::append_older(page, older);
                        }
                    });
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };

    let choices = move |pick: fn(&McpCallPage) -> &Vec<String>| {
        page.with(|p| p.as_ref().map(|p| pick(p).clone()).unwrap_or_default())
    };

    view! {
        <section class="load-mcp-calls" data-ui="load-mcp-calls">
            <div class="load-jobs-head">
                <SectionTitle>"MCP の呼び出し"</SectionTitle>
                <span class="weak">
                    {move || page.with(|p| {
                        p.as_ref().and_then(|p| p.kept_since).map(|since| {
                            format!("{} から残っている", mcp_calls::when(since, utc_offset_secs()))
                        })
                    })}
                </span>
                <button type="button" class="button" disabled=move || loading.get() on:click=click_fn(move |_| again.update(|n| *n += 1))>"読み直す"</button>
            </div>
            <p class="hint">"bot や Duet・Muse が Deck の窓口で呼んだ道具。引数は要約で、鍵やトークンらしい値は伏せている。返事の中身は残さない"</p>
            <div class="load-mcp-filters">
                <select
                    aria-label="入口で絞る"
                    on:change=change_fn(move |ev| {
                        let server = mcp_calls::server_of(&event_target_value(&ev));
                        filter.update(|f| f.server = server);
                    })
                >
                    <option value="">"すべての入口"</option>
                    {SERVERS
                        .into_iter()
                        .map(|server| view! {
                            <option value=mcp_calls::server_key(server)>{mcp_calls::server_label(server)}</option>
                        })
                        .collect_view()}
                </select>
                <select
                    aria-label="呼んだもので絞る"
                    prop:value=move || filter.with(|f| f.caller.clone())
                    on:change=change_fn(move |ev| {
                        let caller = event_target_value(&ev);
                        filter.update(|f| f.caller = caller);
                    })
                >
                    <option value="">"呼んだものすべて"</option>
                    {move || choices(|p| &p.callers)
                        .into_iter()
                        .map(|caller| {
                            let label = caller.clone();
                            view! { <option value=caller>{label}</option> }
                        })
                        .collect_view()}
                </select>
                <select
                    aria-label="道具で絞る"
                    prop:value=move || filter.with(|f| f.tool.clone())
                    on:change=change_fn(move |ev| {
                        let tool = event_target_value(&ev);
                        filter.update(|f| f.tool = tool);
                    })
                >
                    <option value="">"道具すべて"</option>
                    {move || choices(|p| &p.tools)
                        .into_iter()
                        .map(|tool| {
                            let label = tool.clone();
                            view! { <option value=tool>{label}</option> }
                        })
                        .collect_view()}
                </select>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || filter.with(|f| f.failed_only)
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            filter.update(|f| f.failed_only = on);
                        })
                    />
                    "失敗だけ"
                </label>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || filter.with(|f| f.out_of_scope_only)
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            filter.update(|f| f.out_of_scope_only = on);
                        })
                    />
                    "範囲の外だけ"
                </label>
            </div>
            {move || error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("MCP の呼び出しを読めません：{error}")}</Notice>
            })}
            {move || page.with(|p| p.as_ref().map(|p| mcp_calls::rows(p, utc_offset_secs()))).map(|rows| {
                if rows.is_empty() {
                    view! { <p class="weak">"合う呼び出しはまだありません。"</p> }.into_any()
                } else {
                    call_table(rows).into_any()
                }
            })}
            <Show when=move || page.with(|p| p.as_ref().is_some_and(|p| p.has_more))>
                <button type="button" class="button" disabled=move || loading.get() on:click=click_fn(load_older)>"もっと古いもの"</button>
            </Show>
        </section>
    }
}

fn call_table(rows: Vec<CallRow>) -> impl IntoView {
    view! {
        <div class="load-table scroll-x" tabindex="0" role="region" aria-label="MCP の呼び出しの表">
            <table>
                <thead>
                    <tr>
                        <th>"時刻"</th>
                        <th>"呼んだもの"</th>
                        <th>"道具"</th>
                        <th>"引数"</th>
                        <th>"結果"</th>
                        <th class="num">"返事"</th>
                        <th class="num">"かかった時間"</th>
                    </tr>
                </thead>
                <tbody>
                    {rows.into_iter().map(call_row).collect_view()}
                </tbody>
            </table>
        </div>
    }
}

fn call_row(row: CallRow) -> impl IntoView {
    let CallRow {
        key,
        at,
        server,
        caller,
        tool,
        arguments,
        failed,
        out_of_scope,
        outcome,
        size,
        duration,
    } = row;
    view! {
        <tr class:load-mcp-failed=failed data-ui="load-mcp-call" data-ui-key=key>
            <td class="num">{at}</td>
            <td class="load-job-name">
                <span>{server}</span>
                {caller.map(|c| view! { <span class="weak">{c}</span> })}
            </td>
            <td class="load-mono">{tool}</td>
            <td class="load-mcp-args">{arguments}</td>
            <td class="load-mcp-outcome">
                {out_of_scope.then(|| view! { <span class="badge">"範囲の外"</span>" " })}
                {outcome}
            </td>
            <td class="num">{size}</td>
            <td class="num">{duration}</td>
        </tr>
    }
}
