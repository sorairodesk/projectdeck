//! 「稼働状況」の「MCP サーバー」（#88 の最初の段）。Deck の側が使う MCP サーバーを足して直して消し、
//! つながるか試す。環境変数とヘッダーの値はサービスが返さないので、名前だけを出す。
//! いまは置いて試すまでで、作業のセッションへ渡すのは次の段で足す。
//!
//! WASM の予算（#149）に収めるため、欄は1つの部品（[`FormText`]）にまとめ、`Show` を使わずに組む。

use deck_api::{McpServer, McpServerList, McpTransport};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::mcp_servers::{self, ServerForm};
use crate::view::parts::SectionTitle;
use crate::view::time::local_time;

/// 一覧の状態。どれも同じ欄から変える。
#[derive(Clone, Copy)]
struct Panel {
    list: RwSignal<Option<McpServerList>>,
    error: RwSignal<Option<String>>,
    form: RwSignal<Option<ServerForm>>,
    /// 試している・保存している・消しているサーバーの名前（足すときは空の文字）。
    busy: RwSignal<Option<String>>,
    /// 消すのを確かめているサーバーの名前。
    confirm: RwSignal<Option<String>>,
}

/// 押したときの頼みごと。
#[derive(Clone, Copy)]
enum Act {
    Test,
    Delete,
}

impl Panel {
    fn run(self, act: Act, name: String) {
        if self.busy.with_untracked(Option::is_some) {
            return;
        }
        self.busy.set(Some(name.clone()));
        self.error.set(None);
        spawn_local(async move {
            let failure = match act {
                Act::Test => match client::test_mcp_server(&name).await {
                    Ok(outcome) => {
                        self.list.try_update(|list| {
                            if let Some(server) = list
                                .as_mut()
                                .and_then(|list| list.servers.iter_mut().find(|s| s.name == name))
                            {
                                server.last_test = Some(outcome);
                            }
                        });
                        None
                    }
                    Err(failure) => Some(format!("試せませんでした：{failure}")),
                },
                Act::Delete => match client::delete_mcp_server(&name).await {
                    Ok(fresh) => {
                        self.list.try_set(Some(fresh));
                        None
                    }
                    Err(failure) => Some(format!("消せませんでした：{failure}")),
                },
            };
            self.busy.try_set(None);
            self.confirm.try_set(None);
            self.error.try_set(failure);
        });
    }

    fn save(self) {
        if self.busy.with_untracked(Option::is_some) {
            return;
        }
        let request = match self
            .form
            .with_untracked(|f| f.as_ref().map(ServerForm::request))
        {
            Some(Ok(request)) => request,
            Some(Err(reason)) => {
                self.error.set(Some(reason));
                return;
            }
            None => return,
        };
        self.busy.set(Some(String::new()));
        self.error.set(None);
        spawn_local(async move {
            match client::set_mcp_server(&request).await {
                Ok(fresh) => {
                    self.list.try_set(Some(fresh));
                    self.form.try_set(None);
                    self.error.try_set(None);
                }
                Err(failure) => {
                    self.error
                        .try_set(Some(format!("保存できませんでした：{failure}")));
                }
            }
            self.busy.try_set(None);
        });
    }
}

#[component]
pub fn McpServersPanel() -> impl IntoView {
    let panel = Panel {
        list: RwSignal::new(None),
        error: RwSignal::new(None),
        form: RwSignal::new(None),
        busy: RwSignal::new(None),
        confirm: RwSignal::new(None),
    };
    spawn_local(async move {
        match client::fetch_mcp_servers().await {
            Ok(fresh) => {
                panel.list.try_set(Some(fresh));
            }
            Err(failure) => {
                panel
                    .error
                    .try_set(Some(format!("一覧を取得できません：{failure}")));
            }
        }
    });
    let idle = move || panel.busy.with(Option::is_none);

    view! {
        <section class="card load-mcp-servers" aria-label="MCP サーバー" data-ui="mcp-servers">
            <SectionTitle>"MCP サーバー"</SectionTitle>
            <p class="hint">
                "作業のセッションや bot に使わせる MCP サーバーを置き、つながるかを試せます。いまは置いて試すまでで、セッションに渡すのは次の段で足します。鍵は ${名前} と書くと、サービスの PC の環境変数から読みます。環境変数とヘッダーの値は、置いたあとは画面に出しません。"
            </p>
            {move || panel.error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
            <ul class="mcp-server-list">
                {move || panel.list.get().map(|list| {
                    list.servers.into_iter().map(|server| row(panel, server)).collect_view()
                })}
            </ul>
            {move || {
                if panel.form.with(Option::is_some) {
                    form_view(panel).into_any()
                } else {
                    view! {
                        <div class="actions">
                            <button
                                type="button"
                                disabled=move || panel.list.with(Option::is_none)
                                on:click=move |_| panel.form.set(Some(ServerForm::default()))
                            >
                                "サーバーを足す"
                            </button>
                        </div>
                    }
                    .into_any()
                }
            }}
            <span hidden=idle class="hint" role="status">"待っています…"</span>
        </section>
    }
}

/// 一覧の1行。
fn row(panel: Panel, server: McpServer) -> impl IntoView {
    let name = StoredValue::new(server.name.clone());
    let last = server.last_test.as_ref().map(|test| {
        let class = if test.ok {
            "hint"
        } else {
            "notice notice-error"
        };
        let text = format!("{}：{}", local_time(test.at), mcp_servers::test_text(test));
        view! { <p class=class>{text}</p> }
    });
    let edit = ServerForm::edit(&server);
    let confirming = move || {
        panel
            .confirm
            .with(|c| name.with_value(|n| c.as_deref() == Some(n.as_str())))
    };
    view! {
        <li class="mcp-server">
            <div class="mcp-server-head">
                <strong>{server.name.clone()}</strong>
                <span class="hint">{mcp_servers::transport_label(server.transport)}</span>
            </div>
            <code class="mcp-server-target">{mcp_servers::target(&server)}</code>
            {mcp_servers::secrets_line(&server).map(|line| view! { <p class="hint">{line}</p> })}
            {last}
            <div class="actions">
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=move |_| panel.run(Act::Test, name.get_value())
                >
                    "つながるか試す"
                </button>
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=move |_| panel.form.set(Some(edit.clone()))
                >
                    "直す"
                </button>
                <button
                    type="button"
                    class:danger=confirming
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=move |_| {
                        if confirming() {
                            panel.run(Act::Delete, name.get_value());
                        } else {
                            panel.confirm.set(Some(name.get_value()));
                        }
                    }
                >
                    {move || if confirming() { "もう一度押すと消します" } else { "消す" }}
                </button>
            </div>
        </li>
    }
}

/// 足す・直す欄。
fn form_view(panel: Panel) -> impl IntoView {
    let form = panel.form;
    let title = match form.with_untracked(|f| f.as_ref().and_then(|f| f.original.clone())) {
        Some(name) => format!("{name} を直す"),
        None => "サーバーを足す".to_string(),
    };
    let label = title.clone();
    let stdio = move || form.with(|f| f.as_ref().map(|f| f.transport)) == Some(McpTransport::Stdio);
    view! {
        <div class="mcp-server-form" role="group" aria-label=label>
            <h3 class="mcp-server-form-title">{title}</h3>
            <FormText form=form label="名前" hint="英数字と - _ の64文字まで。deck は使えません。" get=|f| f.name.clone() put=|f, v| f.name = v kind="text" />
            <label class="field">
                <span>"つなぎ方"</span>
                <select
                    prop:value=move || if stdio() { "stdio" } else { "http" }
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
            <div hidden=move || !stdio()>
                <FormText form=form label="コマンド" hint="サービスの PC で起こすコマンド（npx、uvx など）。" get=|f| f.command.clone() put=|f, v| f.command = v kind="text" />
                <FormText form=form label="引数" hint="1行に1つ。" get=|f| f.args.clone() put=|f, v| f.args = v kind="lines" />
                <FormText form=form label="環境変数" hint="「名前=値」を1行に1つ。値を空のままにした行は、前の値のままです。" get=|f| f.env.clone() put=|f, v| f.env = v kind="lines" />
            </div>
            <div hidden=stdio>
                <FormText form=form label="URL" hint="Streamable HTTP の口（https://… /mcp など）。" get=|f| f.url.clone() put=|f, v| f.url = v kind="url" />
                <FormText form=form label="ヘッダー" hint="「名前: 値」を1行に1つ。値を空のままにした行は、前の値のままです。" get=|f| f.headers.clone() put=|f, v| f.headers = v kind="lines" />
            </div>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=move |_| panel.save()
                >
                    "保存"
                </button>
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=move |_| form.set(None)
                >
                    "やめる"
                </button>
            </div>
        </div>
    }
}

/// 欄の1つ。`kind` が `lines` なら複数行、ほかは `<input>` の `type`。
#[component]
fn FormText(
    form: RwSignal<Option<ServerForm>>,
    label: &'static str,
    hint: &'static str,
    get: fn(&ServerForm) -> String,
    put: fn(&mut ServerForm, String),
    kind: &'static str,
) -> impl IntoView {
    let value = move || form.with(|f| f.as_ref().map(get).unwrap_or_default());
    let input = move |ev: web_sys::Event| {
        let text = event_target_value(&ev);
        form.update(|f| {
            if let Some(f) = f {
                put(f, text);
            }
        });
    };
    let control = if kind == "lines" {
        view! { <textarea class="draft-text" rows="3" aria-label=label prop:value=value on:input=input></textarea> }
            .into_any()
    } else {
        view! { <input type=kind class="draft-text" aria-label=label prop:value=value on:input=input /> }.into_any()
    };
    view! {
        <label class="field">
            <span>{label}</span>
            {control}
            <span class="hint">{hint}</span>
        </label>
    }
}
