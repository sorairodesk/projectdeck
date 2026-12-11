//! 企画のスレッドの一覧。

use deck_api::{ProjectId, ThreadListItem, ThreadRoute};
use leptos::prelude::*;

use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::threads;
use crate::view::load::load;
use crate::view::parts::{
    BackLink, ColumnHeading, Loading, Notice, NoticeKind, PageHead, PageTitle,
};
use crate::view::time::local_time;
use crate::view::unread::{self as reads, NewMark};

#[component]
pub fn ThreadListPage(shared: Shared, project: ProjectId) -> impl IntoView {
    let name = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|snapshot| {
                snapshot
                    .as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
            })
        }
    });
    let back = route::works_href(&project);
    view! {
        <PageHead>
            <BackLink href=back label="作業の一覧へ" />
            <PageTitle>{move || name.get().unwrap_or_else(|| "スレッド".to_owned())}</PageTitle>
        </PageHead>
        <ThreadList shared=shared project=project />
    }
}

/// 企画のスレッドの一覧。スレッドの画面と、看板の右の bot の欄の「スレッド」に置く。
#[component]
pub fn ThreadList(shared: Shared, project: ProjectId) -> impl IntoView {
    let loaded = load(move || {
        shared.thread_events.track();
        let project = project.clone();
        async move { client::fetch_threads(&project).await }
    });
    view! {
        <ColumnHeading name="スレッド" class="col-todo" count=Signal::derive(move || loaded.data.with(|p| p.as_ref().map_or(0, |p| p.threads.len()))) />
            {move || loaded.error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
            {move || match loaded.data.get() {
                None => (loaded.error.get().is_none())
                    .then(|| view! { <Loading /> })
                    .into_any(),
                Some(page) if page.threads.is_empty() => view! { <p class="weak">"スレッドがありません"</p> }.into_any(),
                Some(page) => view! {
                    <ul class="cards" aria-label="スレッド">
                        {page.threads.into_iter().map(|thread| view! { <ThreadRow shared=shared thread=thread /> }).collect_view()}
                    </ul>
                }
                .into_any(),
            }}
    }
}

#[component]
fn ThreadRow(shared: Shared, thread: ThreadListItem) -> impl IntoView {
    let channel = thread.anchor.channel.clone();
    let channel = move || {
        shared.snapshot.with(|snapshot| {
            let tracks = snapshot
                .as_ref()
                .map(|s| s.tracks.as_slice())
                .unwrap_or_default();
            threads::channel_label(&channel, tracks).map(|label| format!("{label} · "))
        })
    };
    let href = route::thread_href(&thread.id);
    // まだ読んでいない投稿か、会話の bot の返答があれば、印を添える。
    let fresh = {
        let thread = thread.clone();
        move || {
            shared
                .snapshot
                .with(|s| reads::thread_is_new(s.as_ref(), &thread))
        }
    };
    let thumbnail = thread.latest_media.is_some().then(|| {
        route::api_path(
            ThreadRoute::GetThreadPostThumbnail,
            &[&thread.latest_post_id.0],
        )
    });
    view! {
        <li class="plate thread-row" data-ui="thread-list" data-ui-key=thread.id.0.clone()>
            <a class="thread-link" href=href>
                {match thumbnail {
                    Some(src) => view! { <img class="thumb" src=src alt="" loading="lazy" /> }.into_any(),
                    None => view! { <span class="thumb thumb-none" aria-hidden="true"></span> }.into_any(),
                }}
                <span class="thread-text">
                    <span class="thread-name">
                        {thread.title}
                        {move || fresh().then(|| view! { " " <NewMark /> })}
                    </span>
                    <span class="weak">
                        {channel}
                        {format!("{} 件 · {}", thread.post_count, local_time(thread.last_post_at))}
                    </span>
                </span>
            </a>
        </li>
    }
}
