//! 「稼働状況」の「MCP サーバー」（#88 の最初の段）。Deck の側が使う MCP サーバーを足して直して消し、
//! つながるか試す。環境変数とヘッダーの値はサービスが返さないので、名前だけを出す。
//! いまは置いて試すまでで、作業のセッションへ渡すのは次の段で足す。

use deck_api::{McpServer, McpServerList, McpTransport};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::mcp_servers::{self, ServerForm};
use crate::view::parts::{Notice, NoticeKind, SectionTitle};
use crate::view::time::local_time;

#[component]
pub fn McpServersPanel() -> impl IntoView {
    let list: RwSignal<Option<McpServerList>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let form: RwSignal<Option<ServerForm>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let testing: RwSignal<Option<String>> = RwSignal::new(None);
    let confirm_delete: RwSignal<Option<String>> = RwSignal::new(None);

    spawn_local(async move {
        let result = client::fetch_mcp_servers().await;
        if list.is_disposed() {
            return;
        }
        match result {
            Ok(fresh) => list.set(Some(fresh)),
            Err(failure) => error.set(Some(format!("一覧を取得できません：{failure}"))),
        }
    });

    let test = move |name: String| {
        if testing.with_untracked(Option::is_some) {
            return;
        }
        testing.set(Some(name.clone()));
        error.set(None);
        spawn_local(async move {
            let result = client::test_mcp_server(&name).await;
            if list.is_disposed() {
                return;
            }
            testing.set(None);
            match result {
                Ok(outcome) => list.update(|list| {
                    if let Some(server) = list
                        .as_mut()
                        .and_then(|list| list.servers.iter_mut().find(|s| s.name == name))
                    {
                        server.last_test = Some(outcome);
                    }
                }),
                Err(failure) => error.set(Some(format!("試せませんでした：{failure}"))),
            }
        });
    };
    let delete = move |name: String| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = client::delete_mcp_server(&name).await;
            if list.is_disposed() {
                return;
            }
            busy.set(false);
            confirm_delete.set(None);
            match result {
                Ok(fresh) => list.set(Some(fresh)),
                Err(failure) => error.set(Some(format!("消せませんでした：{failure}"))),
            }
        });
    };

    let row = move |server: McpServer| {
        let name = StoredValue::new(server.name.clone());
        let target = mcp_servers::target(&server);
        let secrets = mcp_servers::secrets_line(&server);
        let last = server.last_test.clone().map(|test| {
            let class = if test.ok {
                "hint"
            } else {
                "notice notice-error"
            };
            view! {
                <p class=class role="status">
                    {format!("{}：{}", local_time(test.at), mcp_servers::test_text(&test))}
                </p>
            }
        });
        let edit_form = ServerForm::edit(&server);
        view! {
            <li class="mcp-server">
                <div class="mcp-server-head">
                    <strong>{server.name.clone()}</strong>
                    <span class="hint">{mcp_servers::transport_label(server.transport)}</span>
                </div>
                <code class="mcp-server-target">{target}</code>
                {secrets.map(|line| view! { <p class="hint">{line}</p> })}
                {last}
                <div class="actions">
                    <button
                        type="button"
                        disabled=move || testing.get().is_some() || busy.get()
                        on:click=move |_| test(name.get_value())
                    >
                        {move || {
                            if testing.get().as_deref() == Some(name.get_value().as_str()) {
                                "試しています…"
                            } else {
                                "つながるか試す"
                            }
                        }}
                    </button>
                    <button
                        type="button"
                        disabled=move || busy.get()
                        on:click=move |_| form.set(Some(edit_form.clone()))
                    >
                        "直す"
                    </button>
                    <Show
                        when=move || confirm_delete.get().as_deref() == Some(name.get_value().as_str())
                        fallback=move || view! {
                            <button
                                type="button"
                                disabled=move || busy.get()
                                on:click=move |_| confirm_delete.set(Some(name.get_value()))
                            >
                                "消す"
                            </button>
                        }
                    >
                        <span class="hint">{move || format!("{} を消します。", name.get_value())}</span>
                        <button
                            type="button"
                            class="danger"
                            disabled=move || busy.get()
                            on:click=move |_| delete(name.get_value())
                        >
                            "消す"
                        </button>
                        <button type="button" on:click=move |_| confirm_delete.set(None)>"やめる"</button>
                    </Show>
                </div>
            </li>
        }
    };

    view! {
        <section class="card load-mcp-servers" aria-label="MCP サーバー" data-ui="mcp-servers">
            <SectionTitle>"MCP サーバー"</SectionTitle>
            <p class="hint">
                "作業のセッションや bot に使わせる MCP サーバーを置き、つながるかを試せます。いまは置いて試すまでで、セッションに渡すのは次の段で足します。"
            </p>
            <p class="hint">
                "鍵は ${名前} と書くと、サービスの PC の環境変数から読みます。環境変数とヘッダーの値は、置いたあとは画面に出しません。"
            </p>
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
            {move || match list.get() {
                None => None,
                Some(list) if list.servers.is_empty() => Some(
                    view! { <p class="hint">"まだ置いていません。"</p> }.into_any(),
                ),
                Some(list) => Some(
                    view! {
                        <ul class="mcp-server-list">
                            {list.servers.into_iter().map(row).collect_view()}
                        </ul>
                    }
                    .into_any(),
                ),
            }}
            {move || match form.get() {
                Some(_) => view! { <ServerFormPanel form=form list=list busy=busy /> }.into_any(),
                None => view! {
                    <div class="actions">
                        <button
                            type="button"
                            disabled=move || list.with(Option::is_none)
                            on:click=move |_| form.set(Some(ServerForm::default()))
                        >
                            "サーバーを足す"
                        </button>
                    </div>
                }
                .into_any(),
            }}
        </section>
    }
}

/// 足す・直す欄。
#[component]
fn ServerFormPanel(
    form: RwSignal<Option<ServerForm>>,
    list: RwSignal<Option<McpServerList>>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let editing = form.with_untracked(|f| f.as_ref().and_then(|f| f.original.clone()));
    let title = match &editing {
        Some(name) => format!("{name} を直す"),
        None => "サーバーを足す".to_string(),
    };
    let get = move |pick: fn(&ServerForm) -> String| {
        move || form.with(|f| f.as_ref().map(pick).unwrap_or_default())
    };
    let put = move |set: fn(&mut ServerForm, String)| {
        move |ev: web_sys::Event| {
            let value = event_target_value(&ev);
            form.update(|f| {
                if let Some(f) = f {
                    set(f, value);
                }
            });
        }
    };
    let is_stdio =
        move || form.with(|f| f.as_ref().map(|f| f.transport)) == Some(McpTransport::Stdio);
    let save = move |_| {
        if busy.get_untracked() {
            return;
        }
        let request = match form.with_untracked(|f| f.as_ref().map(ServerForm::request)) {
            Some(Ok(request)) => request,
            Some(Err(reason)) => {
                error.set(Some(reason));
                return;
            }
            None => return,
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = client::set_mcp_server(&request).await;
            if list.is_disposed() {
                return;
            }
            busy.set(false);
            match result {
                Ok(fresh) => {
                    list.set(Some(fresh));
                    form.set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("保存できませんでした：{failure}")));
                }
            }
        });
    };

    let label = title.clone();
    view! {
        <div class="mcp-server-form" role="group" aria-label=label>
            <h3 class="mcp-server-form-title">{title}</h3>
            <label class="field">
                <span>"名前"</span>
                <input type="text" class="draft-text" prop:value=get(|f| f.name.clone()) on:input=put(|f, v| f.name = v) />
                <span class="hint">"英数字と - _ の64文字まで。deck は使えません。"</span>
            </label>
            <label class="field">
                <span>"つなぎ方"</span>
                <select
                    prop:value=move || if is_stdio() { "stdio" } else { "http" }
                    on:change=move |ev| {
                        let transport = if event_target_value(&ev) == "http" {
                            McpTransport::Http
                        } else {
                            McpTransport::Stdio
                        };
                        form.update(|f| {
                            if let Some(f) = f {
                                f.transport = transport;
                            }
                        });
                    }
                >
                    <option value="stdio">{mcp_servers::transport_label(McpTransport::Stdio)}</option>
                    <option value="http">{mcp_servers::transport_label(McpTransport::Http)}</option>
                </select>
            </label>
            <Show
                when=is_stdio
                fallback=move || view! {
                    <label class="field">
                        <span>"URL"</span>
                        <input type="url" class="draft-text" prop:value=get(|f| f.url.clone()) on:input=put(|f, v| f.url = v) />
                        <span class="hint">"Streamable HTTP の口（https://… /mcp など）。"</span>
                    </label>
                    <label class="field">
                        <span>"ヘッダー"</span>
                        <textarea class="draft-text" rows="3" prop:value=get(|f| f.headers.clone()) on:input=put(|f, v| f.headers = v)></textarea>
                        <span class="hint">"「名前: 値」を1行に1つ。値を空のままにした行は、前の値のままです。"</span>
                    </label>
                }
            >
                <label class="field">
                    <span>"コマンド"</span>
                    <input type="text" class="draft-text" prop:value=get(|f| f.command.clone()) on:input=put(|f, v| f.command = v) />
                    <span class="hint">"サービスの PC で起こすコマンド（npx、uvx など）。"</span>
                </label>
                <label class="field">
                    <span>"引数"</span>
                    <textarea class="draft-text" rows="3" prop:value=get(|f| f.args.clone()) on:input=put(|f, v| f.args = v)></textarea>
                    <span class="hint">"1行に1つ。"</span>
                </label>
                <label class="field">
                    <span>"環境変数"</span>
                    <textarea class="draft-text" rows="3" prop:value=get(|f| f.env.clone()) on:input=put(|f, v| f.env = v)></textarea>
                    <span class="hint">"「名前=値」を1行に1つ。値を空のままにした行は、前の値のままです。"</span>
                </label>
            </Show>
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
            <div class="actions">
                <button type="button" class="primary" disabled=move || busy.get() on:click=save>
                    {move || if busy.get() { "保存中…" } else { "保存" }}
                </button>
                <button type="button" disabled=move || busy.get() on:click=move |_| form.set(None)>"やめる"</button>
            </div>
        </div>
    }
}
