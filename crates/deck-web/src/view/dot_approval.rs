//! 企画の dot の書き込みの、承認の設定。種類ごとに「手動」にするかを選ぶ（新しい企画では、作業を始める操作と
//! セッションに送る操作が、サービスの既定で「手動」になる）。

use deck_api::{ApprovalMode, DotWriteKind, ProjectId, SetDotApprovalRequest};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};

#[component]
pub fn DotApprovalPanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    view! {
        <details class="fold" open=true>
            <summary>"bot の書き込みの承認"</summary>
            <p class="weak">"チェックした操作は、bot が頼んでも判断待ちで許可するまで行わない。"</p>
            {DotWriteKind::ALL
                .into_iter()
                .map(|kind| {
                    view! { <KindCheck shared=shared project=project.clone() kind=kind error=error /> }
                })
                .collect_view()}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}

#[component]
fn KindCheck(
    shared: Shared,
    project: ProjectId,
    kind: DotWriteKind,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    // 表示はサービスの出来事で変わる。押した時点では変えない。
    let manual = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref().is_some_and(|s| {
                    s.dot_approvals
                        .iter()
                        .any(|a| a.project == project && a.mode(kind) == ApprovalMode::Manual)
                })
            })
        }
    });
    let toggle = move |ev: leptos::ev::Event| {
        let checked = event_target_checked(&ev);
        let input = ev.target();
        let request = SetDotApprovalRequest {
            project: project.clone(),
            kind,
            mode: if checked {
                ApprovalMode::Manual
            } else {
                ApprovalMode::Auto
            },
            idempotency_key: client::new_key(),
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            if let Err(failure) = client::set_dot_approval(&request).await {
                error.try_set(Some(failure.to_string()));
                // 変わらなかったので、チェックをサービスの値に戻す。
                if let (Some(input), Some(manual)) = (input, manual.try_get_untracked()) {
                    let _ = js_sys::Reflect::set(&input, &"checked".into(), &manual.into());
                }
            }
            busy.try_set(false);
        });
    };
    view! {
        <label class="check">
            <input
                type="checkbox"
                prop:checked=move || manual.get()
                disabled=move || busy.get()
                on:change=toggle
            />
            {kind.label()}
        </label>
    }
}
