//! 企画の設定。上のバーの歯車から開く。Active の切り替え、アイコンの変更、種類のタグの付け外し、
//! AI を動かす PC とデータの PC、dot の書き込みの承認、mod の設定を置く。

use deck_api::ProjectId;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::cards;
use crate::client;
use crate::deck;
use crate::route;
use crate::sync::Shared;
use crate::view::dot_approval::DotApprovalPanel;
use crate::view::host_panel::HostPanel;
use crate::view::icon_panel::IconPanel;
use crate::view::kind_panel::KindPanel;
use crate::view::mod_settings::ModSettings;
use crate::view::parts::{BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle};
use crate::view::pick::Pick;

#[component]
pub fn ProjectSettingsPage(shared: Shared, project: ProjectId, pick: Pick) -> impl IntoView {
    let summary = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| (p.name.clone(), cards::icon_url(p).is_some()))
            })
        }
    });
    let kinds = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.kinds.clone())
                    .unwrap_or_default()
            })
        }
    });
    // 本文は名前が変わったときだけ作り直す。アイコンを変えても、入力中の mod の設定は残る。
    let name = Memo::new(move |_| summary.with(|s| s.as_ref().map(|s| s.0.clone())));
    let loaded = Memo::new(move |_| shared.snapshot.with(Option::is_some));
    let has_icon = Memo::new(move |_| summary.with(|s| matches!(s, Some((_, true)))));
    let deck = route::works_href(&project);
    let project = StoredValue::new(project);
    view! {
        {move || match (loaded.get(), name.get()) {
            (false, _) => view! { <Loading /> }.into_any(),
            (true, None) => view! {
                <a class="button" href=route::HOME_HREF>"← Projects"</a>
                <p class="weak">"この企画は見つかりません。"</p>
            }
            .into_any(),
            (true, Some(name)) => {
                let href = deck.clone();
                view! {
                <PageHead>
                    <BackLink href=href label=name />
                    <PageTitle>"企画の設定"</PageTitle>
                </PageHead>
                <ActivePanel shared=shared project=project.get_value() />
                <IconPanel project=project.get_value() has_icon=has_icon />
                <KindPanel shared=shared project=project.get_value() kinds=kinds />
                <HostPanel project=project.get_value() />
                <DotApprovalPanel shared=shared project=project.get_value() />
                <ModSettings project=project.get_value() pick=pick />
                <p class="weak">
                    "Agent のモデルと推論の強さは "
                    <a href=route::MODELS_HREF>"モデルと推論"</a>
                    " で決める。"
                </p>
                }
                .into_any()
            }
        }}
    }
}

/// 企画の Active を切り替える。非アクティブの企画は上のバーの帯から外れ、一覧の後ろに並ぶ。
#[component]
fn ActivePanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let snapshot = shared.snapshot;
    let active = Memo::new({
        let project = project.clone();
        move |_| {
            snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .is_some_and(|p| p.active)
            })
        }
    });
    let switching = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let toggle = move |_| {
        let project = project.clone();
        let next = !active.get_untracked();
        switching.set(true);
        error.set(None);
        spawn_local(async move {
            match client::set_project_active(&project, next).await {
                // 出来事のストリームを待たずに、応答を画面に当てる。
                Ok(updated) => snapshot.update(|s| {
                    if let Some(s) = s {
                        deck::put_project(s, updated);
                    }
                }),
                Err(failure) => error.set(Some(failure.to_string())),
            }
            switching.set(false);
        });
    };
    view! {
        <div class="actions">
            <span>{move || if active.get() { "Active" } else { "非アクティブ" }}</span>
            <button type="button" disabled=move || switching.get() on:click=toggle>
                {move || if active.get() { "非アクティブにする" } else { "アクティブにする" }}
            </button>
        </div>
        {move || error.get().map(|message| view! {
            <Notice kind=NoticeKind::Error>{format!("切り替えに失敗しました：{message}")}</Notice>
        })}
    }
}
