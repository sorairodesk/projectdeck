//! 「モデルと推論」のタブ。役割ごとの既定（#407）と企画ごとの指定を保存し、セッションが実際に使っている
//! 値を出す。選択肢はサービスの応答（`GET /v2/agent-defaults`）から作る。企画ごとのハーネス（#296、
//! `GET /v2/harnesses`）もここで選ぶ。

use crate::view::load::Loaded;
use deck_api::{
    AgentDefaults, HarnessesResponse, ProjectId, RoleModels, SessionRole, SetRoleModelRequest,
    SettingsTarget,
};
use leptos::prelude::*;

use crate::chat::role_label;
use crate::client;
use crate::models::{self, Choice, RoleCheck, RoleEdit};
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle};
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, memo, spawn_local};

#[component]
pub fn ModelsPage(shared: Shared) -> impl IntoView {
    let defaults = load(client::fetch_agent_defaults);
    let harnesses = load(client::fetch_harnesses);
    let roles = load(client::fetch_role_models);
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
                            <p class="hint">
                                "会話・Track・企画・ハーネスで決めていないときに使う値です（モデルと推論の強さは、別々に見ます）。保存しても、動いている会話は変わりません。このあと起動する会話から使います（bot は、次に起こしたときから）。"
                            </p>
                            {move || {
                                roles.error.get().map(|error| {
                                    view! { <Notice kind=NoticeKind::Error>{format!("今の既定を取得できません：{error}")}</Notice> }
                                })
                            }}
                            {move || {
                                roles.data.with(|r| r.as_ref().and_then(|r| r.read_only.clone())).map(|why| {
                                    view! { <Notice kind=NoticeKind::Info>{why}</Notice> }
                                })
                            }}
                            <Show when=move || roles.data.with(|r| r.as_ref().is_some_and(|r| r.unreadable))>
                                <Notice kind=NoticeKind::Error>
                                    "保存した既定（role-models.json）を読めないので、設定ファイルの値で動いています。ファイルを直すか消すまで、ここからは変えられません。"
                                </Notice>
                            </Show>
                            <ul class="cards">
                                {[SessionRole::Chat, SessionRole::Work, SessionRole::Coordinator]
                                    .map(|role| view! { <RoleRow roles=roles values=values role=role /> })
                                    .collect_view()}
                            </ul>
                            <p class="hint">
                                "Idea の下書きと一括の判定、アイコンの提案、独立レビューは、ここの値ではなく、サービスの設定ファイル（config.json の chat_model・coordinator_model）の値で動きます。"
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

/// モデルと推論の強さを選ぶ2つの欄。`unset` は「指定しない」の選択肢の文で、モデル、推論の強さの順。
#[component]
fn ChoiceFields(
    name: String,
    values: StoredValue<AgentDefaults>,
    shown: Memo<Choice>,
    unset: (String, &'static str),
    pick: impl Fn(Choice) + Copy + 'static,
) -> impl IntoView {
    let (unset_model, unset_effort) = unset;
    view! {
        <label class="meta">
            "モデル "
            <select
                aria-label=format!("{name} のモデル")
                on:change=change_fn(move |ev| {
                    let value = event_target_value(&ev);
                    let model = (!value.is_empty()).then_some(value);
                    pick(values.with_value(|v| models::with_model(v, &shown.get_untracked(), model)));
                })
            >
                {move || {
                    let current = shown.get().model;
                    let options = values.with_value(|v| models::model_options(v, current.as_deref()));
                    view! {
                        <option value="" prop:selected=current.is_none()>{unset_model.clone()}</option>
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
                    pick(Choice { effort, ..shown.get_untracked() });
                })
            >
                {move || {
                    let current = shown.get();
                    let options = values.with_value(|v| models::effort_options(v, &current));
                    view! {
                        <option value="" prop:selected=current.effort.is_none()>{unset_effort}</option>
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
    }
}

/// 役割1つの既定（#407）。変えられない相手には、今の値だけを出す。
#[component]
fn RoleRow(
    roles: Loaded<RoleModels>,
    values: StoredValue<AgentDefaults>,
    role: SessionRole,
) -> impl IntoView {
    let name = role_label(Some(role));
    let found = memo(move |_| {
        roles.data.with(|r| {
            r.as_ref()
                .and_then(|r| r.roles.iter().find(|r| r.role == role).cloned())
        })
    });
    let fixed = memo(move |_| {
        roles.data.with(|r| {
            r.as_ref()
                .is_none_or(|r| r.unreadable || r.read_only.is_some())
        })
    });
    let saved =
        memo(move |_| found.with(|r| r.as_ref().map(models::role_saved).unwrap_or_default()));
    let edit = RwSignal::new(None::<RoleEdit>);
    let error = RwSignal::new(None::<String>);
    // 別の役割の保存で届いた値が、選んでいる値と同じなら、もう保存してある。前の失敗の文も残さない。
    effect(move |_| {
        let saved = saved.get();
        if edit.with_untracked(|e| e.as_ref().is_some_and(|e| e.choice == saved)) {
            edit.set(None);
            error.set(None);
        }
    });
    let shown = memo(move |_| edit.get().map_or_else(|| saved.get(), |e| e.choice));
    let busy = RwSignal::new(false);
    let saved_note = RwSignal::new(false);
    let save = move |_| {
        let Some(sent) = edit.get_untracked() else {
            return;
        };
        busy.set(true);
        error.set(None);
        saved_note.set(false);
        spawn_local(async move {
            // 選び始めたあとにほかの画面で変わっていたら、上書きせずに知らせる。
            let result = match client::fetch_role_models().await {
                Ok(now) => match sent.check(&models::role_choice(&now, role)) {
                    RoleCheck::Write => {
                        let Choice { model, effort } = sent.choice.clone();
                        let request = SetRoleModelRequest {
                            role,
                            model,
                            effort,
                        };
                        client::set_role_model(request).await.map(|r| (r, true))
                    }
                    check => Ok((now, check == RoleCheck::Saved)),
                },
                Err(e) => Err(e),
            };
            match result {
                Ok((response, done)) => {
                    let now = models::role_choice(&response, role);
                    roles.data.try_set(Some(response));
                    // 別の役割の保存が先に届いて、上の effect が外していることもある。
                    let same =
                        |e: &Option<RoleEdit>| e.as_ref().is_none_or(|e| e.choice == sent.choice);
                    if done && edit.try_with_untracked(same) == Some(true) {
                        edit.try_set(None);
                        saved_note.try_set(true);
                    } else {
                        // 保存している間に選び直した値は、消さずに残す。次は、今受けた値と比べる。
                        edit.try_update(|e| {
                            if let Some(e) = e {
                                e.base = now;
                            }
                        });
                    }
                    if !done {
                        error.try_set(Some(models::ROLE_MOVED.into()));
                    }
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
            <p>{name}</p>
            <p class="meta">{move || found.with(|r| r.as_ref().map(models::role_line))}</p>
            {move || {
                if fixed.get() {
                    return None;
                }
                let unset = found.with_untracked(|r| r.as_ref().map(models::role_unset))?;
                Some(view! {
                    <div class="reading-row">
                        <ChoiceFields
                            name=name.to_string()
                            values=values
                            shown=shown
                            unset=(unset, models::EFFORT_UNSET)
                            pick=move |next| {
                                let now = edit.get_untracked();
                                edit.set(Some(RoleEdit::pick(now, saved.get_untracked(), next)));
                                saved_note.set(false);
                            }
                        />
                        <button
                            type="button"
                            aria-label=format!("{name} の既定を保存")
                            disabled=move || busy.get() || shown.get() == saved.get()
                            on:click=click_fn(save)
                        >
                            {move || if busy.get() { "保存中…" } else { "保存" }}
                        </button>
                        {move || saved_note.get().then(|| view! { <span class="hint" role="status">"保存しました"</span> })}
                    </div>
                })
            }}
            // 選んでいる値がもう保存してある値なら、保存は押せない。「もう一度保存してください」も出さない。
            {move || {
                error.get().filter(|_| shown.get() != saved.get()).map(|error| {
                    view! { <Notice kind=NoticeKind::Error>{format!("保存できません：{error}")}</Notice> }
                })
            }}
        </li>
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
                <ChoiceFields
                    name=name.clone()
                    values=values
                    shown=shown
                    unset=(models::INHERIT.into(), models::INHERIT)
                    pick=move |next| {
                        edit.set(Some(next));
                        saved_note.set(false);
                    }
                />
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
