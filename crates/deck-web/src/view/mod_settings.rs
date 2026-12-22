//! 企画の設定の画面に置く、mod（UI pick）の設定の欄。設定を取って出し、保存で置き換える。

use crate::view::small::{For, Show, change_fn, click_fn, spawn_local};
use deck_api::ProjectId;
use leptos::prelude::*;

use crate::client;
use crate::mods::{UiPickForm, UrlRow};
use crate::view::parts::{Loading, Notice, NoticeKind};
use crate::view::pick::Pick;

#[component]
pub fn ModSettings(project: ProjectId, pick: Pick) -> impl IntoView {
    view! {
        <details class="fold" open=true>
            <summary>"mod の設定"</summary>
            <UiPickPanel project=project pick=pick />
        </details>
    }
}

#[component]
fn UiPickPanel(project: ProjectId, pick: Pick) -> impl IntoView {
    // 取れるまでは欄を出さない。取れていない設定を、空の欄で上書きしないためである。
    let form = RwSignal::new(None::<UiPickForm>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);

    spawn_local({
        let project = project.clone();
        async move {
            match client::fetch_project_mods(&project).await {
                Ok(list) => form.set(Some(UiPickForm::from_saved(&list.mods))),
                Err(failure) => error.set(Some(failure.to_string())),
            }
        }
    });

    let save = move |_| {
        let Some(request) = form.with_untracked(|f| f.as_ref().map(UiPickForm::request)) else {
            return;
        };
        let project = project.clone();
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            match client::set_project_mod(&project, &request).await {
                Ok(result) => {
                    form.set(Some(UiPickForm::from_saved(&[result])));
                    saved.set(true);
                    pick.reload();
                }
                // 断られても欄はそのまま残し、直して送り直せるようにする。
                Err(failure) => error.set(Some(failure.to_string())),
            }
            busy.set(false);
        });
    };

    // 欄を1つ直す。直したら「保存した」の表示を消す。
    let edit = move |change: &dyn Fn(&mut UiPickForm)| {
        form.update(|f| {
            if let Some(f) = f {
                change(f);
            }
        });
        saved.set(false);
    };
    let checked = move |read: fn(&UiPickForm) -> bool| form.with(|f| f.as_ref().is_some_and(read));

    view! {
        <section class="card draft" aria-label="UI pick の設定">
            <h3>"UI pick（画面の要素を選んで指示を出す）"</h3>
            <Show when=move || form.with(Option::is_some)>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || checked(|f| f.enabled)
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            edit(&|f| f.enabled = on);
                        })
                    />
                    "有効にする"
                </label>
                <p class="hint">"指示をこの企画で受ける画面"</p>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || checked(|f| f.deck_web)
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            edit(&|f| f.deck_web = on);
                        })
                    />
                    "Project Deck の Web の画面（/web/）"
                </label>
                <For
                    each=move || {
                        form.with(|f| {
                            f.as_ref()
                                .map(|f| f.urls.iter().map(|row| row.key).collect::<Vec<_>>())
                                .unwrap_or_default()
                        })
                    }
                    key=|key| *key
                    children=move |key| {
                        let value = move |read: fn(&UrlRow) -> &String| {
                            form.with(|f| {
                                f.as_ref()
                                    .and_then(|f| f.urls.iter().find(|row| row.key == key))
                                    .map(|row| read(row).clone())
                                    .unwrap_or_default()
                            })
                        };
                        let write = move |change: &dyn Fn(&mut UrlRow)| {
                            edit(&|f| {
                                if let Some(row) = f.urls.iter_mut().find(|row| row.key == key) {
                                    change(row);
                                }
                            });
                        };
                        view! {
                            <div class="actions">
                                <input
                                    type="url"
                                    class="draft-text"
                                    aria-label="origin"
                                    placeholder="origin（http://127.0.0.1:8000）"
                                    prop:value=move || value(|row| &row.origin)
                                    on:input=change_fn(move |ev| {
                                        let text = event_target_value(&ev);
                                        write(&|row| row.origin.clone_from(&text));
                                    })
                                />
                                <input
                                    type="text"
                                    class="draft-text"
                                    aria-label="path_prefix"
                                    placeholder="path_prefix（/report/）"
                                    prop:value=move || value(|row| &row.path_prefix)
                                    on:input=change_fn(move |ev| {
                                        let text = event_target_value(&ev);
                                        write(&|row| row.path_prefix.clone_from(&text));
                                    })
                                />
                                <button type="button" on:click=click_fn(move |_| edit(&|f| f.remove_url(key)))>
                                    "外す"
                                </button>
                            </div>
                        }
                    }
                />
                <div class="actions">
                    <button type="button" on:click=click_fn(move |_| edit(&|f| f.push_url("", "")))>
                        "別のオリジンの画面を足す"
                    </button>
                    <button
                        type="button"
                        class="primary"
                        disabled=move || busy.get()
                        on:click=click_fn(save.clone())
                    >
                        // 画面全体ではなく、この欄だけを保存することが分かる名前にする（#360）。
                        "mod の設定を保存"
                    </button>
                </div>
            </Show>
            <Show when=move || form.with(Option::is_none) && error.with(Option::is_none)>
                <Loading />
            </Show>
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || {
                error
                    .get()
                    .map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })
            }}
        </section>
    }
}
