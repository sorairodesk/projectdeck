//! 企画の「進捗」。企画の履歴（Issue の列の移動、PR の作成と merge、報告の投稿）を、期間で切らずに
//! 出す。全体の流れと同じく新しいものを上に並べ、下の「古い履歴を読み込む」で読み足す（#338）。
//!
//! 動画か画像を持つ報告は発言の形で中に出し、文字だけの項目は1行にする。行を押すと元
//! （GitHub の Issue・PR か、Deck のスレッド）を開く。

use deck_api::{
    HistoryContent, HistoryLineKind, ProjectHistory, ProjectId, ReportMediaKind, ThreadPost,
    ThreadRoute,
};
use leptos::prelude::*;

use crate::client;
use crate::markdown::safe_external;
use crate::outbox::Fetches;
use crate::reports::{self, Row, Target};
use crate::route;
use crate::sync::Shared;
use crate::view::load::paced;
use crate::view::small::{For, Memo, Show, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

#[component]
pub fn HistoryPage(shared: Shared, project: ProjectId) -> impl IntoView {
    let works = route::works_href(&project);
    let activity = route::activity_href(&project);
    let project = StoredValue::new(project);
    let history = RwSignal::new(None::<ProjectHistory>);
    let error = RwSignal::new(None::<String>);
    let loading_first = RwSignal::new(false);
    let loading_older = RwSignal::new(false);
    // 最初のページの取り直しで、どの応答を当てるか。
    let fetches = StoredValue::new(Fetches::default());
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    // 出来事が届くたびに変わる値。
    let pulse = memo(move |_| {
        shared
            .timeline
            .with(|live| (live.generation, live.entries.len()))
    });
    let name = memo(move |_| {
        let project = project.get_value();
        shared
            .snapshot
            .with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
            })
            .unwrap_or(project.0)
    });

    let load_first = move || {
        let Some(ticket) = fetches.try_update_value(Fetches::ask) else {
            return;
        };
        loading_first.set(true);
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_project_history(&project, None).await;
            // 画面を離れたか、もっと新しい応答を当てた。
            if fetches.try_update_value(|f| f.accept(ticket)) != Some(true) {
                return;
            }
            loading_first.set(false);
            match result {
                Ok(fresh) => {
                    history.update(|shown| *shown = Some(reports::refresh(shown.take(), fresh)));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };
    let load_older = move || {
        let Some(before) =
            history.with_untracked(|h| h.as_ref().and_then(|h| h.next_before.clone()))
        else {
            return;
        };
        loading_older.set(true);
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_project_history(&project, Some(&before)).await;
            if history.is_disposed() {
                return;
            }
            loading_older.set(false);
            match result {
                Ok(older) => {
                    history.update(|shown| {
                        // 取る間に取り直して位置が変わったら、古い位置のページは足さない。
                        if let Some(shown) = shown
                            .as_mut()
                            .filter(|shown| shown.next_before.as_ref() == Some(&before))
                        {
                            reports::append_older(shown, older);
                        }
                    });
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };

    // スレッドへの報告は全体の流れに載らないので、スレッドの出来事も追う。
    let changed = paced(shared, move || {
        follow(pulse);
        shared.thread_events.track();
    });
    // 出来事が届いたら最初のページを取り直す。省通信の間は、最初の1回のあとは操作を待つ。
    effect(move |_| {
        changed.track();
        if saver.get() && history.with_untracked(Option::is_some) {
            return;
        }
        load_first();
    });

    let rows = memo(move |_| history.with(|h| h.as_ref().map(reports::rows).unwrap_or_default()));

    view! {
        <div class="page-head">
            <a class="button" href=works>{move || format!("← {}", name.get())}</a>
            <h1>"進捗"</h1>
            <a class="button" href=activity>"動きのマップ"</a>
        </div>
        <p class="weak flow-about">
            "この企画の Issue の移動、PR、報告を、新しい順に並べます。同じ出来事を Track ごとにまとめた図は「動きのマップ」、全企画をまたぐ一覧は「全体の流れ」です。"
        </p>
        {move || error.get().map(|error| view! { <p class="notice notice-error" role="alert">{error}</p> })}
        <Show when=move || saver.get() || error.with(Option::is_some)>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| load_first()) disabled=move || loading_first.get()>
                    "読み直す"
                </button>
            </div>
        </Show>
        {move || {
            history
                .with(|h| match h {
                    None => error.with(Option::is_none).then_some("読み込み中…"),
                    Some(h) => h.items.is_empty().then_some("まだ履歴がありません。"),
                })
                .map(|text| view! { <p class="weak">{text}</p> })
        }}
        <Show when=move || history.with(|h| h.as_ref().is_some_and(|h| !h.items.is_empty()))>
            <ol class="history" aria-label="進捗" data-ui="history">
                <For
                    each=move || rows.get()
                    key=|row| row.key.clone()
                    children=move |row| item_view(row, rows, saver)
                />
            </ol>
        </Show>
        <Show when=move || history.with(|h| h.as_ref().is_some_and(|h| h.has_more))>
            <div class="actions history-older">
                <button type="button" on:click=click_fn(move |_| load_older()) disabled=move || loading_older.get()>
                    {move || if loading_older.get() { "読み込み中…" } else { "↓ 古い履歴を読み込む" }}
                </button>
            </div>
        </Show>
    }
}

/// 1行の項目の種類を表す札。
fn line_label(kind: HistoryLineKind) -> &'static str {
    match kind {
        HistoryLineKind::Column => "Issue",
        HistoryLineKind::PrOpened => "PR",
        HistoryLineKind::PrMerged => "merge",
        HistoryLineKind::Post => "報告",
    }
}

fn item_view(row: Row, rows: Memo<Vec<Row>>, saver: Memo<bool>) -> AnyView {
    let Row {
        key, item, title, ..
    } = row;
    // くり返しなので隠した題は、直前の行との間に別の行が入ったら出す。出した題は、上に同じスレッドの報告が
    // 増えても残す（押そうとしたリンクや焦点が消えないように）。
    let titled = memo(move |before: Option<&bool>| {
        before == Some(&true)
            || rows.with(|rows| rows.iter().any(|row| row.key == key && !row.repeated))
    });
    let time = local_time(item.at);
    let target = reports::target(&item);
    match item.content {
        HistoryContent::Line(line) => {
            let label = line_label(line.kind);
            let text = {
                let text = line.text.clone();
                move || {
                    let title = title.as_deref().filter(|_| !titled.get());
                    reports::without_repeated_title(&text, title).to_owned()
                }
            };
            // 報告の行には、書いた人（名乗り）を出す。名乗りのない投稿はそう書く（#373）。
            let author = (line.kind == HistoryLineKind::Post).then(|| {
                let name = line.author.clone().unwrap_or_else(|| "名乗りなし".to_owned());
                view! { <span class="history-author" class:weak=line.author.is_none()>{name}</span> }
            });
            let body = view! {
                <span class="history-time">{time}</span>
                <span class="chip">{label}</span>
                {author}
                <span class="history-text">{text}</span>
            };
            let row = match target {
                Some(Target::External(url)) => view! {
                    <a class="history-line" href=safe_external(url) target="_blank" rel="noopener" title=line.text.clone()>{body}</a>
                }
                .into_any(),
                Some(Target::Inside(href)) => view! {
                    <a class="history-line" href=href title=line.text.clone()>{body}</a>
                }
                .into_any(),
                None => view! { <span class="history-line">{body}</span> }.into_any(),
            };
            view! { <li class="history-item">{row}</li> }.into_any()
        }
        HistoryContent::Post(post) => {
            let title = title.unwrap_or_else(|| "報告".to_owned());
            let href = route::thread_href(&post.thread);
            let meta = format!(
                "{time}{}",
                post.author
                    .as_ref()
                    .map(|a| format!(" · {a}"))
                    .unwrap_or_default()
            );
            let body = (!post.body.trim().is_empty())
                .then(|| view! { <p class="body">{post.body.clone()}</p> });
            view! {
                <li class="history-item">
                    <article class="card history-post" data-ui="history-post" data-ui-key=post.id.0.clone()>
                        <p class="meta">
                            {move || titled.get().then(|| view! { <a href=href.clone()>{title.clone()}</a> " " })}
                            <span class="weak">{meta}</span>
                        </p>
                        {media_view(&post, saver)}
                        {body}
                    </article>
                </li>
            }
            .into_any()
        }
    }
}

/// 報告の動画か画像。動画は再生するまで取らない。省通信の間は、画像を縮小版で出して、押すと元を開く。
fn media_view(post: &ThreadPost, saver: Memo<bool>) -> Option<AnyView> {
    let media = post.media.as_ref()?;
    let src = route::api_path(ThreadRoute::GetThreadPostMedia, &[&post.id.0]);
    let thumbnail = route::api_path(ThreadRoute::GetThreadPostThumbnail, &[&post.id.0]);
    let ratio = format!("aspect-ratio: {} / {}", media.width, media.height);
    Some(match media.kind {
        ReportMediaKind::Video => view! {
            <video class="media" controls playsinline preload="none" poster=thumbnail src=src style=ratio></video>
        }
        .into_any(),
        ReportMediaKind::Image => {
            let full = src.clone();
            view! {
            <a href=full target="_blank" rel="noopener">
                <img
                    class="media"
                    src=move || if saver.get() { thumbnail.clone() } else { src.clone() }
                    alt=""
                    loading="lazy"
                    style=ratio
                />
            </a>
            }
            .into_any()
        }
    })
}
