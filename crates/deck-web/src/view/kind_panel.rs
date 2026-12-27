//! 企画の種類のタグの付け外し。1つ切り替えるたびにサービスへ保存し、画面は返ってきた値を出す。

use deck_api::{ProjectId, ProjectKind};
use leptos::prelude::*;
use web_sys::{Event, HtmlInputElement};

use crate::client;
use crate::deck;
use crate::kind::with_kind;
use crate::sync::Shared;
use crate::view::small::{Memo, change_fn, spawn_local};

#[component]
pub fn KindPanel(
    shared: Shared,
    project: ProjectId,
    kinds: Memo<Vec<ProjectKind>>,
    /// 初めから開いておく（企画の設定の画面）。
    #[prop(optional)]
    open: bool,
) -> impl IntoView {
    let snapshot = shared.snapshot;
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 選ぶたびに保存するので、保存できたことを文字で返す（#360）。
    let saved = RwSignal::new(false);
    let key = project.0.clone();
    let project = StoredValue::new(project);

    let choices = ProjectKind::ALL
        .into_iter()
        .map(|kind| {
            let checked = move || kinds.with(|k| k.contains(&kind));
            // 基板実装があるあいだは「ハードを伴う」を外せない。
            let fixed = move || {
                kind == ProjectKind::Hardware && kinds.with(|k| k.contains(&ProjectKind::Pcb))
            };
            let change = move |ev: Event| {
                let input: HtmlInputElement = event_target(&ev);
                let next = kinds.with_untracked(|k| with_kind(k, kind, input.checked()));
                // 保存できた値が返るまで、前の状態を出しておく。
                input.set_checked(!input.checked());
                let project = project.get_value();
                busy.set(true);
                error.set(None);
                saved.set(false);
                spawn_local(async move {
                    match client::set_project_kinds(&project, next).await {
                        // 出来事のストリームを待たずに、応答を画面に当てる。
                        Ok(updated) => {
                            snapshot.update(|s| {
                                if let Some(s) = s {
                                    deck::put_project(s, updated);
                                }
                            });
                            saved.set(true);
                        }
                        Err(failure) => error.set(Some(failure.to_string())),
                    }
                    busy.set(false);
                });
            };
            view! {
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=checked
                        disabled=move || busy.get() || fixed()
                        on:change=change_fn(change)
                    />
                    {kind.label()}
                </label>
            }
        })
        .collect_view();

    view! {
        <details class="fold" open=open data-ui="kind-panel" data-ui-key=key>
            <summary>"種類のタグ"</summary>
            <div class="actions">{choices}</div>
            <p class="hint">"企画の色が決まる。基板実装を付けると、ハードを伴うも付く"</p>
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        </details>
    }
}
