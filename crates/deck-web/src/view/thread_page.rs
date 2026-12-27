//! スレッド1件。起点の発言、投稿（古い順）、会話の順に並べる。

use deck_api::{ChannelRef, ProjectId, ThreadId};
use leptos::prelude::*;

use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::threads;
use crate::unread;
use crate::view::idea_consult::IdeaConsultHead;
use crate::view::load::load_again;
use crate::view::parts::{BackLink, Loading, Notice, NoticeKind, PageHead};
use crate::view::post::PostView;
use crate::view::small::{For, memo};
use crate::view::thread_chat::ThreadChat;
use crate::view::time::local_time;
use crate::view::unread as reads;

#[component]
pub fn ThreadPageView(shared: Shared, thread: ThreadId) -> impl IntoView {
    let id = thread.clone();
    let loaded = load_again(shared, move || {
        shared.thread_events.track();
        let thread = thread.clone();
        async move { client::fetch_thread(&thread).await }
    });
    let data = loaded.data;
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    let back = memo(move |_| {
        data.with(|page| match page {
            Some(page) => route::threads_href(&ProjectId(page.project.0.clone())),
            None => "#/".to_owned(),
        })
    });
    let title = memo(move |_| data.with(|page| page.as_ref().map(|page| page.title.clone())));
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
    // Track のチャンネルのスレッドなら、その Track。カードへ戻る道と、Idea の判断を上に出す（#166）。
    let track = memo(move |_| {
        data.with(|page| match &page.as_ref()?.anchor.channel {
            ChannelRef::Track(id) => Some((page.as_ref()?.project.clone(), id.clone())),
            ChannelRef::Project(_) => None,
        })
    });
    // 起点の発言。発言があるのに本文がなければ、記録を読めなかったことを出す。
    let origin = memo(move |_| {
        data.with(|page| {
            let page = page.as_ref()?;
            page.anchor.message.as_ref()?;
            Some(page.origin.as_ref().map(|m| (m.at, m.text())))
        })
    });
    let loaded_page = memo(move |_| data.with(Option::is_some));

    // 未読：見えているあいだ投稿と会話を既読に保ち、開く前の位置から「ここから新着」の区切りを一度だけ
    // 置く。新しい投稿があれば最初の新しい投稿の前に、なければ会話の中に置く。
    let said_seq = memo(move |_| {
        let session = data.with(|page| page.as_ref()?.session.clone())?;
        shared.snapshot.with(|s| {
            reads::owned(s.as_ref(), &session).then(|| {
                (
                    session.clone(),
                    reads::latest_seq(s.as_ref(), &session, None),
                )
            })
        })
    });
    let reading = memo({
        let id = id.clone();
        move |_| {
            let posts = data.with(|page| page.as_ref().map(|page| page.posts.len() as u32))?;
            Some(reads::Reading {
                key: unread::Key::Thread(id.clone()),
                seq: said_seq.with(|said| said.as_ref().and_then(|(_, seq)| *seq)),
                posts,
            })
        }
    });
    let before = reads::keep_read(reading);
    // スレッドの会話のセッションは Agent の一覧にも出るので、セッションとしても既読にする（一覧の印が
    // 残らないように）。区切りはスレッドの位置で置くので、こちらの開く前の位置は使わない。
    let session_reading = memo(move |_| {
        said_seq.with(|said| {
            let (session, seq) = said.as_ref()?;
            Some(reads::Reading {
                key: unread::Key::Session(session.clone()),
                seq: *seq,
                posts: 0,
            })
        })
    });
    reads::keep_read(session_reading);
    let first_new_post = memo(move |_| {
        let (_, before) = before.get()?;
        data.with(|page| {
            page.as_ref()?
                .posts
                .iter()
                .find(|post| {
                    before.post_is_new(post.pos, post.posted_at, threads::has_content(post))
                })
                .map(|post| post.id.clone())
        })
    });
    // 会話の中の区切りに使う、開く前の位置。新しい投稿の前に区切りを置いたら、会話には置かない。
    let chat_before = memo(move |_| {
        if first_new_post.with(Option::is_some) {
            return None;
        }
        before.get().map(|(_, before)| before)
    });

    view! {
        <PageHead>
            // 戻るボタンは幅が決まっている（040-page-head.css の --size-back）ので、切れない短い名前にする。
            <BackLink href=back label="スレッド一覧" />
            // 題名は長いことが多いので、1行で切らずに2行まで出す（120-threads.css の .thread-title）。
            <h1 class="crumb thread-title">{move || title.get().unwrap_or_default()}</h1>
        </PageHead>
            {move || loaded.error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
            {move || {
                (data.with(Option::is_none) && loaded.error.get().is_none())
                    .then(|| view! { <Loading /> })
            }}
            {move || channel().map(|label| view! { <p class="meta">{label}" のスレッド"</p> })}
            {move || {
                track
                    .get()
                    .map(|(project, track)| view! { <IdeaConsultHead shared=shared project=project track=track /> })
            }}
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
                        children=move |post| {
                            let here = post.id.clone();
                            view! {
                                {reads::break_if(move || first_new_post.with(|first| first.as_ref() == Some(&here)))}
                                <PostView post=post data=data saver=saver />
                            }
                        }
                    />
                </ol>
                {move || {
                    loaded_page
                        .get()
                        .then(|| view! { <ThreadChat shared=shared thread=id.clone() data=data before=chat_before /> })
                }}
            </div>
    }
}
