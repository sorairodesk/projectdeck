//! 企画のアイコンの登録・変更・削除。画像の大きさや形の検査はサービスがして、画面は理由を出す。

use std::future::Future;

use deck_api::ProjectId;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Event, HtmlInputElement};

use crate::base::ClientError;
use crate::client;
use crate::view::parts::{Notice, NoticeKind};

/// 通信を1回行う。終わるまで、ほかの操作は押せない。
fn run(
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    call: impl Future<Output = Result<(), ClientError>> + 'static,
) {
    busy.set(true);
    error.set(None);
    spawn_local(async move {
        if let Err(failure) = call.await {
            error.set(Some(failure.to_string()));
        }
        busy.set(false);
    });
}

#[component]
pub fn IconPanel(
    project: ProjectId,
    has_icon: Memo<bool>,
    /// 初めから開いておく（企画の設定の画面）。
    #[prop(optional)]
    open: bool,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let upload = {
        let project = project.clone();
        move |ev: Event| {
            let input: HtmlInputElement = event_target(&ev);
            let file = input.files().and_then(|files| files.get(0));
            // 断られたあとに同じファイルを選び直しても `change` が出るように、選択を空に戻す。
            input.set_value("");
            if let Some(file) = file {
                let project = project.clone();
                run(busy, error, async move {
                    client::set_project_icon(&project, &file).await
                });
            }
        }
    };
    // `Show` の中身は何度も作り直せる形にするので、企画は値として持っておく。
    let project = StoredValue::new(project);
    let remove = move |_| {
        let project = project.get_value();
        run(busy, error, async move {
            client::remove_project_icon(&project).await
        });
    };

    view! {
        <details class="fold" open=open>
            <summary>"アイコン"</summary>
            <div class="actions">
                <label>
                    {move || if has_icon.get() { "画像を変更 " } else { "画像を登録 " }}
                    <input
                        type="file"
                        accept="image/png,image/jpeg"
                        disabled=move || busy.get()
                        on:change=upload
                    />
                </label>
                <Show when=move || has_icon.get()>
                    <button type="button" disabled=move || busy.get() on:click=remove>
                        "削除"
                    </button>
                </Show>
            </div>
            <p class="hint">"PNG か JPEG の画像"</p>
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}
