//! ホームと判断待ちのほかの画面。WASM を分けるビルド（`split` の feature。`build.sh` が
//! wasm-split-cli のあるときに付ける）では、画面ごとに別の WASM に分け、初めて開いたときに読む（#520）。
//! 最初に読む WASM が小さくなる。feature がなければ、ふつうの関数として同じ WASM に入る。
//!
//! `#[lazy]` の関数は、引数も戻り値も具体的な型にする（総称型と `impl Trait` は使えない）。

use deck_api::{ProjectId, SessionId, ThreadId, TrackId, WorkRef};
use leptos::prelude::*;

use crate::route::Page;
use crate::sync::Shared;
use crate::view::activity::ActivityPage;
use crate::view::add_project::AddProjectPage;
use crate::view::agents::AgentsPage;
use crate::view::host_load::LoadPage;
use crate::view::ideas::{IdeasPage, IdeasState};
use crate::view::models::ModelsPage;
use crate::view::notifications::NotificationsPage;
use crate::view::perf_budget::PerfPage;
use crate::view::pick::Pick;
use crate::view::project_settings::ProjectSettingsPage;
use crate::view::quick_reply::QuickRepliesPage;
use crate::view::reading::{ReadingPage, WorkPage};
use crate::view::reports::HistoryPage;
use crate::view::search::SearchPage;
use crate::view::search_stats::SearchStatsPage;
use crate::view::session::SessionPage;
use crate::view::thread_list::ThreadListPage;
use crate::view::thread_page::ThreadPageView;
use crate::view::timeline_page::TimelinePageView;
use crate::view::vault::DocsPage;
use crate::view::works::WorksPage;

/// 画面が使う、全体で1つの状態。
#[derive(Clone, Copy)]
pub(super) struct PageState {
    pub shared: Shared,
    pub ideas: IdeasState,
    pub pick: Pick,
    pub search_query: RwSignal<String>,
}

/// `page` の画面を作る。ホームと判断待ちは `root` がその場で作るので、ここでは空を返す。
pub(super) async fn page_view(page: Page, state: PageState) -> AnyView {
    let PageState {
        shared,
        ideas,
        pick,
        search_query,
    } = state;
    match page {
        Page::Works(project) => works(shared, project).await,
        Page::Reading => reading(shared).await,
        Page::Work(work) => work_page(shared, work).await,
        Page::Agents => agents(shared).await,
        Page::Ideas(project) => idea_list(shared, ideas, project, false).await,
        Page::NewIdea => idea_list(shared, ideas, None, true).await,
        Page::Timeline => timeline(shared).await,
        Page::Models => models(shared).await,
        Page::Load => host_load(shared).await,
        Page::Notifications => notifications().await,
        Page::QuickReplies => quick_replies().await,
        Page::Perf => perf().await,
        Page::SearchStats => search_stats().await,
        Page::NewProject => new_project(shared).await,
        Page::Search => search(shared, search_query).await,
        Page::Threads(project) => threads(shared, project).await,
        Page::Thread(thread) => thread_page(shared, thread).await,
        Page::Session(session) => session_page(shared, session).await,
        Page::ProjectSettings(project) => settings(shared, project, pick).await,
        Page::Dot(project) => dot(shared, project, pick).await,
        Page::Activity(project) => activity(shared, project).await,
        Page::History(project) => history(shared, project).await,
        Page::Docs(project, track) => docs(shared, project, track).await,
        Page::Home | Page::Attention | Page::AttentionItem(_) => ().into_any(),
    }
}

#[cfg_attr(feature = "split", lazy)]
async fn works(shared: Shared, project: ProjectId) -> AnyView {
    view! { <WorksPage shared=shared project=project /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn reading(shared: Shared) -> AnyView {
    view! { <ReadingPage shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn work_page(shared: Shared, work: WorkRef) -> AnyView {
    view! { <WorkPage shared=shared work=work /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn agents(shared: Shared) -> AnyView {
    view! { <AgentsPage shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn idea_list(
    shared: Shared,
    ideas: IdeasState,
    project: Option<ProjectId>,
    compose: bool,
) -> AnyView {
    view! { <IdeasPage shared=shared state=ideas project=project compose=compose /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn timeline(shared: Shared) -> AnyView {
    view! { <TimelinePageView shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn models(shared: Shared) -> AnyView {
    view! { <ModelsPage shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn host_load(shared: Shared) -> AnyView {
    view! { <LoadPage shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn notifications() -> AnyView {
    view! { <NotificationsPage /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn quick_replies() -> AnyView {
    view! { <QuickRepliesPage /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn perf() -> AnyView {
    view! { <PerfPage /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn search_stats() -> AnyView {
    view! { <SearchStatsPage /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn new_project(shared: Shared) -> AnyView {
    view! { <AddProjectPage shared=shared /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn search(shared: Shared, query: RwSignal<String>) -> AnyView {
    view! { <SearchPage shared=shared query=query /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn threads(shared: Shared, project: ProjectId) -> AnyView {
    view! { <ThreadListPage shared=shared project=project /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn thread_page(shared: Shared, thread: ThreadId) -> AnyView {
    view! { <ThreadPageView shared=shared thread=thread /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn session_page(shared: Shared, session: SessionId) -> AnyView {
    view! { <SessionPage shared=shared session=session /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn settings(shared: Shared, project: ProjectId, pick: Pick) -> AnyView {
    view! { <ProjectSettingsPage shared=shared project=project pick=pick /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn dot(shared: Shared, project: ProjectId, pick: Pick) -> AnyView {
    view! { <crate::view::dot::DotPage shared=shared project=project pick=pick /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn activity(shared: Shared, project: ProjectId) -> AnyView {
    view! { <ActivityPage shared=shared project=project /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn history(shared: Shared, project: ProjectId) -> AnyView {
    view! { <HistoryPage shared=shared project=project /> }.into_any()
}

#[cfg_attr(feature = "split", lazy)]
async fn docs(shared: Shared, project: ProjectId, track: Option<TrackId>) -> AnyView {
    view! { <DocsPage shared=shared project=project track=track /> }.into_any()
}
