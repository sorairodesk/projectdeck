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
    let saved = RwSignal::new(false);
    // チェックのない操作は、bot が判断待ちなしで行う。未チェックが最も強い権限なので、今それが何かを
    // 文で出す（#361）。
    let unguarded = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                let approvals = s
                    .as_ref()
                    .and_then(|s| s.dot_approvals.iter().find(|a| a.project == project));
                DotWriteKind::ALL
                    .into_iter()
                    .filter(|kind| approvals.is_none_or(|a| a.mode(*kind) == ApprovalMode::Auto))
                    .map(DotWriteKind::label)
                    .collect::<Vec<_>>()
            })
        }
    });
    view! {
        <details class="fold" open=true>
            <summary>"bot の書き込みの承認"</summary>
            <p class="weak">"チェックした操作は、bot が頼んでも判断待ちで許可するまで行わない。チェックのない操作は、bot が判断待ちなしで行う。"</p>
            {move || unguarded.with(|kinds| {
                if kinds.is_empty() {
                    view! { <p class="hint">"いまは 4 つとも、判断待ちで許可してから行います。"</p> }.into_any()
                } else {
                    view! {
                        <p class="notice notice-amber" role="note">
                            {format!("いま bot が判断待ちなしでできること：{}", kinds.join("・"))}
                        </p>
                    }
                    .into_any()
                }
            })}
            {DotWriteKind::ALL
                .into_iter()
                .map(|kind| {
                    view! { <KindCheck shared=shared project=project.clone() kind=kind error=error saved=saved /> }
                })
                .collect_view()}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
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
    /// 保存できたら立てる。選ぶたびに保存するので、手応えを文字で返す（#360）。
    saved: RwSignal<bool>,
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
        saved.set(false);
        spawn_local(async move {
            let result = client::set_dot_approval(&request).await;
            saved.try_set(result.is_ok());
            if let Err(failure) = result {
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
