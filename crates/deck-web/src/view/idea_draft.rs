//! Idea の画面のうち、Issue の下書きの欄と、企画ごとの自動の設定。

use std::collections::BTreeMap;

use deck_api::{ApprovalMode, IssueText, ProjectId};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use web_sys::HtmlInputElement;

use crate::client;
use crate::idea_draft::{self, DraftEdit};
use crate::sync::Shared;
use crate::view::small::{Memo, change_fn, memo, spawn_local};

/// 下書きの題と本文の欄。直した内容は `edits` に Idea の ID で残し、画面を切り替えても消さない。
#[component]
pub fn DraftEditor(
    id: String,
    draft: IssueText,
    edits: RwSignal<BTreeMap<String, DraftEdit>>,
    disabled: Memo<bool>,
) -> impl IntoView {
    let shown = memo({
        let (id, draft) = (id.clone(), draft.clone());
        move |_| edits.with(|all| idea_draft::shown_text(&draft, all.get(&id)))
    });
    let change = move |apply: &dyn Fn(&mut IssueText)| {
        edits.update(|all| {
            let mut text = idea_draft::shown_text(&draft, all.get(&id));
            apply(&mut text);
            let base = draft.clone();
            all.insert(id.clone(), DraftEdit { base, text });
        });
    };
    let change_title = {
        let change = change.clone();
        move |ev| {
            let value = event_target_value(&ev);
            change(&|text| text.title.clone_from(&value));
        }
    };
    let change_body = move |ev| {
        let value = event_target_value(&ev);
        change(&|text| text.body.clone_from(&value));
    };
    view! {
        <section class="draft" aria-label="Issue の下書き">
            <div class="draft-head">
                <h3>"Issue の下書き"</h3>
            </div>
            <input
                type="text"
                class="draft-text"
                aria-label="Issue の題"
                prop:value=move || shown.with(|text| text.title.clone())
                prop:readOnly=move || disabled.get()
                on:input=change_fn(change_title)
            />
            <textarea
                class="draft-text"
                rows="12"
                aria-label="Issue の本文"
                prop:value=move || shown.with(|text| text.body.clone())
                prop:readOnly=move || disabled.get()
                on:input=change_fn(change_body)
            ></textarea>
        </section>
    }
}

/// 企画ごとの「下書きができたら確認せずに Issue を作る」の切り替え。値はスナップショットから読む。
///
/// 選ぶとすぐ保存する。オンにすると以後は確認なしで GitHub に Issue ができる強い設定なので、
/// 何が起きるかと戻し方を欄の下に書き、保存できたことを文字で返す（#354）。
#[component]
pub fn AutoSetting(shared: Shared, project: ProjectId) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 直前に保存できた値。保存の手応えとして出す。
    let saved = RwSignal::new(None::<ApprovalMode>);
    let auto = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|snapshot| {
                snapshot
                    .as_ref()
                    .is_some_and(|s| idea_draft::is_auto(&s.idea_issue_settings, &project))
            })
        }
    });
    let change = move |ev: web_sys::Event| {
        let Some(input) = ev
            .target()
            .and_then(|t| t.dyn_into::<HtmlInputElement>().ok())
        else {
            return;
        };
        let mode = match input.checked() {
            true => ApprovalMode::Auto,
            false => ApprovalMode::Manual,
        };
        let project = project.clone();
        busy.set(true);
        error.set(None);
        saved.set(None);
        spawn_local(async move {
            match client::set_idea_issue_setting(project, mode, client::new_key()).await {
                Ok(_) => {
                    saved.try_set(Some(mode));
                }
                Err(failure) => {
                    // 変えられなかったので、欄を元に戻す。
                    input.set_checked(mode == ApprovalMode::Manual);
                    error.try_set(Some(format!("設定を変えられませんでした：{failure}")));
                }
            }
            busy.try_set(false);
        });
    };
    view! {
        <div class="actions">
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=move || auto.get()
                    disabled=move || busy.get()
                    on:change=change_fn(change)
                />
                "この企画は、下書きができたら確認せずに Issue を作る"
            </label>
            {move || saved.get().map(|mode| {
                let text = match mode {
                    ApprovalMode::Auto => "保存しました（オン）",
                    ApprovalMode::Manual => "保存しました（オフ）",
                };
                view! { <span class="hint" role="status">{text}</span> }
            })}
        </div>
        <p class="hint idea-auto-note">
            {move || if auto.get() {
                "オンです。この企画の Idea は、AI の下書きができしだい確認なしで GitHub に Issue として作られます（いま作成中の下書きにも効きます）。チェックを外せば、以後は下書きを確かめてから作ります。"
            } else {
                "オンにすると、この企画の Idea は AI の下書きができしだい確認なしで GitHub に Issue として作られます。チェックを外せばいつでも戻せます。"
            }}
        </p>
        {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
    }
}
