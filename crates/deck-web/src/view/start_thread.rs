//! 発言からスレッドを始める操作。会話の発言の操作の列（`.post-actions`）に置く。

use deck_api::{IdempotencyKey, ProjectId, ThreadAnchor};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::route;

/// `anchor` の発言を起点にスレッドを作り、そのスレッドを開く。
#[component]
pub fn StartThreadButton(
    project: ProjectId,
    anchor: ThreadAnchor,
    /// 読み上げ名（「Claude（12/11 10:32）の発言からスレッドを作る」）。発言ごとに並ぶボタンを
    /// 読み上げで見分けられるように。
    label: String,
) -> impl IntoView {
    // 送り直しても二重に作らないように、鍵はこのボタンで1つ使う。
    let key = RwSignal::new(None::<IdempotencyKey>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let start = move |_| {
        let (project, anchor) = (project.clone(), anchor.clone());
        let current = key
            .try_get_untracked()
            .flatten()
            .unwrap_or_else(client::new_key);
        key.try_set(Some(current.clone()));
        busy.try_set(true);
        error.try_set(None);
        spawn_local(async move {
            match client::create_thread(&project, anchor, current).await {
                Ok(created) => {
                    key.try_set(None);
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

    // 発言の操作の列（`.post-actions`）に、引用して返すボタンと並べて置く。
    view! {
        <button
            type="button"
            class="post-action start-thread"
            title="この発言を起点に新しいスレッドを作り、別の画面で腰を据えて相談を続ける"
            aria-label=label
            disabled=move || busy.get()
            on:click=start
        >
            "スレッドを作る"
        </button>
        {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
    }
}
