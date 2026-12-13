//! 週ごとの振り返り（#230 の最初の段）。「全体の流れ」のページの、もう1つの見せ方。
//!
//! 1週間の判断、終わった Track と止まった Track、作業の PR の失敗、Claude の使った量、まだ答えて
//! いない判断待ちを1枚に並べる。文と数は [`crate::weekly_review`]。

use deck_api::{ProjectId, WeeklyDecision, WeeklyIncident, WeeklyReview, WeeklyTrack};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::markdown::safe_external;
use crate::route;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::time::{local_time, now};
use crate::weekly_review::{self as review, Count};

/// 振り返る日数の選び肢。
const DAY_CHOICES: [u32; 3] = [7, 14, 30];

#[component]
pub fn WeeklyReviewView(shared: Shared) -> impl IntoView {
    let snapshot = shared.snapshot;
    let project = RwSignal::new(None::<ProjectId>);
    let days = RwSignal::new(deck_api::WEEKLY_REVIEW_DAYS);
    let data = RwSignal::new(None::<WeeklyReview>);
    let error = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    // 読み込みの番号。古い問い合わせの答えが新しいものを上書きしないようにする。
    let serial = StoredValue::new(0u64);
    let load = move || {
        let path = review::api_path(project.get_untracked().as_ref(), days.get_untracked());
        let Some(mine) = serial.try_update_value(|n| {
            *n += 1;
            *n
        }) else {
            return;
        };
        loading.set(true);
        spawn_local(async move {
            let result = client::fetch_weekly_review(&path).await;
            if serial.try_get_value() != Some(mine) {
                return;
            }
            loading.try_set(false);
            match result {
                Ok(found) => {
                    data.try_set(Some(found));
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(format!("振り返りを取得できません：{failure}")));
                }
            }
        });
    };
    Effect::new(move |_| {
        project.track();
        days.track();
        load();
    });
    let projects = Memo::new(move |_| {
        snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.projects
                        .iter()
                        .map(|p| (p.id.clone(), p.name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let on_project = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        project.set((!value.is_empty()).then_some(ProjectId(value)));
    };
    let name_of = move |id: &ProjectId| snapshot.with(|s| review::project_name(s.as_ref(), id));

    view! {
        <div class="weekly-review" data-ui="weekly-review">
            <p class="weak flow-about">
                "1週間に決めた判断、終わった Track と止まった Track、PR の失敗、Claude の使った量、まだ答えていない判断待ちを1枚に並べます。"
            </p>
            <div class="weekly-filters">
                <div class="tabs" role="group" aria-label="期間">
                    {DAY_CHOICES
                        .into_iter()
                        .map(|d| view! {
                            <button
                                type="button"
                                class="tab"
                                class:on=move || days.get() == d
                                aria-pressed=move || (days.get() == d).to_string()
                                on:click=move |_| days.set(d)
                            >
                                {review::days_label(d)}
                            </button>
                        })
                        .collect_view()}
                </div>
                <label class="weekly-project">
                    "企画 "
                    <select on:change=on_project>
                        <option value="" selected=move || project.with(Option::is_none)>"すべて"</option>
                        {move || projects
                            .get()
                            .into_iter()
                            .map(|(id, name)| {
                                let value = id.0.clone();
                                view! {
                                    <option
                                        value=value
                                        selected=move || project.with(|p| p.as_ref() == Some(&id))
                                    >
                                        {name}
                                    </option>
                                }
                            })
                            .collect_view()}
                    </select>
                </label>
                <button type="button" disabled=move || loading.get() on:click=move |_| load()>
                    "取り直す"
                </button>
            </div>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || match data.get() {
                None => view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                }
                .into_any(),
                Some(found) => view! { <ReviewBody review=found name_of=name_of /> }.into_any(),
            }}
        </div>
    }
}

#[component]
fn ReviewBody(
    review: WeeklyReview,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let counts = review::counts(&review);
    let breakdown = review::incident_breakdown(&review);
    let cost = review
        .cost
        .as_ref()
        .map(|cost| review::cost_line(cost, review.since, now()));
    let period = format!(
        "{} 〜 {}",
        local_time(review.since),
        local_time(review.until)
    );
    let WeeklyReview {
        decisions,
        pending,
        tracks_done,
        tracks_stalled,
        incidents,
        incidents_error,
        ..
    } = review;
    view! {
        <p class="meta weekly-period">{period}</p>
        <ul class="weekly-counts">
            {counts.into_iter().map(|c: Count| view! {
                <li class:warn=c.warn>
                    <span class="weekly-count">{c.value}</span>
                    <span class="weekly-count-label">{c.label}</span>
                </li>
            }).collect_view()}
        </ul>
        <Section title="止まった Track" empty="止まった Track はありません。">
            {tracks_stalled.into_iter().map(|t| view! { <TrackRow track=t name_of=name_of /> }).collect_view()}
        </Section>
        <Section title="PR の失敗" empty="この期間に記録した失敗はありません。">
            {incidents_error.map(|m| view! { <li><Notice kind=NoticeKind::Warn>{m}</Notice></li> })}
            {breakdown.map(|b| view! { <li class="weak">{b}</li> })}
            {incidents.into_iter().map(|i| view! { <IncidentRow incident=i name_of=name_of /> }).collect_view()}
        </Section>
        <Section title="答えていない判断待ち" empty="答えを待っている判断はありません。">
            {pending.into_iter().map(|d| view! { <DecisionRow decision=d name_of=name_of /> }).collect_view()}
        </Section>
        <Section title="決めた判断" empty="この期間に決めた判断はありません。">
            {decisions.into_iter().map(|d| view! { <DecisionRow decision=d name_of=name_of /> }).collect_view()}
        </Section>
        <Section title="終わった Track" empty="この期間に終わった Track はありません。">
            {tracks_done.into_iter().map(|t| view! { <TrackRow track=t name_of=name_of /> }).collect_view()}
        </Section>
        <section class="weekly-section">
            <h2>"Claude の使った量"</h2>
            {match cost {
                Some(line) => view! { <p>{line}</p> }.into_any(),
                None => view! { <p class="weak">"使った量を数えられませんでした。"</p> }.into_any(),
            }}
        </section>
    }
}

/// 見出しと行の並び。行がなければ `empty` の文を出す。
#[component]
fn Section(title: &'static str, empty: &'static str, children: Children) -> impl IntoView {
    let rows = children().into_any();
    view! {
        <section class="weekly-section">
            <h2>{title}</h2>
            <ul class="weekly-lines">
                {rows}
                <li class="weak weekly-empty">{empty}</li>
            </ul>
        </section>
    }
}

#[component]
fn TrackRow(
    track: WeeklyTrack,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let href = route::works_href(&track.project);
    let meta = format!(
        "{} · 最後に動いたのは {}",
        name_of(&track.project),
        local_time(track.updated_at)
    );
    view! {
        <li class="weekly-line">
            <a href=href>{track.title}</a>
            <span class="meta">{meta}</span>
        </li>
    }
}

#[component]
fn IncidentRow(
    incident: WeeklyIncident,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let url = format!(
        "https://github.com/{}/{}/pull/{}",
        incident.repo.owner, incident.repo.name, incident.pr.0
    );
    let checks = (!incident.failed_checks.is_empty())
        .then(|| format!("落ちた検査：{}", incident.failed_checks.join("、")));
    let meta = format!(
        "{} · {} · {}",
        incident.kind.label(),
        name_of(&incident.project),
        local_time(incident.at)
    );
    view! {
        <li class="weekly-line">
            <a href=safe_external(url) target="_blank" rel="noopener noreferrer">
                {format!("#{} {}", incident.pr.0, incident.title)}
            </a>
            <span class="meta">{meta}</span>
            {checks.map(|c| view! { <span class="weak">{c}</span> })}
            {incident.reason.map(|r| view! { <span class="weak weekly-reason">{r}</span> })}
        </li>
    }
}

#[component]
fn DecisionRow(
    decision: WeeklyDecision,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let at = decision.resolved_at.unwrap_or(decision.created_at);
    let mut meta = vec![decision.kind_label.clone()];
    if let Some(project) = &decision.project {
        meta.push(name_of(project));
    }
    meta.push(local_time(at));
    if decision.by_deck {
        meta.push("Deck が決めた".to_owned());
    }
    let title = match &decision.session {
        Some(session) => {
            view! { <a href=route::session_href(session)>{decision.title.clone()}</a> }.into_any()
        }
        None => view! { <span>{decision.title.clone()}</span> }.into_any(),
    };
    view! {
        <li class="weekly-line">
            {title}
            <span class="meta">{meta.join(" · ")}</span>
            {decision.answer.map(|a| view! { <span class="weekly-answer">"答え："{a}</span> })}
        </li>
    }
}
