//! 企画のスレッドの一覧。

use deck_api::{ProjectId, ThreadListItem, ThreadRoute};
use leptos::prelude::*;

use crate::base::RetryKey;
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::threads;
use crate::view::load::load_again;
use crate::view::parts::{
    BackLink, ColumnHeading, Loading, Notice, NoticeKind, PageHead, PageTitle,
};
use crate::view::small::{Show, change_fn, click_fn, memo, spawn_local};
use crate::view::time::local_time;
use crate::view::unread::{self as reads, NewMark};

#[component]
pub fn ThreadListPage(shared: Shared, project: ProjectId) -> impl IntoView {
    let name = memo({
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
    let form_project = project.clone();
    let loaded = load_again(shared, move || {
        shared.thread_events.track();
        let project = project.clone();
        async move { client::fetch_threads(&project).await }
    });
    view! {
        <ColumnHeading name="スレッド" class="col-todo" count=Signal::derive(move || loaded.data.with(|p| p.as_ref().map_or(0, |p| p.threads.len()))) />
            <NewThread project=form_project />
            {move || loaded.error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
            {move || match loaded.data.get() {
                None => (loaded.error.get().is_none())
                    .then(|| view! { <Loading /> })
                    .into_any(),
                Some(page) if page.threads.is_empty() => view! { <p class="weak">"スレッドがありません。「＋ スレッドを作る」から始められます。"</p> }.into_any(),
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
            threads::channel_label(&channel, tracks)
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
                // 写真や動画の投稿がないスレッドには、空の枠を出さない。
                {thumbnail.map(|src| view! { <img class="thumb" src=src alt="" loading="lazy" data-detail="more" /> })}
                <span class="thread-text">
                    <span class="thread-name">
                        {thread.title}
                        {move || fresh().then(|| view! { " " <NewMark /> })}
                    </span>
                    // Track の名前（deck-api など）は語の途中で折らない。折るなら名前と件数の間で。
                    <span class="weak thread-meta">
                        {move || channel().map(|label| view! { <span class="thread-channel">{label}</span> " · " })}
                        <span>{format!("{} 件 · {}", thread.post_count, local_time(thread.last_post_at))}</span>
                    </span>
                </span>
            </a>
        </li>
    }
}

/// 一覧から相談のスレッドを始める入口。押すと題名と最初の投稿の欄を開き、作ったらそのスレッドを開く。
/// 起点の発言はなく、企画のチャンネルのスレッドになる。Claude に相談するのは、開いたスレッドの欄から。
#[component]
fn NewThread(project: ProjectId) -> impl IntoView {
    let open = RwSignal::new(false);
    let title = RwSignal::new(String::new());
    let body = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 送り直しても二重に作らないよう、同じ題名と本文なら同じ鍵で送る。
    let attempt = StoredValue::new(RetryKey::<(String, String)>::default());
    let can_create = move || !busy.get() && !title.with(|t| t.trim().is_empty());

    let create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if !untrack(can_create) {
            return;
        }
        let project = project.clone();
        let (t, b) = (
            title.get_untracked().trim().to_owned(),
            body.get_untracked().trim().to_owned(),
        );
        let Some(key) =
            attempt.try_update_value(|a| a.key_for(&(t.clone(), b.clone()), client::new_key))
        else {
            return;
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match client::create_plain_thread(&project, &t, &b, key).await {
                Ok(created) => {
                    attempt.try_update_value(RetryKey::clear);
                    title.try_set(String::new());
                    body.try_set(String::new());
                    open.try_set(false);
                    let href = route::thread_href(&created.thread);
                    if let Some(window) = web_sys::window()
                        && window.location().set_hash(&href).is_err()
                    {
                        error.try_set(Some("作ったスレッドを開けない".to_owned()));
                    }
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };

    view! {
        <Show
            when=move || open.get()
            fallback=move || view! {
                <div class="actions new-thread-open">
                    <button type="button" on:click=click_fn(move |_| open.set(true))>"＋ スレッドを作る"</button>
                </div>
            }
        >
            <form class="card new-thread" aria-label="新しいスレッド" on:submit=create.clone()>
                <input
                    type="text"
                    class="new-thread-title"
                    placeholder="題名（何について相談するか）"
                    aria-label="スレッドの題名"
                    required
                    prop:value=move || title.get()
                    on:input=change_fn(move |ev| title.set(event_target_value(&ev)))
                />
                <textarea
                    class="draft-text"
                    rows="3"
                    placeholder="最初の投稿（なくてもよい）"
                    aria-label="スレッドの最初の投稿"
                    prop:value=move || body.get()
                    on:input=change_fn(move |ev| body.set(event_target_value(&ev)))
                ></textarea>
                <div class="actions">
                    <button type="submit" class="primary" disabled=move || !can_create()>"作って開く"</button>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| open.set(false))>"やめる"</button>
                </div>
                <p class="hint">"作ったスレッドの下の欄から、Claude に相談するか返信だけを残すかを選べます。"</p>
                {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
            </form>
        </Show>
    }
}
