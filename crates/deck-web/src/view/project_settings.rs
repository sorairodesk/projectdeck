//! 企画の設定。上のバーの歯車から開く。Active の切り替え、アイコンの変更、種類のタグの付け外し、
//! AI を動かす PC とデータの PC、Claude のアカウント（#646）、dot の書き込みの承認、判断待ちの上限
//! （#272）、予定（#843）、mod の設定を置く。

use deck_api::ProjectId;
use leptos::prelude::*;

use crate::answer::limits;
use crate::cards;
use crate::claude_accounts::{self as accounts, Pick as AccountPick};
use crate::client;
use crate::deck;
use crate::route;
use crate::sync::Shared;
use crate::view::dot_approval::DotApprovalPanel;
use crate::view::host_panel::HostPanel;
use crate::view::icon_panel::IconPanel;
use crate::view::kind_panel::KindPanel;
use crate::view::load::load;
use crate::view::mod_settings::ModSettings;
use crate::view::parts::{BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle};
use crate::view::pick::Pick;
use crate::view::schedules::SchedulesPanel;
use crate::view::small::{Show, change_fn, click_fn, memo, spawn_local};

#[component]
pub fn ProjectSettingsPage(shared: Shared, project: ProjectId, pick: Pick) -> impl IntoView {
    let summary = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| (p.name.clone(), cards::icon_url(p).is_some()))
            })
        }
    });
    let kinds = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.kinds.clone())
                    .unwrap_or_default()
            })
        }
    });
    // 本文は名前が変わったときだけ作り直す。アイコンを変えても、入力中の mod の設定は残る。
    let name = memo(move |_| summary.with(|s| s.as_ref().map(|s| s.0.clone())));
    let loaded = memo(move |_| shared.snapshot.with(Option::is_some));
    let has_icon = memo(move |_| summary.with(|s| matches!(s, Some((_, true)))));
    let deck = route::works_href(&project);
    let project = StoredValue::new(project);
    view! {
        {move || match (loaded.get(), name.get()) {
            (false, _) => view! { <Loading /> }.into_any(),
            (true, None) => view! {
                <a class="button" href=route::HOME_HREF>"← Projects"</a>
                <p class="weak">"この企画は見つかりません。"</p>
            }
            .into_any(),
            (true, Some(name)) => {
                let href = deck.clone();
                view! {
                <PageHead>
                    <BackLink href=href label=name />
                    <PageTitle>"企画の設定"</PageTitle>
                </PageHead>
                // 保存の作法を先に書く（#360）。選ぶ欄はすぐ保存し、予定と mod の設定だけはボタンで保存する。
                <p class="hint">
                    "この画面の項目は、選ぶとすぐ保存され「保存しました」と出ます。予定と mod の設定だけは、書き終えてから保存のボタンで保存します。"
                </p>
                <ActivePanel shared=shared project=project.get_value() />
                <IconPanel project=project.get_value() has_icon=has_icon />
                <KindPanel shared=shared project=project.get_value() kinds=kinds />
                <HostPanel project=project.get_value() />
                <ClaudeAccountPanel project=project.get_value() />
                <DotApprovalPanel shared=shared project=project.get_value() />
                <AttentionLimitPanel project=project.get_value() />
                <SchedulesPanel shared=shared project=project.get_value() />
                <ModSettings project=project.get_value() pick=pick />
                <AddProjectHint />
                <p class="weak">
                    "Agent のモデルと推論の強さは "
                    <a href=route::MODELS_HREF>"モデルと推論"</a>
                    " で決める。"
                </p>
                }
                .into_any()
            }
        }}
    }
}

/// 企画の増やし方（#345）。企画はサービスの設定ファイルからしか生まれないので、Web では作れないことと、
/// 設定ファイルへの足し方を出す。Web から作れるようにするのは別の Issue で扱う。
#[component]
fn AddProjectHint() -> impl IntoView {
    view! {
        <details class="fold" data-ui="add-project">
            <summary>"企画を増やすには"</summary>
            <p class="hint">
                "企画は、Web からは作れません。サービスの設定ファイル（config.json）の projects に1件足して、サービスを起動し直すと、企画の一覧に出ます。"
            </p>
            <pre class="add-project-sample"><code>{ADD_PROJECT_SAMPLE}</code></pre>
            <p class="hint">
                "id は英数字と - _ . で書きます。GitHub Project の看板を使う企画は、board（owner と number）も足します。ほかの項目は、リポジトリ直下の config.example.json が見本です。"
            </p>
        </details>
    }
}

/// [`AddProjectHint`] に出す、projects に足す1件の見本。
const ADD_PROJECT_SAMPLE: &str = r#"{
  "id": "my-project",
  "name": "企画の名前",
  "column": "todo",
  "repos": [{ "owner": "リポジトリの持ち主", "name": "リポジトリの名前" }]
}"#;

/// 企画の Active を切り替える。非アクティブの企画は上のバーの帯から外れ、一覧の後ろに並ぶ。
#[component]
fn ActivePanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let snapshot = shared.snapshot;
    let active = memo({
        let project = project.clone();
        move |_| {
            snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .is_some_and(|p| p.active)
            })
        }
    });
    let switching = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 非アクティブにする前に、もう一度押してもらう（#365）。誤って押しても企画が帯から消えない。
    let confirming = RwSignal::new(false);
    let toggle = move |next: bool| {
        let project = project.clone();
        confirming.set(false);
        switching.set(true);
        error.set(None);
        spawn_local(async move {
            match client::set_project_active(&project, next).await {
                // 出来事のストリームを待たずに、応答を画面に当てる。
                Ok(updated) => snapshot.update(|s| {
                    if let Some(s) = s {
                        deck::put_project(s, updated);
                    }
                }),
                Err(failure) => error.set(Some(failure.to_string())),
            }
            switching.set(false);
        });
    };
    let toggle = StoredValue::new(toggle);
    let press = move |_| {
        if active.get_untracked() {
            confirming.set(true);
        } else {
            toggle.with_value(|toggle| toggle(true));
        }
    };
    view! {
        <div class="actions">
            <span>{move || if active.get() { "Active" } else { "非アクティブ" }}</span>
            <Show
                when=move || confirming.get()
                fallback=move || view! {
                    <button type="button" disabled=move || switching.get() on:click=click_fn(press)>
                        {move || if active.get() { "非アクティブにする" } else { "アクティブにする" }}
                    </button>
                }
            >
                <span class="hint">"上のバーの帯から外れ、企画の一覧では後ろに並びます。"</span>
                <button
                    type="button"
                    disabled=move || switching.get()
                    on:click=click_fn(move |_| toggle.with_value(|toggle| toggle(false)))
                >
                    "非アクティブにする"
                </button>
                <button type="button" on:click=click_fn(move |_| confirming.set(false))>"やめる"</button>
            </Show>
        </div>
        {move || error.get().map(|message| view! {
            <Notice kind=NoticeKind::Error>{format!("切り替えに失敗しました：{message}")}</Notice>
        })}
    }
}

/// 作業セッションを動かす Claude のアカウント（#646）。選ぶとすぐ保存する。アカウントは設定の隣の
/// `claude-accounts.json` に書いたものから選び、書いていなければ書き方の案内だけを出す。
#[component]
fn ClaudeAccountPanel(project: ProjectId) -> impl IntoView {
    let loaded = load(client::fetch_claude_accounts);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    // 保存できなかったときに、選ぶ欄を前の値で描き直すための印。
    let redraw = RwSignal::new(0u32);
    let project = StoredValue::new(project);
    // 選択肢と今の選択。取れるまでは `None`。アカウントを1つも書いていなければ空の選択肢。
    let choices = memo(move |_| {
        loaded.data.with(|r| {
            r.as_ref().map(|r| {
                let id = project.get_value();
                if r.accounts.is_empty() {
                    return (Vec::new(), String::new());
                }
                (accounts::options(r, &id), accounts::current(r, &id).value())
            })
        })
    });
    let save = move |pick: AccountPick| {
        let id = project.get_value();
        let (account, default_login) = pick.request();
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            match client::set_project_claude_account(id, account, default_login).await {
                Ok(updated) => {
                    loaded.data.set(Some(updated));
                    saved.set(true);
                }
                Err(failure) => {
                    error.set(Some(failure.to_string()));
                    redraw.update(|n| *n += 1);
                }
            }
            busy.set(false);
        });
    };
    view! {
        <details class="fold" open=true data-ui="claude-account-panel">
            <summary>"Claude のアカウント"</summary>
            {move || match (redraw.track(), choices.get()).1 {
                None => None,
                Some((list, _)) if list.is_empty() => Some(view! {
                    <p class="hint">
                        "サービスの設定ファイルの隣の claude-accounts.json にアカウントを書くと、ここで企画ごとに選べます。書いていなければ、作業セッションはその PC の既定のログインで動きます。"
                    </p>
                }.into_any()),
                Some((list, now)) => Some(view! {
                    <label>
                        "作業セッションを動かすアカウント "
                        <select
                            aria-label="Claude のアカウント"
                            disabled=move || busy.get()
                            on:change=change_fn(move |ev| {
                                if let Some(pick) = AccountPick::parse(&event_target_value(&ev)) {
                                    save(pick);
                                }
                            })
                        >
                            {list.into_iter().map(|(value, label)| {
                                let on = value == now;
                                view! { <option value=value prop:selected=on>{label}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <p class="hint">
                        "次に起動する作業セッションから効きます。変えると、前のセッションを再開できないことがあります。"
                    </p>
                }.into_any()),
            }}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || loaded.error.get().or_else(|| error.get()).map(|message| view! {
                <p class="notice notice-error" role="alert">{message}</p>
            })}
        </details>
    }
}

/// 判断待ちの上限と1日の目安（#272）。選ぶとすぐ保存する。いま止めていれば、その理由と戻る条件も出す。
#[component]
fn AttentionLimitPanel(project: ProjectId) -> impl IntoView {
    let limits = load(client::fetch_attention_limits);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    let project = StoredValue::new(project);
    // 今の値（上限・目安、既定の上限）。取れるまでは `None`。
    let current = memo(move |_| {
        limits.data.with(|limits| {
            limits.as_ref().map(|limits| {
                let mine = limits::limit_of(limits, &project.get_value());
                (
                    mine.map(|l| l.hold_limit),
                    mine.and_then(|l| l.daily_target),
                    limits.default_hold_limit,
                )
            })
        })
    });
    let held = memo(move |_| {
        limits.data.with(|limits| {
            limits
                .as_ref()
                .and_then(|limits| limits::held_of(limits, &project.get_value()))
                .map(limits::held_text)
        })
    });
    let save = move |hold: Option<u32>, target: Option<u32>| {
        let id = project.get_value();
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            match client::set_attention_limit(id, hold, target).await {
                Ok(updated) => {
                    limits.data.set(Some(updated));
                    saved.set(true);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
            busy.set(false);
        });
    };
    let options = |list: Vec<(String, String)>, now: String| {
        list.into_iter()
            .map(|(value, label)| {
                let on = value == now;
                view! { <option value=value prop:selected=on>{label}</option> }
            })
            .collect_view()
    };
    let value = |n: Option<u32>| n.map_or_else(|| limits::UNSET.to_owned(), |n| n.to_string());
    view! {
        <details class="fold" open=true data-ui="attention-limit-panel">
            <summary>"判断待ちの上限"</summary>
            <label>
                "開いている判断待ちがこの数に届いたら、新しい作業の始まりを止める "
                <select
                    aria-label="判断待ちの上限"
                    disabled=move || busy.get() || current.get().is_none()
                    on:change=change_fn(move |ev| {
                        let target = current.get_untracked().and_then(|c| c.1);
                        save(limits::parse_choice(&event_target_value(&ev)), target);
                    })
                >
                    {move || current.get().map(|(hold, _, default)| {
                        options(limits::hold_options(hold, default), value(hold))
                    })}
                </select>
            </label>
            <label>
                "1日に答える数の目安 "
                <select
                    aria-label="1日に答える数の目安"
                    disabled=move || busy.get() || current.get().is_none()
                    on:change=change_fn(move |ev| {
                        let hold = current.get_untracked().and_then(|c| c.0);
                        save(hold, limits::parse_choice(&event_target_value(&ev)));
                    })
                >
                    {move || current.get().map(|(_, target, _)| {
                        options(limits::target_options(target), value(target))
                    })}
                </select>
            </label>
            <p class="hint">
                "止めるのは、Todo の Track の dot への知らせと、前の Track を待つ Track の自動の開始です。動いている作業と、dot が頼まれて始める作業は止めません。上限を下回れば戻ります。1日の目安は今は表示と記録だけです。"
            </p>
            {move || held.get().map(|text| view! {
                <p class="notice notice-amber" role="status" data-ui="attention-held">{text}</p>
            })}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || limits.error.get().or_else(|| error.get()).map(|message| view! {
                <p class="notice notice-error" role="alert">{message}</p>
            })}
        </details>
    }
}
