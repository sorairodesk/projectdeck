//! スレッドの投稿1件。動画か画像、説明、報告文の下書き、共有。

use deck_api::{ReportMediaKind, ThreadPage, ThreadPost, ThreadRoute};
use leptos::prelude::*;

use crate::route;
use crate::threads;
use crate::view::draft::DraftPanel;
use crate::view::share_panel::SharePanel;
use crate::view::small::{Memo, Show, memo};
use crate::view::time::local_time;

#[component]
pub fn PostView(
    post: ThreadPost,
    data: RwSignal<Option<ThreadPage>>,
    /// 省通信の間は、画像を縮小版で出す。
    saver: Memo<bool>,
) -> impl IntoView {
    let id = post.id.clone();
    // 動画・画像・説明は投稿のあとで変わらない。下書きだけ、最新の値を読み直す。
    let current = memo({
        let id = id.clone();
        move |_| {
            data.with(|page| {
                page.as_ref()
                    .and_then(|page| page.posts.iter().find(|p| p.id == id).cloned())
            })
        }
    });
    let draft = memo(move |_| current.with(|p| p.as_ref().and_then(|p| p.draft.clone())));
    let plan = memo(move |_| current.with(|p| p.as_ref().and_then(threads::share_plan)));

    let media = post.media.as_ref().map(|media| {
        let src = route::api_path(ThreadRoute::GetThreadPostMedia, &[&post.id.0]);
        match media.kind {
            ReportMediaKind::Video => {
                let poster = route::api_path(ThreadRoute::GetThreadPostThumbnail, &[&post.id.0]);
                // `preload="none"`：再生するまで動画は取らない。
                view! {
                    <video
                        class="media"
                        controls
                        playsinline
                        preload="none"
                        poster=poster
                        src=src
                        style=format!("aspect-ratio: {} / {}", media.width, media.height)
                    ></video>
                }
                .into_any()
            }
            ReportMediaKind::Image => {
                let thumbnail = route::api_path(ThreadRoute::GetThreadPostThumbnail, &[&post.id.0]);
                let full = src.clone();
                // 省通信の間は縮小版を出し、押すと元の画像を開く。
                view! {
                    <Show
                        when=move || saver.get()
                        fallback={
                            let src = src.clone();
                            move || view! { <img class="media" src=src.clone() alt="" loading="lazy" /> }
                        }
                    >
                        <a href=full.clone() target="_blank" rel="noopener">
                            <img class="media" src=thumbnail.clone() alt="" loading="lazy" />
                        </a>
                    </Show>
                }
                .into_any()
            }
        }
    });
    let meta = format!(
        "{}{}",
        local_time(post.posted_at),
        post.author
            .as_ref()
            .map(|a| format!(" · {a}"))
            .unwrap_or_default()
    );

    view! {
        <li class="card post" data-post=post.id.0.clone() data-ui="thread-post" data-ui-key=post.id.0.clone()>
            <p class="meta">{meta}</p>
            {media}
            {(!post.body.trim().is_empty()).then(|| view! { <p class="body">{post.body.clone()}</p> })}
            <DraftPanel post_id=id.clone() server=draft data=data />
            {move || plan.get().map(|plan| view! { <SharePanel post_id=id.clone() plan=plan /> })}
        </li>
    }
}
