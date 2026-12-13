//! 画面の切り替え。上のバーを出し、URL の `#` 以降を読んで本文の画面を選ぶ。

use leptos::prelude::*;
use leptos::tachys::reactive_graph::OwnedView;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::Closure;

use crate::route::{self, Page};
use crate::sync::Shared;
use crate::view::activity::ActivityPage;
use crate::view::agents::AgentsPage;
use crate::view::answer;
use crate::view::app::App;
use crate::view::attention::AttentionPage;
use crate::view::dot::DotPage;
use crate::view::host_load::LoadPage;
use crate::view::ideas::{IdeasPage, IdeasState};
use crate::view::minute;
use crate::view::models::ModelsPage;
use crate::view::nav::{DeckNav, TabBar};
use crate::view::notifications::NotificationsPage;
use crate::view::overnight::{self, OvernightBand};
use crate::view::palette::CommandPalette;
use crate::view::pick::{Pick, PickHost};
use crate::view::pins;
use crate::view::project_settings::ProjectSettingsPage;
use crate::view::quick_reply::QuickRepliesPage;
use crate::view::reading::{ReadingPage, WorkPage};
use crate::view::reports::HistoryPage;
use crate::view::saver::SaverBand;
use crate::view::search::SearchPage;
use crate::view::session::SessionPage;
use crate::view::side_rail::{RailState, WithSideRail};
use crate::view::snooze;
use crate::view::thread_list::ThreadListPage;
use crate::view::thread_page::ThreadPageView;
use crate::view::timeline_page::TimelinePageView;
use crate::view::top::{Notices, Refresh, TopBar};
use crate::view::unread;
use crate::view::vault::DocsPage;
use crate::view::works::WorksPage;

/// 今の `location.hash` が指す画面を持つ信号。ブラウザの戻る・進むでも切り替わる。
fn current_page() -> RwSignal<Page> {
    let read = || {
        web_sys::window()
            .and_then(|window| window.location().hash().ok())
            .map(|hash| route::parse(&hash))
            .unwrap_or(Page::Home)
    };
    let page = RwSignal::new(read());
    let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        page.set(read());
        if let Some(window) = web_sys::window() {
            window.scroll_to_with_x_and_y(0.0, 0.0);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window
            .add_event_listener_with_callback("hashchange", on_change.as_ref().unchecked_ref());
    }
    // 画面を開いている間はずっと要るので、解放しない。
    on_change.forget();
    page
}

#[component]
pub fn Root(shared: Shared) -> impl IntoView {
    let page = current_page();
    let refresh = Refresh::new();
    let pick = Pick::new();
    let ideas = IdeasState::new();
    let rail = RailState::new();
    // 1タップの答えの送る待ちの見張り。画面ごとの Owner の外（ここ）に付け、どの画面でも動かす。
    answer::install(shared.snapshot);
    // 相対時刻のための、1分ごとに進む今。画面の外に1つだけ置き、どの画面からも読む。
    minute::install();
    // おやすみモードの状態。上のバーのボタンと本文の上の帯が読む。
    overnight::install();
    // 判断待ちのスヌーズの時計と片付け。同じく画面の外に付ける。
    snooze::install(shared);
    // 未読の印の既読の位置の読み直しと片付け。同じく画面の外に付ける。
    unread::install(shared);
    // 企画のピン留めの、ほかのタブの変更の見張り。同じく画面の外に付ける。
    pins::install();
    // 探す語。画面の外に持ち、開いた先から戻っても残す。
    let search_query = RwSignal::new(String::new());
    // 通信量の帯は、どの画面でも一番上に出す。その下を案C の形にする：左に企画と入口の欄、
    // 右に本文（右上に照準と更新）。スマホ幅では左の欄を畳み、下のタブにする。
    view! {
        <SaverBand shared=shared />
        {(!embedded_frame()).then(|| view! { <PickHost shared=shared page=page pick=pick /> })}
        <div class="shell">
        <DeckNav shared=shared page=Signal::from(page) />
        <div class="shell-main">
        <TopBar shared=shared refresh=refresh pick=pick page=Signal::from(page) />
        <main>
            <Notices shared=shared refresh=refresh />
            <OvernightBand />
            {move || {
                let current = page.get();
                let rail_beside = current.shows_side_rail();
                // 画面ごとに Owner を分ける。この閉包の Owner は画面を替えても作り直されず（片付けてから
                // 使い回される）、そこへ置いた context は片付けで消えない。画面が自分の Owner に
                // `provide_context` すると、捨てた画面の値（中の信号はもう片付いている）が次の画面に
                // 見えてしまう（#51：bot の画面の `PaneScroll` を次の画面が拾い、読んで異常終了した）。
                // 子の Owner に作り、描くときもその Owner の下で描く（`OwnedView`）。
                let owner = Owner::new();
                let view = owner.with(|| {
                    let body = match current {
                        Page::Home => view! { <App shared=shared /> }.into_any(),
                        Page::Attention => view! { <AttentionPage shared=shared /> }.into_any(),
                        Page::AttentionItem(item) => {
                            view! { <AttentionPage shared=shared focus=item /> }.into_any()
                        }
                        Page::Works(project) => view! { <WorksPage shared=shared project=project /> }.into_any(),
                        Page::Session(session) => view! { <SessionPage shared=shared session=session /> }.into_any(),
                        Page::Ideas(project) => view! { <IdeasPage shared=shared state=ideas project=project /> }.into_any(),
                        Page::NewIdea => view! { <IdeasPage shared=shared state=ideas project=None compose=true /> }.into_any(),
                        Page::Threads(project) => view! { <ThreadListPage shared=shared project=project /> }.into_any(),
                        Page::Thread(thread) => view! { <ThreadPageView shared=shared thread=thread /> }.into_any(),
                        Page::Work(work) => view! { <WorkPage shared=shared work=work /> }.into_any(),
                        Page::Reading => view! { <ReadingPage shared=shared /> }.into_any(),
                        other => {
                            let fut = lazy_page(other, shared, ideas, pick, search_query);
                            view! { <Suspense fallback=|| view! { <Loading /> }>{Suspend::new(fut)}</Suspense> }.into_any()
                        }
                    };
                    if rail_beside {
                        view! { <WithSideRail shared=shared state=rail>{body}</WithSideRail> }.into_any()
                    } else {
                        body
                    }
                });
                OwnedView::new_with_owner(view, owner)
            }}
        </main>
        </div>
        </div>
        <TabBar shared=shared page=Signal::from(page) />
        <CommandPalette shared=shared />
    }
}

/// 会話の右の欄に開かれた画面か（`?embed=quote`）。欄の中では、ふだんの UI pick は出さない。
fn embedded_frame() -> bool {
    web_sys::window()
        .and_then(|w| w.location().search().ok())
        .is_some_and(|search| deck_pick::quote::is_embedded(&search))
}

/// 試し（#520）：ホームと判断待ち以外の画面を、分けた WASM から読む。
async fn lazy_page(
    page: Page,
    shared: Shared,
    ideas: IdeasState,
    pick: Pick,
    search_query: RwSignal<String>,
) -> AnyView {
    match page {
        Page::Works(project) => lazy_works(shared, project).await,
        Page::Reading => lazy_reading(shared).await,
        Page::Work(work) => lazy_work(shared, work).await,
        Page::Agents => lazy_agents(shared).await,
        Page::Ideas(project) => lazy_ideas(shared, ideas, project, false).await,
        Page::NewIdea => lazy_ideas(shared, ideas, None, true).await,
        Page::Timeline => lazy_timeline(shared).await,
        Page::Models => lazy_models(shared).await,
        Page::Load => lazy_load(shared).await,
        Page::Notifications => lazy_notifications().await,
        Page::QuickReplies => lazy_quick().await,
        Page::Search => lazy_search(shared, search_query).await,
        Page::Threads(project) => lazy_threads(shared, project).await,
        Page::Thread(thread) => lazy_thread(shared, thread).await,
        Page::Session(session) => lazy_session(shared, session).await,
        Page::ProjectSettings(project) => lazy_settings(shared, project, pick).await,
        Page::Dot(project) => lazy_dot(shared, project).await,
        Page::Activity(project) => lazy_activity(shared, project).await,
        Page::History(project) => lazy_history(shared, project).await,
        Page::Docs(project, track) => lazy_docs(shared, project, track).await,
        Page::Home | Page::Attention | Page::AttentionItem(_) => ().into_any(),
    }
}

use crate::view::parts::Loading;
use deck_api::{ProjectId, SessionId, ThreadId, TrackId, WorkRef};

#[lazy]
fn lazy_works(shared: Shared, project: ProjectId) -> AnyView {
    view! { <WorksPage shared=shared project=project /> }.into_any()
}
#[lazy]
fn lazy_reading(shared: Shared) -> AnyView {
    view! { <ReadingPage shared=shared /> }.into_any()
}
#[lazy]
fn lazy_work(shared: Shared, work: WorkRef) -> AnyView {
    view! { <WorkPage shared=shared work=work /> }.into_any()
}
#[lazy]
fn lazy_agents(shared: Shared) -> AnyView {
    view! { <AgentsPage shared=shared /> }.into_any()
}
#[lazy]
fn lazy_ideas(
    shared: Shared,
    ideas: IdeasState,
    project: Option<ProjectId>,
    compose: bool,
) -> AnyView {
    view! { <IdeasPage shared=shared state=ideas project=project compose=compose /> }.into_any()
}
#[lazy]
fn lazy_timeline(shared: Shared) -> AnyView {
    view! { <TimelinePageView shared=shared /> }.into_any()
}
#[lazy]
fn lazy_models(shared: Shared) -> AnyView {
    view! { <ModelsPage shared=shared /> }.into_any()
}
#[lazy]
fn lazy_load(shared: Shared) -> AnyView {
    view! { <LoadPage shared=shared /> }.into_any()
}
#[lazy]
fn lazy_notifications() -> AnyView {
    view! { <NotificationsPage /> }.into_any()
}
#[lazy]
fn lazy_quick() -> AnyView {
    view! { <QuickRepliesPage /> }.into_any()
}
#[lazy]
fn lazy_search(shared: Shared, query: RwSignal<String>) -> AnyView {
    view! { <SearchPage shared=shared query=query /> }.into_any()
}
#[lazy]
fn lazy_threads(shared: Shared, project: ProjectId) -> AnyView {
    view! { <ThreadListPage shared=shared project=project /> }.into_any()
}
#[lazy]
fn lazy_thread(shared: Shared, thread: ThreadId) -> AnyView {
    view! { <ThreadPageView shared=shared thread=thread /> }.into_any()
}
#[lazy]
fn lazy_session(shared: Shared, session: SessionId) -> AnyView {
    view! { <SessionPage shared=shared session=session /> }.into_any()
}
#[lazy]
fn lazy_settings(shared: Shared, project: ProjectId, pick: Pick) -> AnyView {
    view! { <ProjectSettingsPage shared=shared project=project pick=pick /> }.into_any()
}
#[lazy]
fn lazy_dot(shared: Shared, project: ProjectId) -> AnyView {
    view! { <DotPage shared=shared project=project /> }.into_any()
}
#[lazy]
fn lazy_activity(shared: Shared, project: ProjectId) -> AnyView {
    view! { <ActivityPage shared=shared project=project /> }.into_any()
}
#[lazy]
fn lazy_history(shared: Shared, project: ProjectId) -> AnyView {
    view! { <HistoryPage shared=shared project=project /> }.into_any()
}
#[lazy]
fn lazy_docs(shared: Shared, project: ProjectId, track: Option<TrackId>) -> AnyView {
    view! { <DocsPage shared=shared project=project track=track /> }.into_any()
}
