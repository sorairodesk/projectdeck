//! 確認済みの報告文と、動画か画像を、共有シートに渡す。
//!
//! iOS の Safari は、タップの処理の中で `share()` を呼ばないと断る。そこで「取る」と「共有」を別のボタンにする。
//! 取るのは、利用者がサイズを見て押したあとだけ。

use std::sync::Arc;

use deck_api::ThreadPostId;
use leptos::prelude::*;
use web_sys::File;

use crate::client;
use crate::share::{self, ShareError};
use crate::threads::{SharePlan, format_size};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{click_fn, spawn_local};

#[derive(Clone, PartialEq)]
enum Fetch {
    Idle,
    Fetching,
    Failed(String),
}

#[component]
pub fn SharePanel(post_id: ThreadPostId, plan: SharePlan) -> impl IntoView {
    let plan = Arc::new(plan);
    // ブラウザの値は Send ではないので、この画面の中だけで持つ。
    let file: RwSignal<Option<File>, LocalStorage> = RwSignal::new_local(None);
    let fetch = RwSignal::new(Fetch::Idle);
    let outcome = RwSignal::new(None::<Result<String, String>>);
    let supported = share::supported();

    let fetch_file = {
        let plan = Arc::clone(&plan);
        move |_| {
            let Some(target) = plan.file.clone() else {
                return;
            };
            let id = post_id.clone();
            fetch.set(Fetch::Fetching);
            spawn_local(async move {
                let made = match client::fetch_media(&id).await {
                    Ok(blob) => share::make_file(&blob, &target.name, &target.content_type)
                        .map_err(|_| "ファイルを作れなかった".to_owned()),
                    Err(error) => Err(error.to_string()),
                };
                match made {
                    Ok(made) => {
                        file.set(Some(made));
                        fetch.set(Fetch::Idle);
                    }
                    Err(message) => fetch.set(Fetch::Failed(message)),
                }
            });
        }
    };

    let do_share = {
        let plan = Arc::clone(&plan);
        // `share()` はここで、タップの中で呼ぶ。待つのは、そのあと。
        move |_| {
            outcome.set(None);
            let started = file.with_untracked(|file| share::begin(&plan, file.as_ref()));
            match started {
                Ok(promise) => spawn_local(async move {
                    outcome.set(Some(match share::finish(promise).await {
                        Ok(()) => Ok("共有シートに渡した".to_owned()),
                        Err(ShareError::Cancelled) => Ok("共有をやめた".to_owned()),
                        Err(error) => Err(error_text(&error)),
                    }));
                }),
                Err(error) => outcome.set(Some(Err(error_text(&error)))),
            }
        }
    };

    let size = plan.file.as_ref().map(|file| format_size(file.size_bytes));
    let needs_file = plan.file.is_some();

    view! {
        <section class="share" aria-label="共有">
            <h3>"共有"</h3>
            {(!supported).then(|| view! { <Notice kind=NoticeKind::Info>"このブラウザは共有に対応していない"</Notice> })}
            {(supported && needs_file)
                .then(|| {
                    view! {
                        <p class="hint">
                            {format!("動画のサイズ: {}", size.clone().unwrap_or_default())}
                            {move || file.with(Option::is_some).then_some(" · 取得済み")}
                        </p>
                    }
                })}
            {move || {
                (supported && needs_file && file.with(Option::is_none))
                    .then(|| {
                        let label_size = size.clone().unwrap_or_default();
                        view! {
                            <button
                                type="button"
                                disabled=move || fetch.get() == Fetch::Fetching
                                on:click=click_fn(fetch_file.clone())
                            >
                                {move || match fetch.get() {
                                    Fetch::Fetching => "取得中…".to_owned(),
                                    _ => format!("動画を取得（{label_size}）"),
                                }}
                            </button>
                        }
                    })
            }}
            {move || match fetch.get() {
                Fetch::Failed(message) => Some(view! { <Notice kind=NoticeKind::Error>{message}</Notice> }),
                _ => None,
            }}
            {supported
                .then(|| {
                    view! {
                        <button
                            type="button"
                            class="primary"
                            disabled=move || needs_file && file.with(Option::is_none)
                            on:click=click_fn(do_share.clone())
                        >
                            "共有"
                        </button>
                    }
                })}
            {move || {
                outcome.get().map(|result| match result {
                    Ok(message) => view! { <p class="hint">{message}</p> }.into_any(),
                    Err(message) => view! { <Notice kind=NoticeKind::Error>{message}</Notice> }.into_any(),
                })
            }}
        </section>
    }
}

fn error_text(error: &ShareError) -> String {
    match error {
        ShareError::Unsupported => "このブラウザは、この内容の共有に対応していない".to_owned(),
        ShareError::Cancelled => "共有をやめた".to_owned(),
        ShareError::Failed(message) => format!("共有に失敗した（{message}）"),
    }
}
