//! 企画の設定。上のバーの歯車から開く。Active の切り替え、アイコンの変更、種類のタグの付け外し、
//! AI を動かす PC とデータの PC、Claude のアカウント（#646）、dot の書き込みの承認、判断待ちの上限
//! （#272）、予定（#843）、mod の設定、画面から足した企画を外すところ（#419）を置く。

use deck_api::{
    IdempotencyKey, ProjectId, SetIdeaConfidenceSettingRequest, SetSlowRunSettingRequest,
    SlowRunThreshold,
};
use leptos::prelude::*;

use crate::answer::limits;
use crate::base::RetryKey;
use crate::cards;
use crate::claude_accounts::{self as accounts, Pick as AccountPick};
use crate::client;
use crate::deck;
use crate::ideas;
use crate::reconnect;
use crate::route;
use crate::sync::Shared;
use crate::view::add_project::{AddProjectHint, RemoveProjectPanel};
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
                    "この画面の項目は、選ぶとすぐ保存され「保存しました」と出ます。予定・mod の設定・精査の確度のしきい値・「遅い」の分は、書き終えてから保存のボタンで保存します。"
                </p>
                <ActivePanel shared=shared project=project.get_value() />
                <IconPanel project=project.get_value() has_icon=has_icon />
                <KindPanel shared=shared project=project.get_value() kinds=kinds />
                <HostPanel project=project.get_value() />
                <ClaudeAccountPanel project=project.get_value() />
                <DotApprovalPanel shared=shared project=project.get_value() />
                <AttentionLimitPanel project=project.get_value() />
                <IdeaConfidencePanel project=project.get_value() />
                <SlowRunPanel shared=shared project=project.get_value() />
                <SchedulesPanel shared=shared project=project.get_value() />
                <ModSettings project=project.get_value() pick=pick />
                <AddProjectHint />
                <p class="weak project-models-link">
                    "Agent のモデルと推論の強さは "
                    <a href=route::MODELS_HREF>"モデルと推論"</a>
                    " で決める。"
                </p>
                <RemoveProjectPanel project=project.get_value() />
                }
                .into_any()
            }
        }}
    }
}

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
    // 設定のファイルから消えた企画（#2220）は、切り替えても動かないので、わけと戻し方だけを出す。
    let idle = memo({
        let project = project.clone();
        move |_| {
            snapshot.with(|s| {
                let idle = s.as_ref().and_then(|s| deck::idle(s, &project));
                idle.map(|idle| (idle.reason.clone(), idle.can_add_again))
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
        {move || idle.get().map(|(why, can_add_again)| view! {
            <Notice kind=NoticeKind::Warn>
                {why}
                {can_add_again.then(|| view! { " "<a href=route::NEW_PROJECT_HREF>"企画を足す画面"</a> })}
            </Notice>
        })}
        <div class="actions" style=move || idle.with(Option::is_some).then_some("display: none")>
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

/// 精査の確度のしきい値（#203）。既定は未設定で、未設定なら何も自動で進まない。
#[component]
fn IdeaConfidencePanel(project: ProjectId) -> impl IntoView {
    let settings = load(client::fetch_idea_confidence_settings);
    let project = StoredValue::new(project);
    // 今のしきい値。取れるまでは `None`（未設定は `Some(None)`）。
    let current = memo(move |_| {
        settings.data.with(|list| {
            list.as_ref().map(|list| {
                let mine = list
                    .settings
                    .iter()
                    .find(|s| s.project == project.get_value());
                mine.and_then(|s| s.threshold)
            })
        })
    });
    // 打ちかけの値。打っていなければ今の値を出す。
    let draft = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    // 失敗した保存を押し直すときは、同じ鍵で送る（届いていたら、二重に保存されない）。
    let sent = StoredValue::new(None::<(Option<u8>, IdempotencyKey)>);
    let save = move |threshold: Option<u8>| {
        if busy.get_untracked() {
            return;
        }
        let key = match sent.get_value() {
            Some((value, key)) if value == threshold => key,
            _ => client::new_key(),
        };
        sent.set_value(Some((threshold, key.clone())));
        busy.set(true);
        error.set(None);
        saved.set(false);
        let request = SetIdeaConfidenceSettingRequest {
            project: project.get_value(),
            threshold,
            idempotency_key: key,
        };
        spawn_local(async move {
            match client::set_idea_confidence_setting(&request).await {
                Ok(updated) => {
                    sent.try_update_value(|sent| *sent = None);
                    settings.data.try_update(|list| {
                        if let Some(list) = list {
                            list.settings.retain(|s| s.project != updated.project);
                            list.settings.push(updated);
                        }
                    });
                    draft.try_set(None);
                    saved.try_set(true);
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };
    let locked = move || busy.get() || current.get().is_none();
    view! {
        <details class="fold" open=true data-ui="idea-confidence-panel">
            <summary>"精査の確度のしきい値"</summary>
            <p>{move || current.get().map(ideas::threshold_text)}</p>
            <label>
                "しきい値（0〜100） "
                <input
                    type="number"
                    min="0"
                    max="100"
                    step="1"
                    disabled=locked
                    prop:value=move || {
                        draft.get().unwrap_or_else(|| {
                            current.get().flatten().map_or_else(String::new, |n| n.to_string())
                        })
                    }
                    on:input=change_fn(move |ev| {
                        saved.set(false);
                        draft.set(Some(event_target_value(&ev)));
                    })
                />
            </label>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || locked() || draft.with(Option::is_none)
                    on:click=click_fn(move |_| {
                        match ideas::parse_threshold(&draft.get_untracked().unwrap_or_default()) {
                            Ok(threshold) => save(Some(threshold)),
                            Err(why) => error.set(Some(why.to_owned())),
                        }
                    })
                >
                    "保存"
                </button>
                <button
                    type="button"
                    disabled=move || busy.get() || current.get().flatten().is_none()
                    on:click=click_fn(move |_| save(None))
                >
                    "しきい値をなしにする"
                </button>
            </div>
            <p class="hint">
                "確度は AI の自己申告の目安で、権限の境界ではありません。しきい値に届いた Idea に自動で付くのは「精査済み」の印までで、採用はしません。届かない Idea は判断待ちに出ます。"
            </p>
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || settings.error.get().or_else(|| error.get()).map(|message| view! {
                <p class="notice notice-error" role="alert">{message}</p>
            })}
        </details>
    }
}

/// 実行を「遅い」と出すまでの時間（#1769）。既定・分の指定・警告しないから選ぶ。実行は止めない。
#[component]
fn SlowRunPanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let settings = load(client::fetch_slow_run_settings);
    let project = StoredValue::new(project);
    // 今の設定と既定の分。取れるまでは `None`（保存していなければ中が `None`）。
    let current = memo(move |_| {
        settings.data.with(|list| {
            list.as_ref().map(|list| {
                let mine = list
                    .settings
                    .iter()
                    .find(|s| s.project == project.get_value());
                (mine.and_then(|s| s.threshold), list.default_minutes)
            })
        })
    });
    // 打ちかけの値。打っていなければ今の値を出す。
    let draft = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    // 失敗した保存を押し直すときは、同じ鍵で送る。
    let retry = StoredValue::new(RetryKey::<Option<SlowRunThreshold>>::default());
    let save = move |threshold: Option<SlowRunThreshold>| {
        if busy.get_untracked() {
            return;
        }
        let Some(key) = retry.try_update_value(|retry| retry.key_for(&threshold, client::new_key))
        else {
            return;
        };
        busy.set(true);
        error.set(None);
        saved.set(false);
        let request = SetSlowRunSettingRequest {
            project: project.get_value(),
            threshold,
            idempotency_key: key,
        };
        spawn_local(async move {
            match client::set_slow_run_setting(&request).await {
                Ok(updated) => {
                    retry.try_update_value(RetryKey::clear);
                    settings.data.try_update(|list| {
                        if let Some(list) = list {
                            list.settings.retain(|s| s.project != updated.project);
                            list.settings.push(updated);
                        }
                    });
                    draft.try_set(None);
                    saved.try_set(true);
                    reread_state(shared).await;
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };
    let locked = move || busy.get() || current.get().is_none();
    let chosen = move || current.get().and_then(|c| c.0);
    view! {
        <details class="fold" open=true data-ui="slow-run-panel">
            <summary>"「遅い」の警告"</summary>
            <p>{move || current.get().map(|(threshold, default)| ideas::slow_run_text(threshold, default))}</p>
            <label>
                "分（1以上） "
                <input
                    type="number"
                    min="1"
                    step="1"
                    disabled=locked
                    prop:value=move || {
                        draft.get().unwrap_or_else(|| match chosen() {
                            Some(SlowRunThreshold::Minutes(minutes)) => minutes.to_string(),
                            _ => String::new(),
                        })
                    }
                    on:input=change_fn(move |ev| {
                        saved.set(false);
                        draft.set(Some(event_target_value(&ev)));
                    })
                />
            </label>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || locked() || draft.with(Option::is_none)
                    on:click=click_fn(move |_| {
                        match ideas::parse_slow_minutes(&draft.get_untracked().unwrap_or_default()) {
                            Ok(minutes) => save(Some(SlowRunThreshold::Minutes(minutes))),
                            Err(why) => error.set(Some(why.to_owned())),
                        }
                    })
                >
                    "保存"
                </button>
                <button
                    type="button"
                    disabled=move || busy.get() || chosen().is_none()
                    on:click=click_fn(move |_| save(None))
                >
                    {move || current.get().map_or_else(
                        || "既定に戻す".to_owned(),
                        |(_, default)| format!("既定（{default}分）に戻す"),
                    )}
                </button>
                <button
                    type="button"
                    disabled=move || locked() || chosen() == Some(SlowRunThreshold::Off)
                    on:click=click_fn(move |_| save(Some(SlowRunThreshold::Off)))
                >
                    "警告しない"
                </button>
            </div>
            <p class="hint">
                "作業セッションが「作業中」のまま続いた時間で比べます。警告を出すだけで、実行は止めません。"
            </p>
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || settings.error.get().or_else(|| error.get()).map(|message| view! {
                <p class="notice notice-error" role="alert">{message}</p>
            })}
        </details>
    }
}

/// 状態を取り直して、看板のカードの `slow_at` を新しい設定の値にする。サービスは設定を変えても
/// 知らせないためである。取れなければ、次に状態を読み直すときに変わる。
async fn reread_state(shared: Shared) {
    // 取る間に出来事が手元を進めたら、古い応答は捨ててもう一度取る。
    for _ in 0..3 {
        let Ok((fetched, _)) = client::fetch_state().await else {
            return;
        };
        let current = shared
            .snapshot
            .with_untracked(|s| s.as_ref().map(|s| s.rev));
        let connection = shared.connection.get_untracked();
        if reconnect::take_fetched(&connection, current, fetched.rev) {
            shared.snapshot.set(Some(fetched));
            return;
        }
    }
}
