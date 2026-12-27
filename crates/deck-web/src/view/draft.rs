//! 報告文の下書き。保存、確認、編集に戻す。保存していない文は確認できない。

use std::future::Future;

use deck_api::{PostDraft, ThreadPage, ThreadPost, ThreadPostId};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::threads::{self, DraftStatus};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{Memo, Show, change_fn, click_fn, effect, memo, spawn_local};

/// 返ってきた投稿で、手元のスレッドの同じ投稿を置き換える。
fn replace_post(data: RwSignal<Option<ThreadPage>>, post: ThreadPost) {
    data.update(|page| {
        if let Some(slot) = page
            .as_mut()
            .and_then(|page| page.posts.iter_mut().find(|p| p.id == post.id))
        {
            *slot = post;
        }
    });
}

/// 通信を1回行う。終わるまで、ほかの操作は押せない。
fn run(
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    data: RwSignal<Option<ThreadPage>>,
    call: impl Future<Output = Result<ThreadPost, ClientError>> + 'static,
) {
    busy.set(true);
    error.set(None);
    spawn_local(async move {
        match call.await {
            Ok(post) => replace_post(data, post),
            Err(failure) => error.set(Some(failure.to_string())),
        }
        busy.set(false);
    });
}

fn status_label(status: DraftStatus) -> &'static str {
    match status {
        DraftStatus::Empty => "下書きなし",
        DraftStatus::Saved => "保存済み",
        DraftStatus::Unsaved => "未保存",
        DraftStatus::Confirmed => "確認済み",
    }
}

#[component]
pub fn DraftPanel(
    post_id: ThreadPostId,
    server: Memo<Option<PostDraft>>,
    data: RwSignal<Option<ThreadPage>>,
) -> impl IntoView {
    let text =
        RwSignal::new(server.with(|d| d.as_ref().map(|d| d.text.clone()).unwrap_or_default()));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    // 別の端末などで下書きが変わったら、この欄を直していないときだけ追いかける。
    effect(move |previous: Option<String>| {
        let now = server.with(|d| d.as_ref().map(|d| d.text.clone()).unwrap_or_default());
        if let Some(previous) = previous
            && previous != now
            && previous == text.get_untracked()
        {
            text.set(now.clone());
        }
        now
    });

    let form = memo(move |_| server.with(|d| threads::draft_form(d.as_ref(), &text.get())));

    let save = {
        let id = post_id.clone();
        move |_| {
            let (id, body) = (id.clone(), text.get_untracked());
            run(busy, error, data, async move {
                client::save_draft(&id, &body).await
            });
        }
    };
    let confirm = {
        let id = post_id.clone();
        move |_| {
            let (id, body) = (id.clone(), text.get_untracked());
            run(busy, error, data, async move {
                client::confirm_draft(&id, &body).await
            });
        }
    };
    // 編集に戻すのは、保存してある文をもう一度保存すること（サービスが下書きの状態に戻す）。
    let reopen = {
        let id = post_id;
        move |_| {
            let id = id.clone();
            let body =
                server.with_untracked(|d| d.as_ref().map(|d| d.text.clone()).unwrap_or_default());
            run(busy, error, data, async move {
                client::save_draft(&id, &body).await
            });
        }
    };

    view! {
        // 読むだけのときに投稿ごとの大きな欄が並ばないよう、最初は畳んでおく。状態の札は畳んでいても見える。
        <details class="draft" aria-label="報告文の下書き">
            <summary class="draft-head">
                <h3>"報告文"</h3>
                <span
                    class="chip"
                    class:chip-ok=move || form.get().status == DraftStatus::Confirmed
                    class:chip-attention=move || form.get().status == DraftStatus::Unsaved
                >
                    {move || status_label(form.get().status)}
                </span>
            </summary>
            <textarea
                class="draft-text"
                rows="6"
                placeholder="Slack に貼る報告文"
                prop:value=move || text.get()
                prop:readOnly=move || form.get().status == DraftStatus::Confirmed
                on:input=change_fn(move |ev| text.set(event_target_value(&ev)))
            ></textarea>
            <div class="actions">
                <button
                    type="button"
                    disabled=move || busy.get() || !form.get().can_save
                    on:click=click_fn(save)
                >
                    "保存"
                </button>
                <button
                    type="button"
                    class="primary"
                    disabled=move || busy.get() || !form.get().can_confirm
                    on:click=click_fn(confirm)
                >
                    "確認する"
                </button>
                <Show when=move || form.get().can_reopen>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(reopen.clone())>
                        "編集に戻る"
                    </button>
                </Show>
            </div>
            {move || {
                (form.get().status == DraftStatus::Unsaved && form.get().can_save)
                    .then(|| view! { <p class="hint">"保存してから確認する"</p> })
            }}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}
