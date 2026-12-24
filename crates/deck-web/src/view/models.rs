//! 「モデルと推論」のタブ。役割ごとの既定を読み、企画ごとの指定を保存し、セッションが実際に使っている
//! 値を出す。選択肢はサービスの応答（`GET /v2/agent-defaults`）から作る。企画ごとのハーネス（#296、
//! `GET /v2/harnesses`）もここで選ぶ。

use crate::view::load::Loaded;
use deck_api::{AgentDefaults, HarnessesResponse, ProjectId, SettingsTarget};
use leptos::prelude::*;

use crate::client;
use crate::models::{self, Choice};
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle};
use crate::view::small::{For, Show, change_fn, click_fn, effect, memo, spawn_local};

#[component]
pub fn ModelsPage(shared: Shared) -> impl IntoView {
    let defaults = load(client::fetch_agent_defaults);
    let harnesses = load(client::fetch_harnesses);
    let projects = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map_or_else(Vec::new, |s| {
                s.projects
                    .iter()
                    .map(|p| (p.id.clone(), p.name.clone()))
                    .collect::<Vec<_>>()
            })
        })
    });
    let sessions = memo(move |_| {
        shared
            .snapshot
            .with(|s| s.as_ref().map_or_else(Vec::new, models::session_rows))
    });

    view! {
        <PageHead>
            <PageTitle>"モデルと推論"</PageTitle>
        </PageHead>
        {move || {
            defaults.error.get().map(|error| {
                view! { <Notice kind=NoticeKind::Error>{format!("選べる値を取得できません：{error}")}</Notice> }
            })
        }}
        {move || match defaults.data.get() {
            None => view! { <Loading /> }.into_any(),
            Some(values) => {
                let roles = models::role_rows(&values);
                // 選べるモデルのうち、説明のあるもの（#359）。
                let notes: Vec<(String, &'static str)> = values
                    .models
                    .iter()
                    .filter_map(|m| models::model_note(&m.model).map(|note| (m.model.clone(), note)))
                    .collect();
                let values = StoredValue::new(values);
                view! {
                    <div class="cards">
                        <section class="card" aria-label="役割ごとの既定">
                            <SectionTitle>"役割ごとの既定"</SectionTitle>
                            {roles
                                .into_iter()
                                .map(|row| {
                                    view! {
                                        <p class="reading-row">
                                            <span>{row.role}</span>
                                            <span class="meta">
                                                {format!("モデル {}・推論の強さ {}", row.model, row.effort)}
                                            </span>
                                        </p>
                                    }
                                })
                                .collect_view()}
                            // 役割の既定は設定ファイルで決まり、画面からは変えられない（#358）。
                            <p class="hint">
                                "役割ごとの既定は、サービスの設定ファイル（config.json の chat_model・work_model・coordinator_model）で決まり、この画面からは変えられません。設定ファイルを直したら、サービスを起動し直すと効きます。企画ごとに変えたいときは、下の「企画の設定」で選びます。"
                            </p>
                        </section>
                        <section class="card" aria-label="選択肢の意味">
                            <SectionTitle>"選択肢の意味"</SectionTitle>
                            {notes
                                .into_iter()
                                .map(|(model, note)| view! {
                                    <p class="reading-row">
                                        <span>{model}</span>
                                        <span class="meta">{note}</span>
                                    </p>
                                })
                                .collect_view()}
                            <p class="reading-row">
                                <span>{models::INHERIT}</span>
                                <span class="meta">"企画では指定せず、上の役割ごとの既定を使う"</span>
                            </p>
                            <p class="reading-row">
                                <span>{models::EFFORT_UNSET}</span>
                                <span class="meta">"推論の強さを指定せず、Claude Code が決める強さで動かす"</span>
                            </p>
                        </section>
                        <section class="card" aria-label="企画の設定">
                            <SectionTitle>"企画の設定"</SectionTitle>
                            <p class="hint">
                                "保存しても、動いているセッションは変わりません。このあと起動する、または分岐するセッション（企画の統括 bot を含む）に使います。"
                            </p>
                            <ul class="cards">
                                <For
                                    each=move || projects.get()
                                    key=|project| project.clone()
                                    children=move |(id, name)| {
                                        view! { <ProjectRow shared=shared values=values id=id name=name /> }
                                    }
                                />
                            </ul>
                        </section>
                        <section class="card" aria-label="企画のハーネス">
                            <SectionTitle>"企画のハーネス"</SectionTitle>
                            <p class="hint">
                                "作業セッションと独立レビューの指示に足すもの・プラグイン・既定のモデルなどを、AI の構成の別リポジトリに置いたハーネスに付け替えます。安全の決まりは変わりません。保存しても動いているセッションは変わらず、このあと起動する作業セッションから効きます。"
                            </p>
                            {move || {
                                harnesses.error.get().map(|error| {
                                    view! { <Notice kind=NoticeKind::Error>{format!("ハーネスを取得できません：{error}")}</Notice> }
                                })
                            }}
                            <Show when=move || harnesses.data.with(|h| h.as_ref().is_some_and(|h| h.choices.is_empty() && h.selected.is_empty()))>
                                <p class="weak">"選べるハーネスはありません。すべての企画が組み込みのハーネスで動きます。"</p>
                            </Show>
                            <ul class="cards">
                                <For
                                    each=move || projects.get()
                                    key=|project| project.clone()
                                    children=move |(id, name)| {
                                        view! { <HarnessRow harnesses=harnesses id=id name=name /> }
                                    }
                                />
                            </ul>
                        </section>
                        <section class="card" aria-label="セッションの実際の設定">
                            <SectionTitle>"セッションが使っているモデルと推論の強さ"</SectionTitle>
                            <Show when=move || sessions.with(Vec::is_empty)>
                                <p class="weak">"モデルや推論の強さが分かるセッションはありません。"</p>
                            </Show>
                            <ul class="cards">
                                <For
                                    each=move || sessions.get()
                                    key=|row| row.clone()
                                    children=|row| {
                                        view! {
                                            <li>
                                                <p>{row.name}</p>
                                                <p class="meta">
                                                    {(!row.origin.is_empty()).then(|| format!("{}　", row.origin))}
                                                    {format!("モデル {}・推論の強さ {}", row.model, row.effort)}
                                                </p>
                                            </li>
                                        }
                                    }
                                />
                            </ul>
                        </section>
                    </div>
                }
                .into_any()
            }
        }}
    }
}

/// 企画1件の指定。直していない間は、保存してある値を追いかける。
#[component]
fn ProjectRow(
    shared: Shared,
    values: StoredValue<AgentDefaults>,
    id: ProjectId,
    name: String,
) -> impl IntoView {
    let saved = memo({
        let id = id.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| models::saved(s, &id))
                    .unwrap_or_default()
            })
        }
    });
    let edit = RwSignal::new(None::<Choice>);
    // 保存が反映されて手元と同じになったら、保存してある値を追いかけるのに戻る。
    effect(move |_| {
        let saved = saved.get();
        if edit.with_untracked(|e| e.as_ref() == Some(&saved)) {
            edit.set(None);
        }
    });
    let shown = memo(move |_| edit.get().unwrap_or_else(|| saved.get()));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 保存できたら手応えを出す。もう一度選び直すまで出しておく（#357）。
    let saved_note = RwSignal::new(false);

    let save = move |_| {
        let target = SettingsTarget::Project(id.clone());
        let Choice { model, effort } = shown.get_untracked();
        busy.set(true);
        error.set(None);
        saved_note.set(false);
        spawn_local(async move {
            // 保存した値は、出来事のストリームでスナップショットに届く。
            let result = client::set_agent_settings(target, model, effort).await;
            saved_note.try_set(result.is_ok());
            error.try_set(result.err().map(|e| e.to_string()));
            busy.try_set(false);
        });
    };

    view! {
        <li>
            <p>{name.clone()}</p>
            <div class="reading-row">
                <label class="meta">
                    "モデル "
                    <select
                        aria-label=format!("{name} のモデル")
                        on:change=change_fn(move |ev| {
                            let value = event_target_value(&ev);
                            let model = (!value.is_empty()).then_some(value);
                            let next = values
                                .with_value(|v| models::with_model(v, &shown.get_untracked(), model));
                            edit.set(Some(next));
                            saved_note.set(false);
                        })
                    >
                        {move || {
                            let current = shown.get().model;
                            let options = values
                                .with_value(|v| models::model_options(v, current.as_deref()));
                            view! {
                                <option value="" prop:selected=current.is_none()>{models::INHERIT}</option>
                                {options
                                    .into_iter()
                                    .map(|model| {
                                        let on = current.as_ref() == Some(&model);
                                        view! {
                                            <option value=model.clone() prop:selected=on>{model.clone()}</option>
                                        }
                                    })
                                    .collect_view()}
                            }
                        }}
                    </select>
                </label>
                <label class="meta">
                    "推論の強さ "
                    <select
                        aria-label=format!("{name} の推論の強さ")
                        on:change=change_fn(move |ev| {
                            let effort = models::parse_effort(&event_target_value(&ev));
                            edit.set(Some(Choice { effort, ..shown.get_untracked() }));
                            saved_note.set(false);
                        })
                    >
                        {move || {
                            let current = shown.get();
                            let options = values.with_value(|v| models::effort_options(v, &current));
                            view! {
                                <option value="" prop:selected=current.effort.is_none()>{models::INHERIT}</option>
                                {options
                                    .into_iter()
                                    .map(|effort| {
                                        let on = current.effort == Some(effort);
                                        view! {
                                            <option value=effort.as_str() prop:selected=on>{effort.as_str()}</option>
                                        }
                                    })
                                    .collect_view()}
                            }
                        }}
                    </select>
                </label>
                <button
                    type="button"
                    disabled=move || busy.get() || shown.get() == saved.get()
                    on:click=click_fn(save)
                >
                    {move || if busy.get() { "保存中…" } else { "保存" }}
                </button>
                {move || saved_note.get().then(|| view! { <span class="hint" role="status">"保存しました"</span> })}
            </div>
            {move || {
                error.get().map(|error| {
                    view! { <Notice kind=NoticeKind::Error>{format!("保存できません：{error}")}</Notice> }
                })
            }}
        </li>
    }
}

/// 企画1件のハーネス。直していない間は、保存してある値を追いかける。
#[component]
fn HarnessRow(harnesses: Loaded<HarnessesResponse>, id: ProjectId, name: String) -> impl IntoView {
    let saved = memo({
        let id = id.clone();
        move |_| {
            harnesses
                .data
                .with(|h| h.as_ref().and_then(|h| models::selected_harness(h, &id)))
        }
    });
    let edit = RwSignal::new(None::<Option<deck_api::HarnessRef>>);
    let shown = memo(move |_| edit.get().unwrap_or_else(|| saved.get()));
    let options = memo(move |_| {
        let current = shown.get();
        harnesses.data.with(|h| {
            h.as_ref()
                .map(|h| models::harness_options(h, current.as_ref()))
                .unwrap_or_default()
        })
    });
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved_note = RwSignal::new(false);

    let save = move |_| {
        let project = id.clone();
        let harness = shown.get_untracked();
        busy.set(true);
        error.set(None);
        saved_note.set(false);
        spawn_local(async move {
            match client::set_project_harness(project, harness).await {
                Ok(response) => {
                    harnesses.data.try_set(Some(response));
                    edit.try_set(None);
                    saved_note.try_set(true);
                }
                Err(e) => {
                    error.try_set(Some(e.to_string()));
                }
            }
            busy.try_set(false);
        });
    };

    view! {
        <li>
            <p>{name.clone()}</p>
            <div class="reading-row">
                <label class="meta">
                    "ハーネス "
                    <select
                        aria-label=format!("{name} のハーネス")
                        on:change=change_fn(move |ev| {
                            let value = event_target_value(&ev);
                            let next = options.with_untracked(|o| models::parse_harness(o, &value));
                            edit.set(Some(next));
                            saved_note.set(false);
                        })
                    >
                        {move || {
                            let current = shown.get();
                            view! {
                                <option value="" prop:selected=current.is_none()>{models::BUILT_IN_HARNESS}</option>
                                {options
                                    .get()
                                    .into_iter()
                                    .map(|option| {
                                        let on = current.as_ref() == Some(&option.harness);
                                        view! {
                                            <option value=option.value prop:selected=on>{option.label}</option>
                                        }
                                    })
                                    .collect_view()}
                            }
                        }}
                    </select>
                </label>
                <button
                    type="button"
                    disabled=move || busy.get() || shown.get() == saved.get()
                    on:click=click_fn(save)
                >
                    {move || if busy.get() { "保存中…" } else { "保存" }}
                </button>
                {move || saved_note.get().then(|| view! { <span class="hint" role="status">"保存しました"</span> })}
            </div>
            {move || {
                error.get().map(|error| {
                    view! { <Notice kind=NoticeKind::Error>{format!("保存できません：{error}")}</Notice> }
                })
            }}
        </li>
    }
}
