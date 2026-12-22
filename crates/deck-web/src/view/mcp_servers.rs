//! 「稼働状況」の「MCP サーバー」（#88 の最初の段）。Deck の側が使う MCP サーバーを足して直して消し、
//! つながるか試す。環境変数とヘッダーの値はサービスが返さないので、名前だけを出す。
//! いまは置いて試すまでで、作業のセッションへ渡すのは次の段で足す。
//!
//! WASM の予算（#149）に収めるため、欄は1つの部品（[`FormText`]）にまとめ、`Show` を使わずに組む。

use deck_api::{McpImportSource, McpServer, McpServerList, McpTransport};
use leptos::prelude::*;

use crate::client;
use crate::mcp_servers::{self, ImportForm, ServerForm};
use crate::view::parts::SectionTitle;
use crate::view::small::{change_fn, click_fn, spawn_local};
use crate::view::time::local_time;

/// 一覧の状態。どれも同じ欄から変える。
#[derive(Clone, Copy)]
struct Panel {
    list: RwSignal<Option<McpServerList>>,
    error: RwSignal<Option<String>>,
    form: RwSignal<Option<ServerForm>>,
    /// 取り込みの欄（#88 の②）。
    import: RwSignal<Option<ImportForm>>,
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

    /// 取り込みの候補を読む（`take` が偽）か、選んだものを取り込む。
    fn import(self, take: bool) {
        if self.busy.with_untracked(Option::is_some) {
            return;
        }
        let Some(request) = self
            .import
            .with_untracked(|f| f.as_ref().map(|f| f.request(take)))
        else {
            return;
        };
        self.busy.set(Some(String::new()));
        self.error.set(None);
        spawn_local(async move {
            if take {
                match client::import_mcp_servers(&request).await {
                    Ok(fresh) => {
                        self.list.try_set(Some(fresh));
                        self.import.try_set(None);
                    }
                    Err(failure) => {
                        self.error
                            .try_set(Some(format!("取り込めませんでした：{failure}")));
                    }
                }
            } else {
                match client::preview_mcp_import(&request).await {
                    Ok(preview) => {
                        self.import.try_update(|f| {
                            if let Some(f) = f {
                                f.found(preview.candidates);
                            }
                        });
                    }
                    Err(failure) => {
                        self.error
                            .try_set(Some(format!("読めませんでした：{failure}")));
                    }
                }
            }
            self.busy.try_set(None);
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
        import: RwSignal::new(None),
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
                "作業のセッションや bot に使わせる MCP サーバーを置き、つながるかを試せます。Claude Desktop・Claude Code・Cursor・VS Code の設定から取り込むこともできます。いまは置いて試すまでで、セッションに渡すのは次の段で足します。鍵は ${名前} と書くと、サービスの PC の環境変数から読みます。環境変数とヘッダーの値は、置いたあとは画面に出しません。"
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
                } else if panel.import.with(Option::is_some) {
                    import_view(panel).into_any()
                } else {
                    view! {
                        <div class="actions">
                            <button
                                type="button"
                                disabled=move || panel.list.with(Option::is_none)
                                on:click=click_fn(move |_| panel.form.set(Some(ServerForm::default())))
                            >
                                "サーバーを足す"
                            </button>
                            <button
                                type="button"
                                disabled=move || panel.list.with(Option::is_none)
                                on:click=click_fn(move |_| panel.import.set(Some(ImportForm::default())))
                            >
                                "ほかの道具から取り込む"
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
                    on:click=click_fn(move |_| panel.run(Act::Test, name.get_value()))
                >
                    "つながるか試す"
                </button>
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=click_fn(move |_| panel.form.set(Some(edit.clone())))
                >
                    "直す"
                </button>
                <button
                    type="button"
                    class:danger=confirming
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=click_fn(move |_| {
                        if confirming() {
                            panel.run(Act::Delete, name.get_value());
                        } else {
                            panel.confirm.set(Some(name.get_value()));
                        }
                    })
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
                    on:change=change_fn(move |ev| {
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
                    })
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
                    on:click=click_fn(move |_| panel.save())
                >
                    "保存"
                </button>
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=click_fn(move |_| form.set(None))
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
        view! { <textarea class="draft-text" rows="3" aria-label=label prop:value=value on:input=change_fn(input)></textarea> }
            .into_any()
    } else {
        view! { <input type=kind class="draft-text" aria-label=label prop:value=value on:input=change_fn(input) /> }.into_any()
    };
    view! {
        <label class="field">
            <span>{label}</span>
            {control}
            <span class="hint">{hint}</span>
        </label>
    }
}

/// 取り込みの欄（#88 の②）。貼った設定か、サービスの PC の Claude Code の設定から候補を読み、選んで取り込む。
fn import_view(panel: Panel) -> impl IntoView {
    let import = panel.import;
    let pasted =
        move || import.with(|f| f.as_ref().map(|f| f.source)) == Some(McpImportSource::Pasted);
    let change = move |edit: &dyn Fn(&mut ImportForm)| {
        import.update(|f| {
            if let Some(f) = f {
                edit(f);
                f.reset();
            }
        });
    };
    view! {
        <div class="mcp-server-form" role="group" aria-label="ほかの道具から取り込む">
            <h3 class="mcp-server-form-title">"ほかの道具から取り込む"</h3>
            <label class="field">
                <span>"読む元"</span>
                <select
                    prop:value=move || if pasted() { "pasted" } else { "claude_code" }
                    on:change=change_fn(move |ev| {
                        let source = if event_target_value(&ev) == "claude_code" {
                            McpImportSource::ClaudeCode
                        } else {
                            McpImportSource::Pasted
                        };
                        change(&|f| f.source = source);
                    })
                >
                    <option value="pasted">"設定を貼る"</option>
                    <option value="claude_code">"サービスの PC の Claude Code"</option>
                </select>
            </label>
            <label class="field" hidden=move || !pasted()>
                <span>"設定（JSON）"</span>
                <textarea
                    class="draft-text"
                    rows="6"
                    aria-label="設定（JSON）"
                    prop:value=move || import.with(|f| f.as_ref().map(|f| f.text.clone()).unwrap_or_default())
                    on:input=change_fn(move |ev| {
                        let text = event_target_value(&ev);
                        change(&|f| f.text = text.clone());
                    })
                ></textarea>
                <span class="hint">
                    "Claude Desktop は claude_desktop_config.json（Mac は ~/Library/Application Support/Claude/、Windows は %APPDATA%\\Claude\\）を、そのまま貼れます。.mcp.json・Cursor・VS Code の mcp.json も読めます。"
                </span>
            </label>
            <ul class="mcp-server-list">
                {move || import.with(|f| f.as_ref().and_then(|f| f.candidates.clone())).map(|candidates| {
                    if candidates.is_empty() {
                        return view! { <li class="hint">"取り込めるサーバーはありません。"</li> }.into_any();
                    }
                    candidates.into_iter().map(|candidate| {
                        let key = StoredValue::new(candidate.key.clone());
                        let note = mcp_servers::candidate_note(&candidate);
                        let blocked = candidate.problem.is_some();
                        view! {
                            <li class="mcp-server">
                                <label class="mcp-server-head">
                                    <input
                                        type="checkbox"
                                        disabled=blocked
                                        prop:checked=move || import.with(|f| f.as_ref().is_some_and(|f| key.with_value(|k| f.chosen.contains(k))))
                                        on:change=change_fn(move |_| import.update(|f| {
                                            if let Some(f) = f {
                                                key.with_value(|k| f.toggle(k));
                                            }
                                        }))
                                    />
                                    <strong>{candidate.name}</strong>
                                </label>
                                <p class="hint">{note}</p>
                            </li>
                        }.into_any()
                    }).collect_view().into_any()
                })}
            </ul>
            <div class="actions">
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=click_fn(move |_| panel.import(false))
                >
                    "候補を読む"
                </button>
                <button
                    type="button"
                    class="primary"
                    disabled=move || panel.busy.with(Option::is_some) || import.with(|f| f.as_ref().is_none_or(|f| f.chosen.is_empty()))
                    on:click=click_fn(move |_| panel.import(true))
                >
                    "選んだものを取り込む"
                </button>
                <button
                    type="button"
                    disabled=move || panel.busy.with(Option::is_some)
                    on:click=click_fn(move |_| import.set(None))
                >
                    "やめる"
                </button>
            </div>
        </div>
    }
}
