//! 「稼働状況」の「MCP の道具の範囲」（#244）。bot・Duet・クラウドのエージェントが Deck の窓口で使える
//! 道具を、窓口ごとに「読む・書く・外へ送る」と企画で決め、道具ごとに上書きする。変えた値は
//! 「範囲を保存」で保存する。範囲の外の呼び出しは、サービスが実行せずに判断待ちに回す。

use deck_api::{McpCallServer, McpScopes, McpScopesView, McpToolKind};
use leptos::prelude::*;

use crate::client;
use crate::mcp_scopes::{self, Override, ToolRow};
use crate::view::parts::{Notice, NoticeKind, SectionTitle};
use crate::view::small::{change_fn, click_fn, spawn_local};

#[component]
pub fn McpScopesPanel() -> impl IntoView {
    let loaded: RwSignal<Option<McpScopesView>> = RwSignal::new(None);
    let draft: RwSignal<McpScopes> = RwSignal::new(McpScopes::default());
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let saved = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let take = move |fresh: McpScopesView| {
        draft.set(fresh.scopes.clone());
        loaded.set(Some(fresh));
        error.set(None);
    };
    spawn_local(async move {
        let result = client::fetch_mcp_scopes().await;
        if loaded.is_disposed() {
            return;
        }
        match result {
            Ok(fresh) => take(fresh),
            Err(failure) => error.set(Some(format!("範囲を読めません：{failure}"))),
        }
    });
    let save = move |_| {
        let scopes = draft.get_untracked();
        busy.set(true);
        saved.set(false);
        spawn_local(async move {
            let result = client::save_mcp_scopes(&scopes).await;
            if loaded.is_disposed() {
                return;
            }
            busy.set(false);
            match result {
                Ok(fresh) => {
                    take(fresh);
                    saved.set(true);
                }
                Err(failure) => error.set(Some(format!("範囲を保存できません：{failure}"))),
            }
        });
    };
    let changed = move || {
        saved.set(false);
    };

    view! {
        <section class="card load-mcp-scopes" aria-label="MCP の道具の範囲" data-ui="mcp-scopes">
            <SectionTitle>"MCP の道具の範囲"</SectionTitle>
            <p class="hint">
                "bot・Duet・Muse が Deck の窓口で使える道具を、窓口ごとに「読む・書く・外へ送る」と企画で決めます。範囲の外の呼び出しは実行せず、判断待ちに回します（推すのは「断る」）。"
            </p>
            {move || loaded.with(|v| v.as_ref().map(mcp_scopes::status_line)).map(|line| view! { <p class="hint">{line}</p> })}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
            {move || loaded.get().map(|view| {
                mcp_scopes::servers(&view)
                    .into_iter()
                    .map(|(server, key, label)| server_view(view.clone(), server, key, label, draft, changed))
                    .collect::<Vec<_>>()
            })}
            <div class="actions">
                <button
                    type="button"
                    disabled=move || busy.get() || loaded.with(Option::is_none)
                    on:click=click_fn(save)
                >
                    "範囲を保存"
                </button>
                <span class="hint" role="status">
                    {move || if busy.get() { "保存しています…" } else if saved.get() { "保存しました" } else { "" }}
                </span>
            </div>
        </section>
    }
}

/// 窓口1つ。許す種類・企画と、道具ごとの上書き。
fn server_view(
    view: McpScopesView,
    server: McpCallServer,
    key: &'static str,
    label: &'static str,
    draft: RwSignal<McpScopes>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let count = view.tools.iter().filter(|t| t.server == server).count();
    let tools = StoredValue::new(view);
    view! {
        <fieldset class="mcp-scope-server" data-ui="mcp-scope-server" data-ui-key=key>
            <legend>{label}</legend>
            <div class="mcp-scope-kinds">
                {McpToolKind::ALL
                    .into_iter()
                    .map(|kind| view! {
                        <label class="check">
                            <input
                                type="checkbox"
                                prop:checked=move || draft.with(|d| mcp_scopes::server_scope(d, server).allow.contains(&kind))
                                on:change=change_fn(move |ev| {
                                    let on = event_target_checked(&ev);
                                    draft.update(|d| mcp_scopes::set_kind(d, server, kind, on));
                                    changed();
                                })
                            />
                            {kind.label()}
                        </label>
                    })
                    .collect_view()}
            </div>
            <label class="field">
                "企画で絞る（「,」で区切る。空ならどの企画でも）"
                <input
                    type="text"
                    prop:value=move || draft.with(|d| mcp_scopes::projects_text(mcp_scopes::server_scope(d, server).projects.as_deref()))
                    on:change=change_fn(move |ev| {
                        let text = event_target_value(&ev);
                        draft.update(|d| mcp_scopes::set_projects(d, server, &text));
                        changed();
                    })
                />
            </label>
            <details>
                <summary>{format!("道具ごとに決める（{count} 個）")}</summary>
                <div class="load-table scroll-x" tabindex="0" role="region" aria-label=format!("{label} の道具")>
                    <table>
                        <thead>
                            <tr>
                                <th>"道具"</th>
                                <th>"種類"</th>
                                <th>"決まり"</th>
                                <th>"今"</th>
                            </tr>
                        </thead>
                        <tbody>
                            {move || draft.with(|d| tools.with_value(|v| mcp_scopes::tool_rows(v, d, server)))
                                .into_iter()
                                .map(|row| tool_row(row, server, draft, changed))
                                .collect_view()}
                        </tbody>
                    </table>
                </div>
            </details>
        </fieldset>
    }
}

fn tool_row(
    row: ToolRow,
    server: McpCallServer,
    draft: RwSignal<McpScopes>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ToolRow {
        tool,
        kind,
        choice,
        projects,
        passes,
    } = row;
    let name = StoredValue::new(tool.clone());
    view! {
        <tr data-ui="mcp-scope-tool" data-ui-key=tool.clone()>
            <td class="load-mono">{tool.clone()}</td>
            <td>{kind}</td>
            <td>
                <select
                    aria-label=format!("{tool} の決まり")
                    prop:value=choice.key()
                    on:change=change_fn(move |ev| {
                        let choice = Override::of_key(&event_target_value(&ev));
                        name.with_value(|tool| draft.update(|d| mcp_scopes::set_override(d, server, tool, choice)));
                        changed();
                    })
                >
                    {Override::ALL
                        .into_iter()
                        .map(|o| view! { <option value=o.key() selected=o == choice>{o.label()}</option> })
                        .collect_view()}
                </select>
                {projects.map(|p| view! { <span class="weak">" "{p}</span> })}
            </td>
            <td>{if passes { "通る" } else { "止める" }}</td>
        </tr>
    }
}
