//! 企画のマージキュー。待っている件を外せ、merge したあとと終わった件も出す。並びは Actions のキューが
//! ラベルを付けた順に決めるので、ここでは変えない。カードの「キューに入れる」も置く。表示はサービスの出来事（状態の取り直し）で変わる。

use deck_api::{GitHubItem, ProjectId, REVIEW_SCORES_DAYS};
use leptos::prelude::*;

use crate::cards::{self, QueueLine, ReviewLine};
use crate::client;
use crate::markdown::safe_external;
use crate::review_scores::{self, ScoreRow};
use crate::sync::Shared;
use crate::view::icons::{bot_icon, merge_icon};
use crate::view::markdown::markdown_view;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Show, click_fn, memo, spawn_local};

/// 企画のマージキュー。案C のとおり看板の上の帯にたたんで置き、「開く」で中身を出す。
/// キューに件がなければ出さない。
#[component]
pub fn MergeQueueBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let lines = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| cards::queue_lines(s, &project.0))
                .unwrap_or_default()
        })
    });
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let open = RwSignal::new(false);
    let active = memo(move |_| lines.with(|l| l.iter().filter(|l| !l.finished).count()));
    // 帯に出す、先頭の件の番号と状態。
    let head = memo(move |_| {
        lines.with(|l| {
            l.iter().find(|l| !l.finished).map(|line| {
                let number = line.title.split_whitespace().next().unwrap_or_default();
                format!("{number} {}", line.state)
            })
        })
    });
    view! {
        <Show when=move || lines.with(|l| !l.is_empty())>
            <section class="queue-band" class:open=move || open.get() data-ui="merge-queue">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=move || open.get().to_string()
                    on:click=click_fn(move |_| open.update(|o| *o = !*o))
                >
                    {merge_icon()}
                    <span class="queue-band-title">
                        {move || match active.get() {
                            0 => "マージキュー 処理中の件なし".to_owned(),
                            n => format!("マージキュー 処理中 {n} 件"),
                        }}
                    </span>
                    {move || head.get().map(|text| view! { <span class="chip chip-info">{text}</span> })}
                    <span class="queue-band-open">{move || if open.get() { "閉じる" } else { "開く" }}</span>
                </button>
                <Show when=move || open.get()>
                    <ol class="queue-lines">
                        <For
                            each=move || lines.get()
                            key=|line| line.clone()
                            children=move |line| view! { <QueueRow line=line error=error busy=busy /> }
                        />
                    </ol>
                </Show>
                {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
            </section>
        </Show>
    }
}

/// 企画のレビュー（独立レビューと、キューに入れるかの bot の判断）。マージキューの帯とは別の帯に
/// たたんで置き、「開く」で中身を出す。件がなければ出さない。
#[component]
pub fn PrReviewBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let scores_project = StoredValue::new(project.clone());
    let lines = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| cards::review_lines(s, &project.0))
                .unwrap_or_default()
        })
    });
    let open = RwSignal::new(false);
    let active = memo(move |_| lines.with(|l| l.iter().filter(|l| !l.finished).count()));
    // 帯に出す、一番上の件の番号と状態。
    let head = memo(move |_| {
        lines.with(|l| {
            l.iter().find(|l| !l.finished).map(|line| {
                let number = line.title.split_whitespace().next().unwrap_or_default();
                format!("{number} {}", line.state)
            })
        })
    });
    view! {
        <Show when=move || lines.with(|l| !l.is_empty())>
            <section class="queue-band" class:open=move || open.get() data-ui="pr-reviews">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=move || open.get().to_string()
                    on:click=click_fn(move |_| open.update(|o| *o = !*o))
                >
                    {bot_icon()}
                    <span class="queue-band-title">
                        {move || match active.get() {
                            0 => "レビュー 進行中の件なし".to_owned(),
                            n => format!("レビュー 進行中 {n} 件"),
                        }}
                    </span>
                    {move || head.get().map(|text| view! { <span class="chip chip-info">{text}</span> })}
                    <span class="queue-band-open">{move || if open.get() { "閉じる" } else { "開く" }}</span>
                </button>
                <Show when=move || open.get()>
                    <ol class="queue-lines">
                        <For
                            each=move || lines.get()
                            key=|line| line.clone()
                            children=move |line| view! { <ReviewRow line=line /> }
                        />
                    </ol>
                    <ReviewScoresFold project=scores_project.get_value() />
                </Show>
            </section>
        </Show>
    }
}

/// レビュー担当ごとの採点表（#565）。たたんで置き、初めて開いたときに直近
/// [`REVIEW_SCORES_DAYS`] 日の分を読む。開き直すたびに読み直す。
#[component]
fn ReviewScoresFold(project: ProjectId) -> impl IntoView {
    let rows = RwSignal::new(None::<Vec<ScoreRow>>);
    let error = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    let path = review_scores::api_path(Some(&project), REVIEW_SCORES_DAYS);
    let load = move |path: String| {
        if loading.get_untracked() {
            return;
        }
        loading.set(true);
        spawn_local(async move {
            match client::fetch_review_scores(&path).await {
                Ok(scores) => {
                    rows.try_set(Some(review_scores::rows(&scores)));
                    error.try_set(scores.error.map(|e| format!("記録を読めません：{e}")));
                }
                Err(e) => {
                    error.try_set(Some(format!("採点表を取得できません：{e}")));
                }
            }
            loading.try_set(false);
        });
    };
    let toggle = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        if details.has_attribute("open") {
            load(path.clone());
        }
    };
    view! {
        <details class="review-scores" data-ui="review-scores" on:toggle=toggle>
            <summary>{format!("レビュー担当の採点表（直近 {REVIEW_SCORES_DAYS} 日）")}</summary>
            {move || match rows.get() {
                None if loading.get() => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                None => ().into_any(),
                Some(rows) if rows.is_empty() => {
                    view! { <p class="weak">"この期間のレビューの記録はまだない"</p> }.into_any()
                }
                Some(rows) => view! {
                    <p class="weak">
                        "的中率は差し戻しのあと差分が直された割合、見落とし率は通したあとで戻された PR の割合。件数が少ないうちは割合がぶれる"
                    </p>
                    <div class="review-scores-table scroll-x" tabindex="0" role="region" aria-label="レビュー担当ごとの採点表">
                        <table>
                            <thead>
                                <tr>
                                    <th>"担当"</th>
                                    <th class="num">"的中率"</th>
                                    <th class="num">"見落とし率"</th>
                                    <th>"件数"</th>
                                </tr>
                            </thead>
                            <tbody>{rows.into_iter().map(score_row).collect_view()}</tbody>
                        </table>
                    </div>
                }
                .into_any(),
            }}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}

fn score_row(row: ScoreRow) -> impl IntoView {
    let ScoreRow {
        reviewer,
        hit,
        miss,
        counts,
        declined,
        kinds,
    } = row;
    view! {
        <tr data-ui="review-score">
            <td class="review-scores-who">{reviewer}</td>
            <td class="num">{hit}</td>
            <td class="num">{miss}</td>
            <td>
                <span>{counts}</span>
                {declined.map(|text| view! { <span class="weak">{text}</span> })}
                {kinds.map(|text| view! { <span class="weak">{text}</span> })}
            </td>
        </tr>
    }
}

#[component]
fn ReviewRow(line: ReviewLine) -> impl IntoView {
    let ReviewLine {
        id,
        title,
        url,
        state,
        detail,
        record,
        finished,
    } = line;
    view! {
        <li class=if finished { "queue-line weak" } else { "queue-line" } data-ui="review-line" data-ui-key=id.0.clone()>
            <a href=safe_external(url) target="_blank" rel="noopener noreferrer">{title}</a>
            <span class="badge">{state}</span>
            {detail.map(|d| view! { <span class="weak">{d}</span> })}
            {record.map(|text| view! {
                <details class="review-record" data-ui="review-record">
                    <summary>"レビューの記録"</summary>
                    {markdown_view(&text)}
                </details>
            })}
        </li>
    }
}

fn run(
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    task: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    busy.set(true);
    error.set(None);
    spawn_local(async move {
        if let Err(message) = task.await {
            error.try_set(Some(message));
        }
        busy.try_set(false);
    });
}

#[component]
fn QueueRow(
    line: QueueLine,
    error: RwSignal<Option<String>>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let QueueLine {
        id,
        title,
        url,
        state,
        message,
        waiting,
        finished,
        ..
    } = line;
    let remove = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            run(busy, error, async move {
                client::remove_merge_queue_entry(&id)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("外せません：{e}"))
            });
        }
    };
    view! {
        <li class=if finished { "queue-line weak" } else { "queue-line" } data-ui="queue-line" data-ui-key=id.0.clone()>
            <a href=safe_external(url) target="_blank" rel="noopener noreferrer">{title}</a>
            <span class="badge">{state}</span>
            {message.map(|m| view! { <span class="weak">{m}</span> })}
            {waiting.then(|| view! {
                <span class="actions">
                    <button type="button" disabled=move || busy.get() on:click=click_fn(remove)>"外す"</button>
                </span>
            })}
        </li>
    }
}

/// カードの「キューに入れる」。入れると Actions のキューが CI のあと merge し、本番にも入るので、確かめてから入れる。
#[component]
pub fn EnqueueButton(project: ProjectId, pr: GitHubItem) -> impl IntoView {
    let asking = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let number = pr.number().0;
    let confirm = move |_| {
        let (project, pr) = (project.clone(), pr.clone());
        run(busy, error, async move {
            let result = client::enqueue_pr(&project, &pr)
                .await
                .map(|_| ())
                .map_err(|e| format!("キューに入れられません：{e}"));
            asking.try_set(false);
            result
        });
    };
    view! {
        <span class="actions" data-ui="enqueue">
            {move || if asking.get() {
                view! {
                    <span class="weak">{format!("#{number} を入れると、Actions のキューが CI を通して merge し、本番にも入る")}</span>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(confirm.clone())>"入れる"</button>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| asking.set(false))>"やめる"</button>
                }
                .into_any()
            } else {
                view! {
                    <button type="button" on:click=click_fn(move |_| asking.set(true))>"キューに入れる"</button>
                }
                .into_any()
            }}
        </span>
        {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
    }
}
