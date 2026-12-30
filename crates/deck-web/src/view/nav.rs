//! 案C の左の欄（企画の一覧と、判断待ち・Idea などの入口）と、スマホ幅の下のタブ。
//!
//! 今までの歯車のメニューの中身は左の欄の「その他」に移す。「その他」は畳める節で、押しても本文は
//! 変えない（既定は開いておき、通信量を抑える切り替えなどがすぐ見えるようにする。#314・#369）。
//! スマホ幅では左の欄を畳み、下のタブ（Deck・判断待ち・Idea・全体の流れ・Agent・その他）にする（#330）。

use deck_api::ProjectId;
use leptos::prelude::*;

use crate::agent_list;
use crate::base::Connection;
use crate::browser;
use crate::cards::{self, ProjectCard, SourceHealth};
use crate::route::{self, Page, Tab};
use crate::sync::Shared;
use crate::view::cloud::CloudMenu;
use crate::view::devices::DeviceMenu;
use crate::view::icons::{
    bot_icon, bulb_icon, chevron_icon, close_icon, grid_icon, inbox_icon, more_icon, pin_icon,
    pulse_icon, sidebar_icon,
};
use crate::view::lazy_part::{Part, split_fn};
use crate::view::minute;
use crate::view::parts::{IconSize, ProjectIcon};
use crate::view::pins;
use crate::view::saver::SaverSwitch;
use crate::view::small::{For, Memo, Show, click_fn, effect, memo};
use crate::view::snooze as snoozing;
use crate::view::terminal::TerminalMenu;
use crate::view::theme::ThemeSwitch;
use crate::view::time::{now, utc_offset_secs};
use crate::view::unread::{self, NewDot};

/// 入口の数の印：件数と、押したときに開く1件の行き先。0件なら `None`。
type Jump = Memo<Option<(usize, String)>>;

/// 開いている判断待ちの数（スヌーズ中を除く）と、一覧のいちばん上の1件。
fn waiting_jump(shared: Shared) -> Jump {
    memo(move |_| {
        shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            let first = snoozing::shown(s).into_iter().next()?;
            Some((snoozing::count(s), route::attention_href(&first.id)))
        })
    })
}

/// 終わって未読のセッションの数と、いちばん新しい1件（#482）。何を未読に数えるかは、入口の新着の印と同じ
/// （[`unread::agents_have_new`]）で、bot が知らせる作業のセッションは入れない（一覧の組には出すので、組の件数の
/// ほうが多いことがある）。
fn finished_jump(shared: Shared) -> Jump {
    memo(move |_| {
        shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            let bots = unread::projects_with_bot(s);
            let unread = unread::agents_unread(s).filter(|x| !unread::reported_by_bot(s, &bots, x));
            let ids = agent_list::finished_unread(s, unread, minute::server_now(shared.clock_skew));
            Some((ids.len(), route::session_href(ids.first()?)))
        })
    })
}

/// Agent の一覧に出るセッション（bot を除く）に、まだ読んでいない返答や知らせがあるか（未読の印）。
fn agents_new(shared: Shared) -> Memo<bool> {
    memo(move |_| {
        shared
            .snapshot
            .with(|s| s.as_ref().is_some_and(unread::agents_have_new))
    })
}

/// 「その他」の中にある行き先のタブか。左の欄では、その他を畳んでいる間はその他の行に選択の印を付ける。
fn in_more(tab: Tab) -> bool {
    matches!(
        tab,
        Tab::Search
            | Tab::Reading
            | Tab::Models
            | Tab::Load
            | Tab::Notifications
            | Tab::QuickReplies
            | Tab::Perf
            | Tab::SearchStats
    )
}

/// 下のタブに並べる行き先か。それ以外の画面にいるときは、下のタブの「その他」に選択の印を付ける。
fn in_tab_bar(tab: Tab) -> bool {
    matches!(
        tab,
        Tab::Deck | Tab::Attention | Tab::Ideas | Tab::Timeline | Tab::Agents
    )
}

/// 数の印。押すと1件を直接開く（#482）。`which` はどの1件か（「1件」の前に付ける言葉）。リンクの中にリンクは置けないので、行き先のリンクの隣に
/// 置いて重ねる。
fn jump_badge(
    jump: Jump,
    what: &'static str,
    which: &'static str,
    key: &'static str,
    class: &'static str,
) -> impl IntoView {
    // 数や行き先が変わっても要素は作り直さず、置いた焦点を落とさない。
    let count = move || jump.with(|j| j.as_ref().map_or(0, |(n, _)| *n));
    let label = move || format!("{what} {} 件。{which}1件を開く", count());
    view! {
        <Show when=move || jump.with(Option::is_some)>
            <a
                class="nav-jump"
                href=move || jump.with(|j| j.as_ref().map(|(_, href)| href.clone()))
                title=label
                aria-label=label
                data-ui="nav-jump"
                data-ui-key=key
            >
                <span class=class>{count}</span>
            </a>
        </Show>
    }
}

/// Agent の入口の新着の点。数の印（終わって未読）が出ていれば、重ねて出さない。
fn agents_dot(fresh: Memo<bool>, finished: Jump) -> impl IntoView {
    move || (fresh.get() && finished.with(Option::is_none)).then(|| view! { <NewDot /> })
}

/// 畳み状態1つ。ブラウザに覚え、開き直しても保つ。
#[derive(Clone, Copy)]
struct Fold {
    part: &'static str,
    on: RwSignal<bool>,
}

impl Fold {
    fn new(part: &'static str) -> Self {
        Self {
            part,
            on: RwSignal::new(browser::stored_nav_collapsed(part)),
        }
    }

    fn toggle(self) {
        let next = !self.on.get_untracked();
        browser::store_nav_collapsed(self.part, next);
        self.on.set(next);
    }
}

/// 節の見出し。押すと、その節の中身を畳む・開く。バー全体を畳んでいる間は出さない。
#[component]
fn SectionHead(
    fold: Fold,
    name: &'static str,
    key: &'static str,
    href: Option<&'static str>,
) -> impl IntoView {
    view! {
        <div class="nav-section-head">
            {href.map(|href| view! {
                <a class="nav-heading" href=href title="企画の一覧">{name}</a>
            })}
            {href.is_none().then(|| view! { <span class="nav-heading">{name}</span> })}
            {(href == Some(route::HOME_HREF)).then(|| view! {
                <a class="nav-fold nav-add" href=route::NEW_PROJECT_HREF title="企画を足す" aria-label="企画を足す" data-ui="nav-add-project">
                    <span aria-hidden="true">"＋"</span>
                </a>
            })}
            <button
                type="button"
                class="nav-fold"
                class:folded=move || fold.on.get()
                title=format!("{name}を畳む・開く")
                aria-label=format!("{name}を畳む・開く")
                aria-expanded=move || (!fold.on.get()).to_string()
                data-ui="nav-section-toggle"
                data-ui-key=key
                on:click=click_fn(move |_| fold.toggle())
            >
                {chevron_icon()}
            </button>
        </div>
    }
}

/// 左の欄。広い画面ではどの画面でも左に置く。
/// 全体を畳むとアイコンだけの細い帯になり、企画の一覧と入口の節は個別にも畳める。
#[component]
pub fn DeckNav(shared: Shared, page: Signal<Page>) -> impl IntoView {
    let Shared { snapshot, mode, .. } = shared;
    let show_icons = memo(move |_| !mode.get().mode.is_saver());
    let board = memo(move |_| snapshot.with(|s| s.as_ref().map(pins::board)));
    let active =
        memo(move |_| board.with(|b| b.as_ref().map(|b| b.active.clone()).unwrap_or_default()));
    let inactive = memo(move |_| board.with(|b| b.as_ref().map_or(0, |b| b.inactive.len())));
    let current = memo(move |_| page.with(|p| p.project().map(|id| id.0.clone())));
    let tab = Signal::derive(move || page.with(Page::tab));
    let waiting = waiting_jump(shared);
    let finished = finished_jump(shared);
    let agents_fresh = agents_new(shared);
    // その他の節。畳んだ状態をブラウザに覚え、既定は開いておく。
    let more_fold = Fold::new("more");
    let more_open = move || !more_fold.on.get();
    let bar = Fold::new("bar");
    let projects_fold = Fold::new("projects");
    let entries_fold = Fold::new("entries");

    let link = move |target: Tab,
                     key: &'static str,
                     href: &'static str,
                     icon: AnyView,
                     name: &'static str,
                     dot: Option<AnyView>,
                     jump: Option<AnyView>| {
        let on = move || tab.get() == target;
        view! {
            <div class="nav-row">
                <a
                    class="nav-link"
                    class:on=on
                    href=href
                    title=name
                    aria-label=move || {
                        if target == Tab::Agents && agents_fresh.get() {
                            format!("{name}（新着あり）")
                        } else {
                            name.to_owned()
                        }
                    }
                    aria-current=move || on().then_some("page")
                    data-ui="nav-link"
                    data-ui-key=key
                >
                    {icon}
                    <span class="nav-label">{name}</span>
                    {dot}
                </a>
                {jump}
            </div>
        }
    };

    view! {
        <nav
            class="deck-nav"
            class:collapsed=move || bar.on.get()
            aria-label="企画と入口"
            data-ui="deck-nav"
        >
            <button
                type="button"
                class="nav-link nav-bar-toggle"
                title=move || if bar.on.get() { "左のバーを開く" } else { "左のバーを畳む" }
                aria-label=move || if bar.on.get() { "左のバーを開く" } else { "左のバーを畳む" }
                aria-expanded=move || (!bar.on.get()).to_string()
                data-ui="nav-toggle"
                on:click=click_fn(move |_| bar.toggle())
            >
                {sidebar_icon()}
                <span class="nav-label">"バーを畳む"</span>
            </button>
            <a class="nav-link nav-home" href=route::HOME_HREF title="企画の一覧" aria-label="企画の一覧" data-ui="nav-home">
                {grid_icon()}
            </a>
            <SectionHead fold=projects_fold name="企画" key="projects" href=Some(route::HOME_HREF) />
            <div class="nav-section" class:folded=move || projects_fold.on.get()>
            <ul class="nav-projects" aria-label="Active の企画">
                <For
                    each=move || active.get()
                    key=|card| card.clone()
                    children=move |card| {
                        let id = ProjectId(card.id.clone());
                        let bot_new = Signal::derive(move || {
                            snapshot.with(|s| s.as_ref().is_some_and(|s| unread::bot_has_new(s, &id)))
                        });
                        view! { <NavProject card=card current=current show_icon=show_icons bot_new=bot_new /> }
                    }
                />
            </ul>
            {move || match board.with(Option::is_some) {
                false => Some(view! { <p class="weak nav-note">"読み込み中…"</p> }.into_any()),
                true => (inactive.get() > 0).then(|| view! {
                    <a class="nav-note nav-inactive" href=route::HOME_HREF>
                        {format!("Inactive の企画 {} 件", inactive.get())}
                    </a>
                }.into_any()),
            }}
            </div>
            <hr class="nav-rule" />
            <SectionHead fold=entries_fold name="入口" key="entries" href=None />
            <div class="nav-section" class:folded=move || entries_fold.on.get()>
            {link(Tab::Attention, "attention", route::ATTENTION_HREF, inbox_icon().into_any(), "判断待ち", None,
                Some(jump_badge(waiting, "判断待ち", "いちばん上の", "attention", "nav-count").into_any()))}
            {link(Tab::Ideas, "ideas", route::IDEAS_HREF, bulb_icon().into_any(), "Idea", None, None)}
            {link(Tab::Timeline, "timeline", route::TIMELINE_HREF, pulse_icon().into_any(), "全体の流れ", None, None)}
            {link(Tab::Agents, "agents", route::AGENTS_HREF, bot_icon().into_any(), "Agent",
                Some(agents_dot(agents_fresh, finished).into_any()),
                Some(jump_badge(finished, "終わって未読", "いちばん新しい", "agents", "nav-count count-unread").into_any()))}
            // その他は節を開く・畳むだけで、本文は変えない。選択の印は1か所だけにするので、ここに付けるのは
            // 中の行き先にいて、その他を畳んでいる間だけ（開いていれば中の行き先に印が付く）。
            <button
                type="button"
                class="nav-link nav-more-toggle"
                class:on=move || !more_open() && in_more(tab.get())
                title=move || if more_open() { "その他を畳む" } else { "その他を開く" }
                aria-expanded=move || more_open().to_string()
                data-ui="nav-more"
                on:click=click_fn(move |_| more_fold.toggle())
            >
                {more_icon()}
                <span class="nav-label">"その他"</span>
                <span class="nav-more-chevron" class:folded=move || !more_open()>{chevron_icon()}</span>
            </button>
            <Show when=more_open>
                <div class="nav-more menu-body">
                    <LazyMoreMenu shared=shared page=page on_pick=Callback::new(|()| ()) />
                </div>
            </Show>
            </div>
        </nav>
    }
}

/// 左の欄の企画1つ。名前、判断待ちの数、進みの横棒。アイコンは企画の色相（#172）で描き、
/// ピン留めした企画には押しピンの印を付ける（付け外しは Deck の企画のプレートで行う）。
#[component]
fn NavProject(
    card: ProjectCard,
    current: Memo<Option<String>>,
    show_icon: Memo<bool>,
    /// 企画の bot に、まだ読んでいない返答や知らせがあるか。
    bot_new: Signal<bool>,
) -> impl IntoView {
    let ProjectCard {
        id,
        name,
        href,
        icon_url,
        attention,
        columns,
        hue,
        pinned,
        ..
    } = card;
    let progress = columns.progress();
    let key = id.clone();
    let hover = format!("{} · Done {} / {}", name, columns.done, columns.total());
    let on = move || current.with(|c| c.as_deref() == Some(id.as_str()));
    view! {
        <li class="has-hue" style=format!("--hue: {hue}")>
            <a
                class="nav-project"
                class:is-pinned=pinned
                class:on=on.clone()
                href=href
                aria-current=move || on().then_some("page")
                data-ui="nav-project"
                data-ui-key=key
                title=hover
            >
                <span class="nav-project-head">
                    <ProjectIcon name=name.clone() url=icon_url size=IconSize::Small show_image=show_icon />
                    <span class="nav-project-name">{name}</span>
                    {pinned.then(|| view! { <span class="nav-pin" role="img" aria-label="ピン留め" title="ピン留め">{pin_icon()}</span> })}
                    {move || bot_new.get().then(|| view! { <NewDot /> })}
                    {(attention > 0).then(|| view! {
                        <span class="nav-count nav-count-warn" title="判断待ち">
                            <span class="visually-hidden">"判断待ち "</span>
                            {attention}
                        </span>
                    })}
                </span>
                {progress_bar(progress)}
            </a>
        </li>
    }
}

/// 進みの横棒。`progress` は 0〜100（Done の割合）。
pub fn progress_bar(progress: u32) -> impl IntoView {
    view! {
        <span
            class="progress"
            role="progressbar"
            aria-label="Done の割合"
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow=progress.to_string()
            aria-valuetext=format!("{progress}%")
        >
            <i style=format!("--progress: {progress}%")></i>
        </span>
    }
}

/// 「その他」の中身。今までの歯車のメニューの中身（全体の画面、端末、通信と取得）。
/// 全体の流れと Agent は、左の欄でも下のタブでも外に並べるので、ここには入れない。
/// 「その他」の中身を、WASM を分けるビルドでは別の WASM から読んで出す（#520）。中のクラウド接続と端末の
/// 設定は起動に要らないので、最初に読む WASM から外す。読むまでの一瞬は「読み込み中…」を出す。
#[component]
fn LazyMoreMenu(shared: Shared, page: Signal<Page>, on_pick: Callback<()>) -> impl IntoView {
    Part::new("メニュー")
        .loading(|| view! { <p class="weak menu-line">"読み込み中…"</p> })
        .show(move || more_menu(shared, page, on_pick))
}

split_fn! {
    fn more_menu(shared: Shared, page: Signal<Page>, on_pick: Callback<()>) -> AnyView {
        view! { <MoreMenu shared=shared page=page on_pick=on_pick /> }.into_any()
    }
}

#[component]
fn MoreMenu(
    shared: Shared,
    page: Signal<Page>,
    /// 行き先を選んだとき。下のタブの欄を閉じるのに使う。
    on_pick: Callback<()>,
) -> impl IntoView {
    let Shared {
        snapshot,
        connection,
        ..
    } = shared;
    let tab = Signal::derive(move || page.with(Page::tab));
    let current = memo(move |_| page.with(|p| p.project().cloned()));
    // 取得元ごとの行。「接続」の印もここから決める（#315）。
    let sources = memo(move |_| {
        let online = connection.get() == Connection::Online;
        snapshot.with(|s| {
            s.as_ref()
                .map(|s| cards::source_rows(s, online, now(), utc_offset_secs()))
                .unwrap_or_default()
        })
    });
    let health = memo(move |_| sources.with(|rows| cards::sources_health(rows)));
    let menu_link =
        move |target: Tab, key: &'static str, href: &'static str, name: &'static str| {
            let on = move || tab.get() == target;
            view! {
                <a
                    href=href
                    class:on=on
                    aria-current=move || on().then_some("page")
                    on:click=click_fn(move |_| on_pick.run(()))
                    data-ui="menu-link"
                    data-ui-key=key
                >
                    {name}
                </a>
            }
        };
    view! {
        {move || current.get().map(|project| view! {
            <section>
                <h2>"この企画"</h2>
                <a href=route::settings_href(&project) on:click=click_fn(move |_| on_pick.run(()))>"企画の設定"</a>
            </section>
        })}
        <section>
            <h2>"全体"</h2>
            {menu_link(Tab::Search, "search", route::SEARCH_HREF, "探す")}
            {menu_link(Tab::Reading, "reading", route::READING_HREF, "Issue と PR")}
            {menu_link(Tab::Models, "models", route::MODELS_HREF, "モデルと推論")}
            {menu_link(Tab::Load, "load", route::LOAD_HREF, "稼働状況")}
            {menu_link(Tab::Perf, "perf", route::PERF_HREF, "表示の速さ")}
            {menu_link(Tab::SearchStats, "search-stats", route::SEARCH_STATS_HREF, "検索の質")}
            {menu_link(Tab::Notifications, "notifications", route::NOTIFICATIONS_HREF, "通知")}
        </section>
        <section>
            <h2>"この端末の設定"</h2>
            {menu_link(Tab::QuickReplies, "quick-replies", route::QUICK_REPLIES_HREF, "定型文")}
            <ThemeSwitch />
        </section>
        <DeviceMenu shared=shared />
        <TerminalMenu on_pick=on_pick />
        <CloudMenu snapshot=shared.snapshot />
        <section>
            <h2>"通信と取得"</h2>
            <SaverSwitch shared=shared />
            <p class="menu-line">
                {move || match connection.get() {
                    Connection::Connecting => view! { <span class="link-state">"接続中"</span> }.into_any(),
                    Connection::Online => view! {
                        <span class=health_class(health.get())>{online_label(health.get())}</span>
                    }.into_any(),
                    Connection::Offline(_) => view! {
                        <span class="link-state offline">
                            {move || retry_label(shared.retry_in.get())}
                        </span>
                    }.into_any(),
                }}
            </p>
            <ul aria-label="取得元">
                {move || sources.get().into_iter().map(|row| view! {
                    <li class="menu-line" data-ui="source-status" data-ui-key=row.key>
                        <span class=health_class(row.health)>{row.name}</span>
                        <span class="weak">{row.text}</span>
                        {row.note.map(|note| view! { <span class="weak menu-note">{note}</span> })}
                    </li>
                }).collect_view()}
            </ul>
        </section>
    }
}

/// スマホ幅の下のタブ。Deck・判断待ち・Idea・全体の流れ・Agent・その他。その他は下から欄を開く。
#[component]
pub fn TabBar(shared: Shared, page: Signal<Page>) -> impl IntoView {
    let tab = Signal::derive(move || page.with(Page::tab));
    let waiting = waiting_jump(shared);
    let finished = finished_jump(shared);
    // 未読の印。Deck は企画の bot、Agent は Agent の一覧。
    let bots_fresh = memo(move |_| {
        shared
            .snapshot
            .with(|s| s.as_ref().is_some_and(unread::any_bot_has_new))
    });
    let agents_fresh = agents_new(shared);
    let sheet = RwSignal::new(false);
    effect(move |_| {
        page.track();
        sheet.set(false);
    });
    // Esc で閉じ、焦点を「その他」のボタンへ戻す（#220）。
    let more_button = NodeRef::<leptos::html::Button>::new();
    let esc = window_event_listener(leptos::ev::keydown, move |event: web_sys::KeyboardEvent| {
        if event.key() == "Escape" && !event.is_composing() && sheet.get_untracked() {
            event.prevent_default();
            sheet.set(false);
            if let Some(button) = more_button.get_untracked() {
                let _ = button.focus();
            }
        }
    });
    on_cleanup(move || esc.remove());
    let more_on = memo(move |_| sheet.get() || !in_tab_bar(tab.get()));
    let item = move |target: Tab,
                     key: &'static str,
                     href: &'static str,
                     icon: AnyView,
                     name: &'static str,
                     dot: Option<AnyView>,
                     jump: Option<AnyView>| {
        let on = move || !sheet.get() && tab.get() == target;
        view! {
            <div class="tab-cell">
                <a
                    class="tab-item"
                    class:on=on
                    href=href
                    aria-current=move || on().then_some("page")
                    data-ui="tab-item"
                    data-ui-key=key
                >
                    <span class="tab-icon">{icon}{dot}</span>
                    <span class="tab-label">{name}</span>
                </a>
                {jump}
            </div>
        }
    };
    view! {
        <Show when=move || sheet.get()>
            <div class="sheet-backdrop" on:click=click_fn(move |_| sheet.set(false))></div>
            <div class="sheet menu-body" role="dialog" aria-label="その他">
                // 閉じる手がかりを画面に出す（#368）。背景を押しても、Esc でも閉じる。
                <div class="sheet-head">
                    <h2 class="sheet-title">"その他"</h2>
                    <button
                        type="button"
                        class="icon-button sheet-close"
                        title="閉じる"
                        aria-label="その他を閉じる"
                        data-ui="sheet-close"
                        on:click=click_fn(move |_| sheet.set(false))
                    >
                        {close_icon()}
                    </button>
                </div>
                <LazyMoreMenu shared=shared page=page on_pick=Callback::new(move |()| sheet.set(false)) />
            </div>
        </Show>
        <nav class="tab-bar" aria-label="タブ" data-ui="tab-bar">
            {item(Tab::Deck, "deck", route::HOME_HREF, grid_icon().into_any(), "Deck",
                Some((move || bots_fresh.get().then(|| view! { <NewDot /> })).into_any()), None)}
            {item(Tab::Attention, "attention", route::ATTENTION_HREF, inbox_icon().into_any(), "判断待ち", None,
                Some(jump_badge(waiting, "判断待ち", "いちばん上の", "attention", "tab-count").into_any()))}
            {item(Tab::Ideas, "ideas", route::IDEAS_HREF, bulb_icon().into_any(), "Idea", None, None)}
            {item(Tab::Timeline, "timeline", route::TIMELINE_HREF, pulse_icon().into_any(), "全体の流れ", None, None)}
            {item(Tab::Agents, "agents", route::AGENTS_HREF, bot_icon().into_any(), "Agent",
                Some(agents_dot(agents_fresh, finished).into_any()),
                Some(jump_badge(finished, "終わって未読", "いちばん新しい", "agents", "tab-count count-unread").into_any()))}
            <button
                type="button"
                class="tab-item"
                class:on=move || more_on.get()
                aria-expanded=move || sheet.get().to_string()
                data-ui="tab-item"
                data-ui-key="more"
                node_ref=more_button
                on:click=click_fn(move |_| sheet.update(|open| *open = !*open))
            >
                <span class="tab-icon">{more_icon()}</span>
                <span class="tab-label">"その他"</span>
            </button>
        </nav>
    }
}

/// 取得元と「接続」の印の色。色は補助で、失敗と未取得は横の文にも書く。
fn health_class(health: SourceHealth) -> &'static str {
    match health {
        SourceHealth::Ok => "link-state online",
        SourceHealth::Unknown => "link-state",
        SourceHealth::Failed => "link-state failed",
    }
}

/// サービスにつながっているときの「接続」の文。どの取得元かは下の行に出す。
fn online_label(health: SourceHealth) -> &'static str {
    match health {
        SourceHealth::Ok => "接続",
        SourceHealth::Unknown => "接続（未取得あり）",
        SourceHealth::Failed => "接続（取得の失敗あり）",
    }
}

/// その他の欄に出す、つながっていないときの状態。待っていれば次に試すまでの秒数を添える。
fn retry_label(retry_in: Option<u32>) -> String {
    match retry_in {
        Some(n) => format!("オフライン（{n}秒後につなぎ直す）"),
        None => "つなぎ直している".to_owned(),
    }
}
