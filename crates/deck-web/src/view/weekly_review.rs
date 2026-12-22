//! 週ごとの振り返り（#230 の最初の段）。「全体の流れ」のページの、もう1つの見せ方。
//!
//! 1週間の判断、終わった Track と止まった Track、作業の PR の失敗、Track ごとの時間の使い方と判断に
//! かかった時間（#254）、判断の答え合わせ（#216）、Deck が動かした分の費用（#229）、まだ答えていない
//! 判断待ちを1枚に並べる。いちばん上には、前の週に
//! 残っていたものの今（「前の週から」、#230 の次の段）を出す。文と数は [`crate::weekly_review`]。

use deck_api::{
    ProjectId, Timestamp, WeeklyDecision, WeeklyIncident, WeeklyPicks, WeeklyReview, WeeklyTrack,
};
use leptos::prelude::*;

use crate::client;
use crate::markdown::safe_external;
use crate::route;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::{local_time, utc_offset_secs};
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
    // 来週の材料を頼んでいる間と、頼めなかったとき（通信の失敗）の文。
    let picking = RwSignal::new(false);
    let picks_failure = RwSignal::new(None::<String>);
    let ask_picks = Callback::new(move |redo: bool| {
        let Some(current) = data.get_untracked() else {
            return;
        };
        let request = review::picks_request(&current, redo);
        let mine = serial.get_value();
        picking.set(true);
        picks_failure.set(None);
        spawn_local(async move {
            let result = client::ask_weekly_picks(&request).await;
            picking.try_set(false);
            // 頼んでいる間に期間や企画を変えたら、古い答えで上書きしない。
            if serial.try_get_value() != Some(mine) {
                return;
            }
            match result {
                Ok(found) => {
                    data.try_set(Some(found));
                }
                Err(failure) => {
                    picks_failure.try_set(Some(format!("来週の材料を選べませんでした：{failure}")));
                }
            }
        });
    });
    effect(move |_| {
        project.track();
        days.track();
        load();
    });
    let projects = memo(move |_| {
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
                "1週間に決めた判断、終わった Track と止まった Track、PR の失敗、Track ごとの時間の使い方、判断にかかった時間、判断の答え合わせ、Deck が動かした分の費用、まだ答えていない判断待ちを1枚に並べます。"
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
                                on:click=click_fn(move |_| days.set(d))
                            >
                                {review::days_label(d)}
                            </button>
                        })
                        .collect_view()}
                </div>
                <label class="weekly-project">
                    "企画 "
                    <select on:change=change_fn(on_project)>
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
                <button type="button" disabled=move || loading.get() on:click=click_fn(move |_| load())>
                    "取り直す"
                </button>
            </div>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || match data.get() {
                None => view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                }
                .into_any(),
                Some(found) => view! {
                    <ReviewBody
                        review=found
                        name_of=name_of
                        picking=picking
                        picks_failure=picks_failure
                        ask_picks=ask_picks
                    />
                }
                .into_any(),
            }}
        </div>
    }
}

#[component]
fn ReviewBody(
    review: WeeklyReview,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
    picking: RwSignal<bool>,
    picks_failure: RwSignal<Option<String>>,
    ask_picks: Callback<bool>,
) -> impl IntoView {
    let counts = review::counts(&review);
    let picks = review.picks.clone();
    let breakdown = review::incident_breakdown(&review);
    let time_use = review::time_use_section(&review);
    let follow_up = review::follow_up_section(&review);
    let (since, until, scope) = (review.since, review.until, review.project.clone());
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
        {follow_up.map(|section| view! { <FollowUpSection section=section name_of=name_of /> })}
        <PicksSection picks=picks picking=picking failure=picks_failure ask=ask_picks />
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
        {time_use.map(|section| view! { <TimeUseSection section=section name_of=name_of /> })}
        <DecisionTimeSection since=since until=until project=scope.clone() name_of=name_of />
        <CalibrationSection since=since until=until project=scope.clone() />
        <CostSection since=since until=until project=scope name_of=name_of />
    }
}

/// 「前の週から」の節（#230）。前の週に残っていたものの数と、まだ残っているものを並べ、片付いたものは
/// 畳む。前の週の写しがなければ出さない。
#[component]
fn FollowUpSection(
    section: review::FollowUpSection,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let review::FollowUpSection {
        summary,
        remaining,
        settled,
    } = section;
    let done = (!settled.is_empty()).then(|| {
        let count = settled.len();
        view! {
            <li>
                <details class="fold" data-ui="weekly-follow-up-settled">
                    <summary>{format!("片付いた {count} 件")}</summary>
                    <ul class="weekly-lines">
                        {settled.into_iter().map(|l| view! { <FollowUpRow line=l name_of=name_of /> }).collect_view()}
                    </ul>
                </details>
            </li>
        }
    });
    view! {
        <section class="weekly-section" data-ui="weekly-follow-up">
            <h2>"前の週から"</h2>
            <p class="meta">{summary}</p>
            <ul class="weekly-lines">
                {remaining.into_iter().map(|l| view! { <FollowUpRow line=l name_of=name_of /> }).collect_view()}
                {done}
            </ul>
        </section>
    }
}

/// AI が選んだ来週の材料の節（#230）。ボタンで頼んだときだけ選ぶ。各材料から根拠の判断待ち・Track・PR
/// へ移れる。
#[component]
fn PicksSection(
    picks: Option<WeeklyPicks>,
    picking: RwSignal<bool>,
    failure: RwSignal<Option<String>>,
    ask: Callback<bool>,
) -> impl IntoView {
    let label = review::picks_button_label(picks.as_ref());
    let redo = label == "選び直す";
    let (lines, reason) = match &picks {
        Some(found) => (review::pick_lines(found), found.error.clone()),
        None => (Vec::new(), None),
    };
    let empty = (picks.is_none()).then_some("まだ選んでいません。");
    view! {
        <section class="weekly-section" data-ui="weekly-picks">
            <h2>{review::PICKS_TITLE}</h2>
            <p class="meta">
                "振り返りの項目から、来週考える材料を Claude が選びます。根拠の項目へ移って確かめてください。"
            </p>
            {reason.map(|m| view! { <Notice kind=NoticeKind::Warn>{m}</Notice> })}
            {move || failure.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            <ul class="weekly-lines">
                {empty.map(|m| view! { <li class="weak">{m}</li> })}
                {lines.into_iter().map(|line| view! { <PickRow line=line /> }).collect_view()}
            </ul>
            <p>
                <button type="button" disabled=move || picking.get() on:click=click_fn(move |_| ask.run(redo))>
                    {label}
                </button>
                {move || picking.get().then(|| view! {
                    <span class="weak loading">
                        <span class="spinner" aria-hidden="true"></span>
                        "選んでいます…（数分かかることがあります）"
                    </span>
                })}
            </p>
        </section>
    }
}

#[component]
fn PickRow(line: review::PickLine) -> impl IntoView {
    let evidence = line
        .evidence
        .into_iter()
        .enumerate()
        .map(|(n, (label, link))| {
            let link = match link {
                review::FollowUpLink::Decision(id) => {
                    view! { <a href=route::attention_href(&id)>{label}</a> }.into_any()
                }
                review::FollowUpLink::Track(Some(project)) => {
                    view! { <a href=route::works_href(&project)>{label}</a> }.into_any()
                }
                review::FollowUpLink::Track(None) => view! { <span>{label}</span> }.into_any(),
                review::FollowUpLink::Pr(url) => view! {
                    <a href=safe_external(url) target="_blank" rel="noopener noreferrer">{label}</a>
                }
                .into_any(),
            };
            view! { {(n > 0).then_some(" · ")}{link} }
        })
        .collect_view();
    view! {
        <li class="weekly-line">
            <strong>{line.title}</strong>
            <span>{line.reason}</span>
            <span class="meta">"根拠："{evidence}</span>
        </li>
    }
}

#[component]
fn FollowUpRow(
    line: review::FollowUpLine,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let title = match line.link {
        review::FollowUpLink::Decision(id) => {
            view! { <a href=route::attention_href(&id)>{line.label}</a> }.into_any()
        }
        review::FollowUpLink::Track(Some(project)) => {
            view! { <a href=route::works_href(&project)>{line.label}</a> }.into_any()
        }
        review::FollowUpLink::Track(None) => {
            view! { <span class="weak">{line.label}</span> }.into_any()
        }
        review::FollowUpLink::Pr(url) => view! {
            <a href=safe_external(url) target="_blank" rel="noopener noreferrer">{line.label}</a>
        }
        .into_any(),
    };
    let meta = match &line.project {
        Some(project) => format!("{} · {}", line.state, name_of(project)),
        None => line.state,
    };
    view! {
        <li class="weekly-line">
            {title}
            <span class="meta">{meta}</span>
        </li>
    }
}

/// 費用の節（#229）。振り返りと同じ期間で費用の台帳を読み、合計と費用の多い Track を出す。
/// 稼働状況の「今のブロックの費用」は Claude Code 全体の分で、こちらは Deck が動かした分だけ。
#[component]
fn CostSection(
    since: Timestamp,
    until: Timestamp,
    project: Option<ProjectId>,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let found = RwSignal::new(None::<Result<review::WeeklyLedger, String>>);
    let path = crate::cost_ledger::api_path(since, until);
    spawn_local(async move {
        let result = client::fetch_cost_ledger_at(&path)
            .await
            .map(|ledger| review::weekly_ledger(&ledger, project.as_ref()))
            .map_err(|failure| format!("費用の台帳を取得できません：{failure}"));
        found.try_set(Some(result));
    });
    let body = move || match found.get() {
        None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
        Some(Err(message)) => view! { <Notice kind=NoticeKind::Warn>{message}</Notice> }.into_any(),
        Some(Ok(ledger)) => {
            let total = match ledger.total {
                Some(line) => view! { <p data-ui="weekly-cost-total">{line}</p> }.into_any(),
                None => view! { <p class="weak">"この期間に Deck が動かした分はありません。"</p> }
                    .into_any(),
            };
            let more = (ledger.more > 0).then(|| {
                view! { <li class="weak">{format!("ほか {} 件は稼働状況の費用の台帳にあります。", ledger.more)}</li> }
            });
            view! {
                {total}
                <ul class="weekly-lines" data-ui="weekly-cost-tracks">
                    {ledger.tracks.into_iter().map(|t| {
                        let meta = match &t.project {
                            Some(p) => format!("{} · {}", name_of(p), t.line),
                            None => t.line.clone(),
                        };
                        let title = match &t.project {
                            Some(p) => view! { <a href=route::works_href(p)>{t.label.clone()}</a> }.into_any(),
                            None => view! { <span>{t.label.clone()}</span> }.into_any(),
                        };
                        view! {
                            <li class="weekly-line">
                                {title}
                                <span class="meta">{meta}</span>
                            </li>
                        }
                    }).collect_view()}
                    {more}
                </ul>
            }
            .into_any()
        }
    };
    view! {
        <section class="weekly-section" data-ui="weekly-cost">
            <h2>"費用"</h2>
            {body}
            <p class="hint">"Deck が動かしたセッションの分。Claude Code がターンごとに出す API の単価での目安で、サブスクリプションの請求とは一致しない"</p>
        </section>
    }
}

/// 時間の使い方の節（#254）。Track ごとに、判断待ちと止まりで待っていた時間と列にいた時間を1行で並べる。
/// 待っていた時間の長い順で、はじめの数件のあとは畳む。前の版のサービスで行がなければ出さない。
#[component]
fn TimeUseSection(
    section: review::WeeklyTimeUseSection,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let review::WeeklyTimeUseSection { shown, folded } = section;
    let rest = (!folded.is_empty()).then(|| {
        let count = folded.len();
        view! {
            <li>
                <details class="fold" data-ui="weekly-time-use-more">
                    <summary>{format!("ほか {count} 件")}</summary>
                    <ul class="weekly-lines">
                        {folded.into_iter().map(|l| view! { <TimeUseRow line=l name_of=name_of /> }).collect_view()}
                    </ul>
                </details>
            </li>
        }
    });
    view! {
        <section class="weekly-section" data-ui="weekly-time-use">
            <h2>"時間の使い方"</h2>
            <ul class="weekly-lines">
                {shown.into_iter().map(|l| view! { <TimeUseRow line=l name_of=name_of /> }).collect_view()}
                {rest}
            </ul>
            <p class="hint">"判断待ちと止まりで待っていた時間の長い順。判断の流れ・任せる範囲・確認の待ちを見直すための数字で、人の評価には使いません。"</p>
        </section>
    }
}

#[component]
fn TimeUseRow(
    line: review::TimeUseLine,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let title = if line.listed {
        view! { <a href=route::works_href(&line.project)>{line.label}</a> }.into_any()
    } else {
        view! { <span class="weak">{line.label}</span> }.into_any()
    };
    let meta = format!("{} · {}", name_of(&line.project), line.line);
    view! {
        <li class="weekly-line">
            {title}
            <span class="meta">{meta}</span>
        </li>
    }
}

/// 判断にかかった時間の節（#254）。振り返りと同じ期間で、最初に見てから答えるまでの時間を長い順に並べる。
/// 見た記録のない判断は、0分とせず「分からない」件数で出す。
#[component]
fn DecisionTimeSection(
    since: Timestamp,
    until: Timestamp,
    project: Option<ProjectId>,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let found = RwSignal::new(None::<Result<review::DecisionTimeSection, String>>);
    let path = review::decision_times_path(since, until, project.as_ref());
    spawn_local(async move {
        let result = client::fetch_time_use_at(&path)
            .await
            .map(|report| review::decision_time_section(&report))
            .map_err(|failure| format!("判断にかかった時間を取得できません：{failure}"));
        found.try_set(Some(result));
    });
    let body = move || match found.get() {
        None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
        Some(Err(message)) => view! { <Notice kind=NoticeKind::Warn>{message}</Notice> }.into_any(),
        Some(Ok(review::DecisionTimeSection {
            summary,
            shown,
            folded,
        })) => {
            let rest = (!folded.is_empty()).then(|| {
                let count = folded.len();
                view! {
                    <li>
                        <details class="fold" data-ui="weekly-decision-time-more">
                            <summary>{format!("ほか {count} 件")}</summary>
                            <ul class="weekly-lines">
                                {folded.into_iter().map(|l| view! { <DecisionTimeRow line=l name_of=name_of /> }).collect_view()}
                            </ul>
                        </details>
                    </li>
                }
            });
            let rows = (!shown.is_empty()).then(|| {
                view! {
                    <ul class="weekly-lines">
                        {shown.into_iter().map(|l| view! { <DecisionTimeRow line=l name_of=name_of /> }).collect_view()}
                        {rest}
                    </ul>
                }
            });
            view! {
                <p class="meta">{summary}</p>
                {rows}
            }
            .into_any()
        }
    };
    view! {
        <section class="weekly-section" data-ui="weekly-decision-time">
            <h2>"判断にかかった時間"</h2>
            {body}
            <p class="hint">"最初に見てから答えるまでの時間の長い順。数えるのは「決めた判断」のうち、利用者が答えたもの（取り下げを含む）です。権限の確認と、Deck が閉じたものは数えません。知らせ方や判断の流れを見直すための数字で、人の評価には使いません。"</p>
        </section>
    }
}

#[component]
fn DecisionTimeRow(
    line: review::DecisionTimeLine,
    name_of: impl Fn(&ProjectId) -> String + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let mut meta = vec![line.span];
    if let Some(project) = &line.project {
        meta.push(name_of(project));
    }
    meta.push(format!("{} に回答", local_time(line.answered_at)));
    view! {
        <li class="weekly-line">
            <a href=route::attention_href(&line.attention)>{line.ask}</a>
            <span class="meta">{meta.join(" · ")}</span>
        </li>
    }
}

/// 判断の答え合わせの節（#216）。採用の的中率・見送りの取りこぼし率・未回答の数を、合計と週ごとに出す。
/// 割合はいつも件数と一緒に出す。
#[component]
fn CalibrationSection(
    since: Timestamp,
    until: Timestamp,
    project: Option<ProjectId>,
) -> impl IntoView {
    let found = RwSignal::new(None::<Result<review::CalibrationSection, String>>);
    let path = review::calibration_path(review::calibration_weeks(since, until), project.as_ref());
    spawn_local(async move {
        let result = client::fetch_calibration_stats(&path)
            .await
            .map(|stats| review::calibration_section(&stats, utc_offset_secs()))
            .map_err(|failure| format!("答え合わせの集計を取得できません：{failure}"));
        found.try_set(Some(result));
    });
    let row = |l: review::CalibrationLine| {
        view! {
            <li class="weekly-line">
                <span>{l.label}</span>
                <span class="meta">{l.line}</span>
            </li>
        }
    };
    let body = move || match found.get() {
        None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
        Some(Err(message)) => view! { <Notice kind=NoticeKind::Warn>{message}</Notice> }.into_any(),
        Some(Ok(section)) if section.total.is_empty() => view! {
            <p class="weak">{format!("{}に聞いた答え合わせはありません。", section.period)}</p>
        }
        .into_any(),
        Some(Ok(section)) => view! {
            <p class="meta">{section.period}</p>
            <ul class="weekly-lines" data-ui="weekly-calibration-total">
                {section.total.into_iter().map(row).collect_view()}
            </ul>
            <h3>"週ごと"</h3>
            <ul class="weekly-lines" data-ui="weekly-calibration-weeks">
                {section.weeks.into_iter().map(row).collect_view()}
            </ul>
        }
        .into_any(),
    };
    view! {
        <section class="weekly-section" data-ui="weekly-calibration">
            <h2>"判断の答え合わせ"</h2>
            {body}
            <p class="hint">"週に1回の答え合わせで聞いたもの。短い期間を選んでも、直近4週は数えます。採用と見送りの基準を見直すための数字で、人の評価には使いません。"</p>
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
        meta.push("Deck が閉じた".to_owned());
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
