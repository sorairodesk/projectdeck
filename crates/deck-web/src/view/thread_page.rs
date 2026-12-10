//! スレッド1件。起点の発言、投稿（古い順）、会話の順に並べる。

use deck_api::{ProjectId, ThreadId};
use leptos::prelude::*;

use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::threads;
use crate::view::load::load;
use crate::view::parts::{BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle};
use crate::view::post::PostView;
use crate::view::thread_chat::ThreadChat;
use crate::view::time::local_time;

#[component]
pub fn ThreadPageView(shared: Shared, thread: ThreadId) -> impl IntoView {
    let id = thread.clone();
    let loaded = load(move || {
        shared.thread_events.track();
        let thread = thread.clone();
        async move { client::fetch_thread(&thread).await }
    });
    let data = loaded.data;
    let saver = Memo::new(move |_| shared.mode.get().mode.is_saver());
    let back = Memo::new(move |_| {
        data.with(|page| match page {
            Some(page) => route::threads_href(&ProjectId(page.project.0.clone())),
            None => "#/".to_owned(),
        })
    });
    let title = Memo::new(move |_| data.with(|page| page.as_ref().map(|page| page.title.clone())));
    let posts = move || {
        data.with(|page| {
            page.as_ref()
                .map(|page| {
                    page.posts
                        .iter()
                        .filter(|post| threads::has_content(post))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    };
    let channel = move || {
        let channel = data.with(|page| page.as_ref().map(|page| page.anchor.channel.clone()))?;
        shared.snapshot.with(|snapshot| {
            let tracks = snapshot
                .as_ref()
                .map(|s| s.tracks.as_slice())
                .unwrap_or_default();
            threads::channel_label(&channel, tracks)
        })
    };
    // 起点の発言。発言があるのに本文がなければ、記録を読めなかったことを出す。
    let origin = Memo::new(move |_| {
        data.with(|page| {
            let page = page.as_ref()?;
            page.anchor.message.as_ref()?;
            Some(page.origin.as_ref().map(|m| (m.at, m.text())))
        })
    });
    let loaded_page = Memo::new(move |_| data.with(Option::is_some));

    view! {
        <PageHead>
            <BackLink href=back label="スレッドの一覧へ" />
            <PageTitle>{move || title.get().unwrap_or_default()}</PageTitle>
        </PageHead>
            {move || loaded.error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
            {move || {
                (data.with(Option::is_none) && loaded.error.get().is_none())
                    .then(|| view! { <Loading /> })
            }}
            {move || channel().map(|label| view! { <p class="meta">{label}" のスレッド"</p> })}
            <div class="posts">
                {move || {
                    origin
                        .get()
                        .map(|origin| match origin {
                            Some((at, text)) => view! {
                                <section class="card post" aria-label="起点の発言">
                                    <p class="meta">"起点の発言 · "{local_time(at)}</p>
                                    <p class="body">{text}</p>
                                </section>
                            }
                            .into_any(),
                            None => view! { <p class="weak">"起点の発言を読めません。"</p> }.into_any(),
                        })
                }}
                <ol class="posts" aria-label="投稿">
                    <For
                        each=posts
                        key=|post| post.id.clone()
                        children=move |post| view! { <PostView post=post data=data saver=saver /> }
                    />
                </ol>
                {move || {
                    loaded_page
                        .get()
                        .then(|| view! { <ThreadChat shared=shared thread=id.clone() data=data /> })
                }}
            </div>
    }
}
