//! 「Issue と PR」のタブ：読む作業を選ぶ一覧と、作業の Issue と PR（deck-ui の `reading`）。

use crate::view::small::{click_fn, memo};
use deck_api::{IdeaTriage, PrDetail, PrFile, Timestamp, WorkDetail, WorkRef};
use leptos::prelude::*;

use crate::cards::{self, ReadingGroup, ReadingLine, column_class, column_label};
use crate::client;
use crate::markdown::safe_external;
use crate::route;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::parts::{BackLink, Chip, Loading, PageHead, priority_chip, tag_row};
use crate::view::session::WorkSessions;
use crate::view::time::{local_date, local_time, now, utc_offset_secs};

/// 読む作業を選ぶ一覧。企画ごとに、作業を列の色のプレートで並べ、列の名前も添える。
#[component]
pub fn ReadingPage(shared: Shared) -> impl IntoView {
    let groups = memo(move |_| {
        shared
            .snapshot
            .with(|s| s.as_ref().map(cards::reading_groups))
    });
    view! {
        <div class="pick">
            {move || match groups.get() {
                None => view! { <Loading /> }.into_any(),
                Some(groups) if groups.is_empty() => {
                    view! { <p class="weak">"読める作業がありません。"</p> }.into_any()
                }
                Some(groups) => view! {
                    <p class="weak">"読む作業を選んでください。"</p>
                    {groups.into_iter().map(|group| view! { <PickGroup group=group /> }).collect_view()}
                }
                .into_any(),
            }}
        </div>
    }
}

#[component]
fn PickGroup(group: ReadingGroup) -> impl IntoView {
    let ReadingGroup { name, lines } = group;
    view! {
        <section class="pick-group">
            <h2 class="pick-name">{name}</h2>
            <ul class="pick-lines">
                {lines.into_iter().map(pick_line).collect_view()}
            </ul>
        </section>
    }
}

fn pick_line(line: ReadingLine) -> impl IntoView {
    let ReadingLine {
        href,
        issue,
        title,
        column,
    } = line;
    view! {
        <li>
            <a class=format!("plate pick-line {}", column_class(column)) href=href>
                <span class="issue">{format!("#{issue}")}</span>
                <span class="pick-title">{title}</span>
                // 列は色だけで示さず、名前も書く（WCAG 1.4.1。#220）。
                <span class="column-mark pick-column">
                    <span class="dot" aria-hidden="true"></span>
                    {column_label(column)}
                </span>
            </a>
        </li>
    }
}

/// 作業1件の Issue と PR。省通信では差分を取らない。
#[component]
pub fn WorkPage(shared: Shared, work: WorkRef) -> impl IntoView {
    let mode = shared.mode;
    let sessions_of = work.clone();
    let failed_of = work.clone();
    // 押すたびに増やして、取り直すきっかけにする。
    let retries = RwSignal::new(0_u32);
    let loaded = load(move || {
        retries.track();
        let detail = mode.get().mode.detail();
        let work = work.clone();
        async move { client::fetch_work_detail(&work, detail).await }
    });
    view! {
        <PageHead>
            <BackLink href=route::READING_HREF label="作業の一覧へ" />
        </PageHead>
        <WorkSessions shared=shared work=sessions_of />
        {move || {
            loaded.error.get().map(|error| {
                let retry = Callback::new(move |()| {
                    // 取り直している間は「取得中…」を出す。
                    loaded.error.set(None);
                    retries.update(|n| *n = n.wrapping_add(1));
                });
                view! { <DetailFailed work=failed_of.clone() error=error retry=retry /> }
            })
        }}
        {move || match loaded.data.get() {
            None if loaded.error.with(Option::is_none) => view! {
                <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
            }
            .into_any(),
            None => ().into_any(),
            Some(detail) => view! { <Detail detail=detail /> }.into_any(),
        }}
    }
}

/// 作業の詳細を取れなかったとき。行き止まりにせず、取り直す・企画の設定を見る・GitHub で開くのどれかに進めるようにする。
/// 失敗の中身はサービスの言葉なので、「詳しく」に畳む。
#[component]
fn DetailFailed(work: WorkRef, error: String, retry: Callback<()>) -> impl IntoView {
    let settings = route::settings_href(&work.project);
    let github = cards::issue_url(&work);
    view! {
        <div class="notice notice-error notice-stack" role="alert" data-ui="work-detail-failed">
            <p>"この作業の詳細を GitHub から取得できませんでした。少し待って取り直すか、サービスの設定ファイル（config.json）のこの企画の repos にこのリポジトリが入っているかを確かめてください（企画の設定の「企画を増やすには」に書き方があります）。GitHub で直接開くこともできます。"</p>
            <details>
                <summary>"詳しく"</summary>
                <p>{error}</p>
            </details>
        </div>
        <div class="actions">
            <button type="button" on:click=click_fn(move |_| retry.run(()))>"取り直す"</button>
            <a class="button" href=settings>"企画の設定"</a>
            <a class="button" href=safe_external(github) target="_blank" rel="noopener noreferrer">"GitHub で開く"</a>
        </div>
    }
}

#[component]
fn Detail(detail: WorkDetail) -> impl IntoView {
    let WorkDetail {
        summary,
        body_markdown,
        pr,
        fetched_at,
    } = detail;
    let column = summary.column;
    let triage = summary.triage.clone();
    let fetched = format!(
        "{}/{}・GitHub から {} 取得",
        summary.work.repo.owner,
        summary.work.repo.name,
        cards::clock(fetched_at, now(), utc_offset_secs())
    );
    view! {
        <div class="reading">
            <article class=format!("card reading-card {}", column_class(column))>
                <h2 class="reading-number">{format!("要件 #{}", summary.work.issue.0)}</h2>
                <p class="reading-title">{summary.title}</p>
                <div class="reading-row">
                    <span class="column-mark">
                        <span class="dot" aria-hidden="true"></span>
                        {column_label(column)}
                    </span>
                    {priority_chip(summary.priority)}
                    {tag_row(deck_api::visible_tags(&summary.tags).map(str::to_owned).collect())}
                </div>
                <p class="weak">{fetched}</p>
                <hr />
                {markdown_view(&body_markdown)}
            </article>
            {triage.map(|triage| triage_card(triage, column_class(column)))}
            {match pr {
                Some(pr) => view! { <PrCard pr=pr column=column_class(column) /> }.into_any(),
                None => view! {
                    <article class=format!("card reading-card {}", column_class(column))>
                        <p class="weak">"この作業の PR はまだありません。"</p>
                    </article>
                }
                .into_any(),
            }}
        </div>
    }
}

/// ブラウザの時間帯での日付（年が今年でなければ年も）。
fn day_label(at: Timestamp) -> String {
    let day = local_date(at);
    if day.year == local_date(now()).year {
        format!("{}/{}", day.month, day.day)
    } else {
        format!("{}/{}/{}", day.year, day.month, day.day)
    }
}

/// Idea の精査と保留の記録（#163）。正本は Issue のコメントなので、コメントへの入口を付ける。
/// 精査の本文は AI が書いた Markdown で、Issue の本文と同じく安全な形でだけ描く。
/// 保留が続いているかは看板のカードの札が出す（サービスが決める）ので、ここでは記録として出すだけにする。
fn triage_card(triage: IdeaTriage, column: &'static str) -> impl IntoView {
    let IdeaTriage { review, hold } = triage;
    view! {
        <article class=format!("card reading-card {column}") data-ui="work-triage">
            <h2 class="reading-number">"精査と保留"</h2>
            {review.map(|review| {
                let (label, class) = cards::recommend_chip(review.recommend);
                let by = review.by.map(|by| format!("{by}・")).unwrap_or_default();
                let note = format!("{by}{}", local_time(review.at));
                view! {
                    <div class="reading-row">
                        <span class=class>{label}</span>
                        <span class="weak">{note}</span>
                        <a href=safe_external(review.url) target="_blank" rel="noopener noreferrer">"コメントを開く"</a>
                    </div>
                    {markdown_view(&review.text_markdown)}
                }
            })}
            {hold.map(|hold| {
                let line = format!("{} に戻す保留を置いた（{}）", day_label(hold.until), local_time(hold.at));
                view! {
                    <hr />
                    <div class="reading-row" data-ui="work-hold">
                        <span class="chip">"保留の記録"</span>
                        <span class="weak">{line}</span>
                        <a href=safe_external(hold.url) target="_blank" rel="noopener noreferrer">"コメントを開く"</a>
                    </div>
                    {hold.reason.map(|reason| view! { <p class="weak">{reason}</p> })}
                }
            })}
        </article>
    }
}

#[component]
fn PrCard(pr: PrDetail, column: &'static str) -> impl IntoView {
    let PrDetail {
        pr,
        title,
        body_markdown,
        files,
    } = pr;
    let additions: u32 = files.iter().map(|f| f.additions).sum();
    let deletions: u32 = files.iter().map(|f| f.deletions).sum();
    let head = pr
        .head_sha
        .as_deref()
        .map(|sha| format!("head {}・", &sha[..sha.len().min(7)]))
        .unwrap_or_default();
    let meta = format!("{head}{} ファイル　+{additions} −{deletions}", files.len());
    let selected = RwSignal::new(0_usize);
    let file_count = files.len();
    let files = StoredValue::new(files);
    view! {
        <article class=format!("card reading-card {column}")>
            <h2 class="reading-number">{format!("PR #{}", pr.number)}</h2>
            <p class="reading-title">{title}</p>
            <div class="reading-row">
                <Chip>{cards::pr_state_label(pr.state)}</Chip>
                <span class="weak">{meta}</span>
                <a href=safe_external(pr.url) target="_blank" rel="noopener noreferrer">"GitHub で開く"</a>
            </div>
            <hr />
            {markdown_view(&body_markdown)}
            {(file_count > 0).then(|| view! {
                <ul class="files" aria-label="変わったファイル">
                    {(0..file_count)
                        .map(|index| {
                            let label = files.with_value(|f| {
                                let f = &f[index];
                                format!("{}　+{} −{}", f.path, f.additions, f.deletions)
                            });
                            view! {
                                <li>
                                    <button
                                        type="button"
                                        class="file"
                                        class:on=move || selected.get() == index
                                        aria-pressed=move || (selected.get() == index).to_string()
                                        on:click=click_fn(move |_| selected.set(index))
                                    >
                                        {label}
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
                {move || files.with_value(|f| diff_view(&f[selected.get().min(file_count - 1)]))}
            })}
        </article>
    }
}

/// 1ファイルの差分。行の頭の記号で色を分け、長いものは途中で切る。
fn diff_view(file: &PrFile) -> AnyView {
    let Some(patch) = &file.patch else {
        return view! { <p class="weak">"このファイルの差分はありません。"</p> }.into_any();
    };
    let total = patch.lines().count();
    let lines: Vec<_> = patch
        .lines()
        .take(cards::DIFF_LINE_LIMIT)
        .map(|line| {
            let class = cards::diff_class(line);
            let text = format!("{line}\n");
            view! { <span class=class>{text}</span> }
        })
        .collect();
    view! {
        {file.truncation.is_some().then(|| view! {
            <p class="weak">"この差分はサービスが省略しています。GitHub で確かめてください。"</p>
        })}
        <pre class="diff">{lines}</pre>
        {(total > cards::DIFF_LINE_LIMIT).then(|| view! {
            <p class="weak">"長い差分の残りは省いています。GitHub で確かめてください。"</p>
        })}
    }
    .into_any()
}
