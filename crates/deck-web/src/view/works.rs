//! Deck の下の層：企画の作業を列に並べた看板（deck-ui の `works_header` と `works_board`）。

use deck_api::{Column, MeasurementTarget, ProjectId, Tag, TrackId};
use leptos::prelude::*;

use crate::agent_list;
use crate::base::Connection;
use crate::browser;
use crate::cards::{
    self, BoardCard, column_class, column_key, column_label, column_progress, column_stage_class,
};
use crate::client;
use crate::gestures::{Act, Place};
use crate::markdown::safe_external;
use crate::pulse::{PulseKind, PulseLine};
use crate::route;
use crate::sync::Shared;
use crate::view::add_project::AddedProjectBand;
use crate::view::bot_pane::BotPane;
use crate::view::external_prs::ExternalPrBand;
use crate::view::gestures;
use crate::view::icons::{back_icon, bot_icon};
use crate::view::idea_consult::{IdeaConsultButton, show_returned_card};
use crate::view::idea_judge::IdeaJudgeEntry;
use crate::view::idea_swipe::IdeaSwipeEntry;
use crate::view::idea_triage::IdeaTriagePanel;
use crate::view::lazy_part::{Part, split_fn};
use crate::view::markdown::copy_text;
use crate::view::measurement::{MeasurementChip, MeasurementIndex, MeasurementPanel};
use crate::view::merge_queue::{MergeQueueBand, PrReviewBand, QueueMoveButton};
use crate::view::minute;
use crate::view::outside_issues::OutsideIssueBand;
use crate::view::parts::{
    ColumnHeading, Entry, IconSize, Loading, Notice, NoticeKind, ProjectIcon, entry_icon,
    priority_chip, tag_row,
};
use crate::view::releases::ReleaseBand;
use crate::view::screen_photos::{PhotosIndex, TrackPhotosPanel};
use crate::view::side_rail::RailAttention;
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::snooze as snoozing;
use crate::view::time::{self, now, utc_offset_secs};
use crate::view::track_order::{OrderPanel, TrackModelPanel, order_rows, order_texts};
use crate::view::unread::{self, NewDot};

#[component]
pub fn WorksPage(shared: Shared, project: ProjectId) -> impl IntoView {
    let Shared { snapshot, mode, .. } = shared;
    // カードの「計測の契約」の札と、作業の詳細の欄が使う一覧（#205）。
    MeasurementIndex::provide();
    // 作業の詳細の「時間の使い方」が使う、企画の Track ごとの直近7日の行（#254）。開いたときに1回だけ読む。
    TimeUseIndex::provide(project.clone());
    // 作業の詳細の「場所」が使う、企画の Track の worktree・ブランチ・PR（#488）。欄を開いたときに読む。
    PlacesIndex::provide(project.clone());
    // 作業の詳細の「画面の写真」が使う、読んだ写真の一覧（#1225）。欄を開いたときに読む。
    provide_context(PhotosIndex::new());
    let show_icon = memo(move |_| !mode.get().mode.is_saver());
    let show_more = RwSignal::new(false);
    // スマホ幅で開いている列（1つまで）。はじめは WIP を開き、見出しを押して畳むと `None`。
    let picked = RwSignal::new(Some(Column::InProgress));
    // 完了の列で、今日より前に完了した分も出すか（#2295）。保存せず、開き直すと「今日」に戻る。
    let done_all = RwSignal::new(false);
    // 相談のスレッドの「カードへ戻る」で来たら、そのカードの列を出す（#166）。
    show_returned_card(shared, &project, show_more, picked, done_all);
    // 列を折りたたみにする狭い画面か。画面の幅が変わったら合わせる（列の要素と role が変わる）。
    let narrow_now = RwSignal::new(narrow_screen());
    // 看板・bot の欄・判断待ちの3つを横に並べる広い画面か（#384）。
    let three_panes = RwSignal::new(three_panes_fit());
    // bot の欄を開いているか。広い画面では看板の右に並べ、開け閉めを覚えておく（既定は閉じて、
    // 看板を広く使う。#351）。広くない画面では右から重ねて開き、開いたまま始めはしない。
    // 3つを並べる画面では既定で開き、畳んだことを別に覚える。
    let bot_open = RwSignal::new(bot_starts_open(three_panes.get_untracked()));
    let asks_open = RwSignal::new(!pane_hidden(ASKS_HIDDEN_KEY));
    // 判断待ちの欄は、3つを並べる幅になって初めて作る。そのあと狭めても外さず、書きかけの答えを残して
    // CSS で隠す。
    let asks_made = RwSignal::new(three_panes.get_untracked());
    let resize = window_event_listener(leptos::ev::resize, move |_| {
        let now = narrow_screen();
        if narrow_now.get_untracked() != now {
            narrow_now.set(now);
        }
        let now = three_panes_fit();
        if three_panes.get_untracked() != now {
            three_panes.set(now);
            if now {
                asks_made.set(true);
            }
            bot_open.set(bot_starts_open(now));
        }
    });
    on_cleanup(move || resize.remove());
    let narrow = Signal::from(narrow_now);
    effect(move |previous: Option<()>| {
        let open = bot_open.get();
        if previous.is_none() {
            return;
        }
        if three_panes.get_untracked() {
            store_pane_hidden(BOT_HIDDEN_KEY, !open);
        } else if browser::wide_screen() {
            browser::store_bot_pane_open(open);
        }
    });
    let summary = memo({
        let project = project.clone();
        move |_| {
            snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| {
                        snoozing::with(|snoozes, now| {
                            cards::project_card_except(s, &project, &|item| {
                                snoozes.is_snoozed(&item.id, now)
                            })
                        })
                    })
                    .map(|card| {
                        (
                            card.name,
                            card.icon_url,
                            card.priority,
                            card.columns,
                            card.attention,
                            card.hue,
                        )
                    })
            })
        }
    });
    let loaded = memo(move |_| snapshot.with(Option::is_some));
    // bot の新着。狭い画面で bot の欄を閉じているときに、開くボタンへ印を出す。
    let bot_new = memo({
        let project = project.clone();
        move |_| snapshot.with(|s| s.as_ref().is_some_and(|s| unread::bot_has_new(s, &project)))
    });
    let dot_project = project.clone();
    let pane_project = project.clone();
    let id = project.0;
    let head_key = id.clone();
    let board_key = id.clone();
    let columns = memo(move |_| cards::board_columns(show_more.get()));
    // 出している列から外れたら、WIP に戻す。
    effect(move |_| {
        let gone = |column| !columns.with(|c| c.contains(&column));
        if picked.get_untracked().is_some_and(gone) {
            picked.set(Some(Column::InProgress));
        }
    });
    // 左右のスワイプで、スマホ幅の列を移る。向きと列の対応と入り切りは `crate::gestures`（#264）。
    let touch_x = StoredValue::new(None::<i32>);
    let step = move |delta: isize| {
        let next = cards::swipe_column(&columns.get_untracked(), picked.get_untracked(), delta);
        picked.set(next);
    };

    view! {
        <div
            class="works-split"
            class:bot-open=move || bot_open.get()
            class:three-panes=move || three_panes.get()
            class:asks-open=move || asks_open.get()
        >
        <section class="works-center" aria-label="看板">
        {move || match (loaded.get(), summary.get()) {
            (false, _) => view! { <Loading /> }.into_any(),
            (true, None) => view! {
                <a class="button" href=route::HOME_HREF>"← Deck"</a>
                <p class="weak">"この企画は見つかりません。"</p>
            }
            .into_any(),
            (true, Some((name, icon, priority, columns, attention, hue))) => view! {
                <div class="works-head has-hue" style=format!("--hue: {hue}") data-ui="works-head" data-ui-key=head_key.clone()>
                    <a class="icon-button works-back" href=route::HOME_HREF title="Deck へ" aria-label="Deck へ">{back_icon()}</a>
                    <ProjectIcon name=name.clone() url=icon size=IconSize::Small show_image=show_icon />
                    <h1 class="works-name">{name}</h1>
                    {priority_chip(priority)}
                    <span class="works-stats weak" data-ui="works-stats">
                        {format!("Track {} · WIP {} · 判断待ち {attention}", columns.open(), columns.wip)}
                    </span>
                    <a
                        class="button works-docs"
                        href=route::docs_href(&ProjectId(head_key.clone()), None)
                        title="企画の書類を開く"
                        data-ui="works-docs"
                    >
                        "書類"
                    </a>
                    <button
                        type="button"
                        class="icon-button works-bot"
                        class:on=move || bot_open.get()
                        title=move || if bot_open.get() { "bot の欄を閉じる" } else { "bot の欄を開く" }
                        aria-expanded=move || bot_open.get().to_string()
                        aria-label=move || {
                            match (bot_open.get(), bot_new.get()) {
                                (true, _) => "bot の欄を閉じる",
                                (false, true) => "bot の欄を開く（新着あり）",
                                (false, false) => "bot の欄を開く",
                            }
                        }
                        data-ui="works-bot"
                        on:click=click_fn(move |_| bot_open.update(|open| *open = !*open))
                    >
                        {bot_icon()}
                        {move || bot_new.get().then(|| view! { <NewDot /> })}
                    </button>
                </div>
            }
            .into_any(),
        }}
        <Show when=move || summary.with(Option::is_some)>
            // 看板全体の列の出し方。列の下に浮かせると列の操作に見えるので、看板の上に置く（#371）。
            <div class="board-view" data-ui="board-view">
                <label class="check board-more">
                    <input type="checkbox" bind:checked=show_more />
                    "看板に Idea と Done の列も出す"
                </label>
                <span class="hint">
                    {move || if show_more.get() {
                        "5列（Idea・Todo・WIP・Preview・Done）を出しています"
                    } else {
                        "いまは Todo・WIP・Preview の3列です"
                    }}
                </span>
            </div>
            <AddedProjectBand shared=shared project=dot_project.clone() />
            <PrReviewBand shared=shared project=dot_project.clone() />
            <MergeQueueBand shared=shared project=dot_project.clone() />
            <OutsideIssueBand shared=shared project=dot_project.clone() />
            <ExternalPrBand shared=shared project=dot_project.clone() />
            <ReleaseBand shared=shared project=dot_project.clone() />
            <div
                class="board"
                role=move || (!narrow.get()).then_some("list")
                data-ui="works-board"
                data-ui-key=board_key.clone()
                on:touchstart=move |ev: web_sys::TouchEvent| {
                    touch_x.set_value(ev.changed_touches().get(0).map(|t| t.client_x()));
                }
                on:touchend=move |ev: web_sys::TouchEvent| {
                    let start = touch_x.get_value();
                    let end = ev.changed_touches().get(0).map(|t| t.client_x());
                    if let (Some(start), Some(end)) = (start, end) {
                        match gestures::current().swiped(Place::Board, f64::from(end - start), 0.0) {
                            Some(Act::ColumnForward) => step(1),
                            Some(Act::ColumnBack) => step(-1),
                            _ => {}
                        }
                    }
                    touch_x.set_value(None);
                }
            >
                <For
                    each=move || columns.get()
                    key=|column| *column
                    children={
                        let id = id.clone();
                        move |column| view! { <WorkColumn shared=shared project=id.clone() column=column picked=picked narrow=narrow done_all=done_all /> }
                    }
                />
            </div>
        </Show>
        </section>
        <Show when=move || summary.with(Option::is_some)>
            <div class="bot-backdrop" on:click=click_fn(move |_| bot_open.set(false))></div>
            <BotPane shared=shared project=pane_project.clone() open=bot_open />
        </Show>
        // bot の欄とは別の Show に置く（bot の欄が provide_context した値を、こちらで拾わないため）。
        <Show when=move || asks_made.get() && summary.with(Option::is_some)>
            <AsksPane shared=shared open=asks_open />
        </Show>
        </div>
    }
}

/// 3つを並べる画面の、右端の判断待ちの欄（#384）。中身はチャットの右の欄と同じ部品で、全企画の先頭の
/// 数件を出す。畳むと開け閉めのボタンだけが残る（ボタンは同じ要素のままなので、焦点は動かない）。
#[component]
fn AsksPane(shared: Shared, open: RwSignal<bool>) -> impl IntoView {
    let label = move || {
        if open.get() {
            "判断待ちの欄を畳む"
        } else {
            "判断待ちの欄を開く"
        }
    };
    let toggle = move |_| {
        let next = !open.get_untracked();
        store_pane_hidden(ASKS_HIDDEN_KEY, !next);
        open.set(next);
    };
    view! {
        <aside class="asks-pane" aria-label="判断待ちの欄" data-ui="asks-pane">
            <button
                type="button"
                class="icon-button asks-toggle"
                title=label
                aria-label=label
                aria-expanded=move || open.get().to_string()
                data-ui="asks-toggle"
                on:click=click_fn(toggle)
            >
                {crate::view::icons::sidebar_icon()}
            </button>
            <Show when=move || open.get()>
                <RailAttention shared=shared />
            </Show>
        </aside>
    }
}

/// 看板・bot の欄・判断待ちの3つを横に並べる画面の幅の下限（CSS の px、#384）。並べ方は
/// style/245-three-panes.css が `three-panes` のクラスで決めるので、境はここだけに置く。
const THREE_PANES_MIN_PX: f64 = 1760.0;

/// 3つを横に並べられる広さの画面か。
fn three_panes_fit() -> bool {
    screen_width().is_some_and(|width| width >= THREE_PANES_MIN_PX)
}

/// 3つを並べる画面で、bot の欄・判断待ちの欄を畳んだことを覚えるキー。
const BOT_HIDDEN_KEY: &str = "deck-web.three-panes.bot-hidden";
const ASKS_HIDDEN_KEY: &str = "deck-web.three-panes.asks-hidden";

fn pane_hidden(key: &str) -> bool {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item(key).ok().flatten())
        .is_some_and(|value| value == "1")
}

/// 畳んだかを保存する。書けなくても画面は動く。
fn store_pane_hidden(key: &str, hidden: bool) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = if hidden {
            storage.set_item(key, "1")
        } else {
            storage.remove_item(key)
        };
    }
}

/// 画面を開いたとき（と、3つを並べる幅をまたいだとき）に、bot の欄を開いておくか。
fn bot_starts_open(three_panes: bool) -> bool {
    if three_panes {
        !pane_hidden(BOT_HIDDEN_KEY)
    } else {
        browser::wide_screen() && browser::stored_bot_pane_open()
    }
}

/// 列を折りたたみにする画面の幅の上限（CSS の px、style/240-responsive.css の `@media (max-width: 759px)`）。
const NARROW_MAX_PX: f64 = 759.0;

/// 列を折りたたみにする狭い画面か。
fn narrow_screen() -> bool {
    screen_width().is_some_and(|width| width <= NARROW_MAX_PX)
}

/// 画面の幅（CSS の px）。
fn screen_width() -> Option<f64> {
    web_sys::window()?.inner_width().ok()?.as_f64()
}

#[component]
fn WorkColumn(
    shared: Shared,
    project: String,
    column: Column,
    /// スマホ幅で開いている列。ほかの列は見出しだけに畳む。
    picked: RwSignal<Option<Column>>,
    /// 狭い画面か。狭い画面では列を折りたたみ（details／summary）にする。
    narrow: Signal<bool>,
    /// 完了の列で、今日より前の分も出すか。
    done_all: RwSignal<bool>,
) -> impl IntoView {
    let board = project.clone();
    let range = (column == Column::Done).then_some(done_all);
    let minute = minute::current(shared.clock_skew);
    let tracks = memo(move |_| {
        // つながっている間は、観測の新しさはサービスの値を信じる（古くなれば出来事が来て取り直す）。
        // 切れている間は、応答が古くなったら出来事が来なくても1分のうちに「観測できていない」に下げる。
        let live = shared.connection.with(|c| matches!(c, Connection::Online));
        minute.track();
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    let now = minute::server_now(shared.clock_skew);
                    // 完了の列は、既定では端末の時間帯で今日の分だけ（#2295）。1分ごとに数え直す。
                    let all = column != Column::Done || done_all.get();
                    cards::board_cards_where(s, &board, column, now, live, |c| {
                        all || cards::done_today(c.done_at, now, time::local_date)
                    })
                })
                .unwrap_or_default()
        })
    });
    // 候補の列だけ、採用するカードを選べる。
    let selected = (column == Column::Idea).then(|| RwSignal::new(Vec::<String>::new()));
    if let Some(selected) = selected {
        // 列から消えたカード（採用して Todo に移ったものなど）は、選んだものから外す。
        effect(move |_| {
            let ids: Vec<String> = tracks.with(|t| t.iter().map(|c| c.id.clone()).collect());
            selected.update(|s| s.retain(|id| ids.contains(id)));
        });
    }
    // 狭い画面では列を details/summary の折りたたみにし、見出しのタップか Enter・Space で開け閉めする
    // （▶/▼）。開いている列は `picked`（既定は WIP）で決め、左右のスワイプでも移る。
    // 広い画面では section の列を並べる。
    let fold = move |ev: leptos::ev::MouseEvent| {
        ev.prevent_default();
        picked.update(|open| *open = (*open != Some(column)).then_some(column));
    };
    view! {
        {move || if narrow.get() {
            view! {
                <details
                    class="column column-fold"
                    aria-label=column_label(column)
                    prop:open=move || picked.get() == Some(column)
                    data-ui="column"
                    data-ui-key=column_key(column)
                >
                    <summary
                        class=format!("column-heading column-fold-head {}", column_class(column))
                        on:click=click_fn(fold)
                    >
                        <span class="column-fold-inner">
                            <span class="dot" aria-hidden="true"></span>
                            <span class="column-fold-marker" aria-hidden="true">"▶"</span>
                            <span class="column-name">{column_label(column)}</span>
                            <span class="column-count">{move || tracks.with(Vec::len)}</span>
                        </span>
                    </summary>
                    <WorkColumnBody shared=shared project=project.clone() selected=selected tracks=tracks range=range />
                </details>
            }
            .into_any()
        } else {
            view! {
                <section
                    class="column"
                    role="listitem"
                    aria-label=column_label(column)
                    data-ui="column"
                    data-ui-key=column_key(column)
                >
                    <ColumnHeading
                        name=column_label(column)
                        class=column_class(column)
                        count=Signal::derive(move || tracks.with(Vec::len))
                    />
                    <WorkColumnBody shared=shared project=project.clone() selected=selected tracks=tracks range=range />
                </section>
            }
            .into_any()
        }}
    }
}

/// 列の中身（採用の欄とカードの一覧）。広い画面の section と、狭い画面の details で共用する。
#[component]
fn WorkColumnBody(
    shared: Shared,
    project: String,
    selected: Option<RwSignal<Vec<String>>>,
    tracks: Memo<Vec<BoardCard>>,
    /// 完了の列の「今日／すべて」。ほかの列では `None`。
    range: Option<RwSignal<bool>>,
) -> impl IntoView {
    let range = range.map(|all| {
        let project = project.clone();
        Part::new("完了の列の切り替え")
            .show(move || done_range(shared, project.clone(), tracks, all))
    });
    view! {
        {range}
        {selected.map(|selected| {
            let project = project.clone();
            view! {
                <AdoptBar selected=selected />
                <div class="adopt-bar">
                    <IdeaSwipeEntry shared=shared project=project.clone() />
                    <IdeaJudgeEntry shared=shared project=project />
                </div>
            }
        })}
        <ul class="work-cards">
            <For
                each=move || tracks.get()
                // 行は Track の ID で見分ける。値が変わってもカードは作り直さず、開いていた確かめ、断られた
                // わけ、焦点を残す（#2461）。変わった値は、カードの中で読み直す。
                key=|card| card.id.clone()
                children={
                    let project = project.clone();
                    move |first: BoardCard| {
                        let card = memo(move |before: Option<&BoardCard>| {
                            let found = tracks.with(|t| t.iter().find(|c| c.id == first.id).cloned());
                            // 列から消えた直後は、行が片付くまで前の値を出す。
                            found.unwrap_or_else(|| before.unwrap_or(&first).clone())
                        });
                        view! { <TrackCardView shared=shared project=project.clone() card=card selected=selected /> }
                    }
                }
            />
        </ul>
    }
}

split_fn! {
    /// 完了の列の「今日／すべて」（#2295）。看板の WASM の予算に収めるため、分けるビルドでは別の WASM に置く。
    fn done_range(
        shared: Shared,
        project: String,
        tracks: Memo<Vec<BoardCard>>,
        all: RwSignal<bool>,
    ) -> AnyView {
        view! { <DoneRange shared=shared project=project tracks=tracks all=all /> }.into_any()
    }
}

/// 切り替えと、出すカードがないときの文。
#[component]
fn DoneRange(
    shared: Shared,
    project: String,
    tracks: Memo<Vec<BoardCard>>,
    all: RwSignal<bool>,
) -> impl IntoView {
    // 今日の分が0件でも、前の分があるかで文を変える。
    let any = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().is_some_and(|s| {
                s.tracks
                    .iter()
                    .any(|c| c.track.project.0 == project && c.track.column == Column::Done)
            })
        })
    });
    let choice = move |value: bool, label: &'static str| {
        view! {
            <button
                type="button"
                aria-pressed=move || (all.get() == value).to_string()
                on:click=click_fn(move |_| all.set(value))
            >
                {label}
            </button>
        }
    };
    view! {
        <div class="done-range" role="group" aria-label="完了の列に出す範囲">
            {choice(false, "今日")}
            {choice(true, "すべて")}
        </div>
        {move || tracks.with(Vec::is_empty).then(|| view! {
            <p class="weak done-empty">
                {if any.get() {
                    "今日完了した Track はありません。前に完了した分は「すべて」で見られます。"
                } else {
                    "完了した Track はまだありません。"
                }}
            </p>
        })}
    }
}

/// 動きの様子の行の色を選ぶクラス。
fn pulse_class(line: &PulseLine) -> &'static str {
    match (line.kind, line.warn) {
        (_, true) => "pulse-warn",
        (PulseKind::Moving, false) => "pulse-moving",
        (PulseKind::Waiting, false) => "pulse-waiting",
        (PulseKind::Idle, false) => "pulse-idle",
        (PulseKind::Unobserved, false) => "pulse-unobserved",
        // 終わったものと同じく、目立たせない。
        (PulseKind::Paused, false) => "pulse-ended",
        (PulseKind::Ended, false) => "pulse-ended",
    }
}

/// PR の札の文言。`Draft #12` は「PR Draft」、ほかは「PR」にする（番号はカードの左上に出す）。
fn pr_kind(label: &str) -> String {
    if label.starts_with("Draft") {
        "PR Draft".to_owned()
    } else {
        "PR".to_owned()
    }
}

/// 外のページ（GitHub）は新しいタブで開き、画面の中の行き先は同じタブで開く。
fn entry_link(href: String, external: bool, class: &'static str, children: AnyView) -> AnyView {
    if external {
        view! {
            <a class=class href=safe_external(href) target="_blank" rel="noopener noreferrer">{children}</a>
        }
        .into_any()
    } else {
        view! { <a class=class href=href>{children}</a> }.into_any()
    }
}

/// 候補の列の上の欄。チェックを付けたカードを、まとめて採用（Todo に移す）する。
/// 候補から採用・未着手へ上げるのは利用者だけで、bot は動かさない。
#[component]
fn AdoptBar(selected: RwSignal<Vec<String>>) -> impl IntoView {
    let sending = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let count = move || selected.with(Vec::len);
    let any = move || selected.with(|s| !s.is_empty());
    let adopt = move |_| {
        let ids = selected.get_untracked();
        if ids.is_empty() {
            return;
        }
        sending.set(true);
        error.set(None);
        spawn_local(async move {
            let mut failed = Vec::new();
            for id in ids {
                // 移せたカードは列から消え、選んだものからも外れる。
                if let Err(e) = client::move_track(&TrackId(id), Column::Todo).await {
                    failed.push(e.to_string());
                }
            }
            if !failed.is_empty() {
                error.try_set(Some(format!(
                    "{} 件を採用できません：{}",
                    failed.len(),
                    failed.join("、")
                )));
            }
            sending.try_set(false);
        });
    };
    view! {
        <div class="adopt-bar" data-ui="adopt-bar">
            <span class="weak">
                {move || match count() {
                    0 => "採用するカードにチェックを付ける".to_owned(),
                    n => format!("{n} 件を選んでいる"),
                }}
            </span>
            <button
                type="button"
                class="primary"
                data-ui="adopt"
                disabled=move || sending.get() || count() == 0
                on:click=click_fn(adopt)
            >
                {move || match count() {
                    0 => "採用".to_owned(),
                    n => format!("{n} 件を採用"),
                }}
            </button>
            <Show when=any>
                <button
                    type="button"
                    data-ui="adopt-clear"
                    disabled=move || sending.get()
                    on:click=click_fn(move |_| selected.set(Vec::new()))
                >
                    "選び直す"
                </button>
            </Show>
        </div>
        {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
    }
}

/// 候補のカードの、採用するかのチェック。
fn pick_check(id: String, selected: RwSignal<Vec<String>>) -> impl IntoView {
    let checked = {
        let id = id.clone();
        move || selected.with(|s| s.contains(&id))
    };
    view! {
        <label class="check work-pick" data-ui="adopt-pick">
            <input
                type="checkbox"
                prop:checked=checked
                on:change=change_fn(move |ev| {
                    let on = event_target_checked(&ev);
                    selected.update(|s| {
                        s.retain(|x| x != &id);
                        if on {
                            s.push(id.clone());
                        }
                    });
                })
            />
            "採用する"
        </label>
    }
}

/// 左右の列に移すボタン。移したカードは、サービスの出来事が届くと移り先の列に出る。
#[component]
fn MoveButtons(id: String, column: Column) -> impl IntoView {
    let sending = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let (left, right) = cards::adjacent_columns(column);
    let button = move |to: Column, label: String| {
        let id = TrackId(id.clone());
        view! {
            <button
                type="button"
                data-ui="work-move"
                data-ui-key=column_key(to)
                disabled=move || sending.get()
                aria-label=format!("{} に移す", column_label(to))
                on:click=click_fn(move |_| {
                    sending.set(true);
                    error.set(None);
                    let id = id.clone();
                    spawn_local(async move {
                        // 返事の前に列が変わると、このカードは作り直されて信号がなくなる。
                        if let Err(failed) = client::move_track(&id, to).await {
                            error.try_set(Some(failed.to_string()));
                        }
                        sending.try_set(false);
                    });
                })
            >
                {label}
            </button>
        }
    };
    view! {
        <span class="actions">
            {left.map(|to| button(to, format!("← {}", column_label(to))))}
            {right.map(|to| button(to, format!("{} →", column_label(to))))}
        </span>
        {move || error.get().map(|e| view! {
            <Notice kind=NoticeKind::Error>{format!("移せません：{e}")}</Notice>
        })}
    }
}

/// 区画の確定と見込み、重なる Track（#309）。見込みは点線の枠で、ロックに使わないと添える。
/// 重なる Track はカードには件数の札1つだけを出し、一覧は作業の詳細の欄（[`relations_panel`]）で出す。
fn lane_rows(lanes: cards::LaneEntry) -> impl IntoView {
    let cards::LaneEntry {
        fixed,
        planned,
        overlaps,
        parallel,
    } = lanes;
    let chips = (!fixed.is_empty() || !planned.is_empty()).then(|| {
        view! {
            <span class="lane-row" data-ui="lane-row">
                {fixed
                    .into_iter()
                    .map(|lane| view! {
                        <span class="lane lane-fixed" title="確定の区画。同じ区画の作業は同時に1つだけ走る">{lane}</span>
                    })
                    .collect_view()}
                {(!planned.is_empty()).then(|| view! {
                    <span class="lane-note" title="つないだ Issue の area: ラベルから読んだ区画。ロックには使わない">"見込み"</span>
                })}
                {planned
                    .into_iter()
                    .map(|lane| view! {
                        <span class="lane lane-planned" title="区画の見込み。ロックには使わない">{lane}</span>
                    })
                    .collect_view()}
            </span>
        }
    });
    let overlaps = (!overlaps.is_empty()).then(|| {
        let count = overlaps.len();
        view! {
            <span
                class="chip lane-overlap"
                data-ui="lane-overlap"
                title="区画が重なり、今ぶつかりうる Track（作業中と Preview）の数。一覧は作業の詳細の「重なりと順番」"
            >
                {format!("重なる {count}")}
            </span>
        }
    });
    view! {
        {chips}
        {overlaps}
        {parallel.then(|| view! {
            <span class="weak lane-parallel" data-ui="lane-parallel">"並列に走れる見込み"</span>
        })}
    }
}

/// カードの値のうち `pick` で取り出したものが変わったときだけ、`draw` で作り直す。ほかの値が変わっても、
/// 部品の中の焦点と入力の途中の値は残る。
fn part<T: Clone + PartialEq + Send + Sync + 'static>(
    card: Memo<BoardCard>,
    pick: fn(&BoardCard) -> T,
    draw: impl Fn(T) -> AnyView + Send + 'static,
) -> impl IntoView {
    let picked = memo(move |_| card.with(pick));
    move || draw(picked.get())
}

/// bot の様子の行。観測の時刻は `title` に置く。
fn agent_line(
    tone: &'static str,
    agent: String,
    observed_at: Option<deck_api::Timestamp>,
    steps: Option<String>,
) -> impl IntoView {
    let observed =
        observed_at.map(|at| format!("観測 {}", cards::clock(at, now(), utc_offset_secs())));
    view! {
        <span class=format!("work-status {tone}") title=observed.unwrap_or_default()>
            <i class="dot"></i>
            {agent}
            // エージェントが書いた手順の、済んだ数と今の行（#1226）。1行に収め、入らない分は省く。
            {steps.map(|line| {
                let title = line.clone();
                view! { <span class="work-steps" data-ui="work-steps" title=title>{line}</span> }
            })}
        </span>
    }
}

/// 看板のカード（deck-ui の `work_card`）。下地と枠はエージェントの状態の色にする。
/// 本体は Issue を開き、下の入口は Issue、PR、エージェントと会話のセッションの会話を開く。
///
/// 値が変わってもカードの要素は残る。押せるもののない面と詳細の札は丸ごと作り直し、リンク、ボタン、欄は
/// 自分の使う値が変わったときだけ作り直す（[`part`]）。
#[component]
fn TrackCardView(
    shared: Shared,
    project: String,
    card: Memo<BoardCard>,
    /// 候補の列の、採用するカードの選択。ほかの列では `None`。
    selected: Option<RwSignal<Vec<String>>>,
) -> impl IntoView {
    // ID と列は変わらない（列を移ったカードは、移り先の列で新しく作る）。
    let (id, column) = card.with_untracked(|c| (c.id.clone(), c.column));
    // 最後の動きからの経過。文言は画面全体の「今」（1分ごと）で作り直す。
    let minute = minute::current(shared.clock_skew);
    // 指で触る画面では指を乗せたときの重ねが出ないので、操作の欄は押すボタンで開く。
    let more_open = RwSignal::new(false);
    // マージキューの出し入れを断られたわけ。押したボタンが変わったり消えたりしても出す。
    let queue_error = RwSignal::new(None::<String>);
    // カードの面（140px）：上面の進捗バー、題2行、bot の様子、付け札（区画・優先度）。
    // 状態管理の札（design:done など）は面には出さず、進捗バーと色で示す。札や動きの様子など
    // ほかの行は「操作・詳細」の重ね（.work-details）へ移す。
    let face = move || {
        let BoardCard {
            title,
            priority,
            tags,
            issue,
            agent,
            tone,
            observed_at,
            waiting,
            sessions,
            order,
            running,
            ..
        } = card.get();
        // 経過は1分ごとの「今」で、この札の文だけを作り直す（#1769）。
        let running = running.map(|running| memo(move |_| running.line(minute.get())));
        // 止まっている・待っているわけがあれば、bot の様子の行に代えて出す（#2219）。全文は DOM に置いて CSS で
        // 1行に省くので、カードのリンクの読み上げの名前には全文が入る。
        let reason = cards::face_reason(order.as_ref());
        view! {
            <span class="work-progress" aria-hidden="true">
                <span
                    class="work-progress-fill"
                    style=format!("width: {}%", column_progress(column))
                ></span>
            </span>
            {waiting.then(|| view! { <span class="work-wait-badge">"判断待ち"</span> })}
            <span class="work-title-row">
                {issue.as_ref().map(|issue| view! {
                    <span class=format!("issue {}", column_class(column))>{format!("#{}", issue.number)}</span>
                })}
                <span class="work-title">{title}</span>
            </span>
            {match reason {
                Some((label, tone)) => {
                    let title = label.clone();
                    view! {
                        <span class=format!("work-status {tone}") title=title data-ui="work-reason">
                            <i class="dot"></i>
                            {label}
                        </span>
                    }
                    .into_any()
                }
                None => agent_line(tone, agent, observed_at, sessions.steps).into_any(),
            }}
            <span class="work-meta">
                {running.map(|line| view! {
                    <span
                        class=move || line.with(|l| if l.1 { "chip chip-warn" } else { "chip" })
                        data-ui="work-running"
                    >
                        {move || line.with(|l| l.0.clone())}
                    </span>
                })}
                {cards::face_tag(&tags).map(|tag| view! { <span class=cards::tag_class(tag)>{tag.to_owned()}</span> })}
                {priority_chip(priority)}
            </span>
        }
    };
    // 面から外した行。カードを開いたときに「操作・詳細」の重ねで出す。
    let details = move || {
        let BoardCard {
            id,
            tags,
            kind: track_kind,
            issue,
            pr,
            pulse,
            waiting,
            sessions,
            queue,
            order,
            lanes,
            proposed_by,
            idea,
            agent,
            tone,
            observed_at,
            ..
        } = card.get();
        // 面の行が札の文に代わったカードは、bot の様子をここに出す（#2219）。
        let agent = cards::face_reason(order.as_ref())
            .map(|_| agent_line(tone, agent, observed_at, sessions.steps.clone()));
        let ci = pr.as_ref().and_then(|pr| pr.ci.clone());
        let kind = match &pr {
            Some(pr) => (pr_kind(&pr.label), "chip chip-violet"),
            None if issue.is_some() => ("Issue".to_owned(), "chip chip-info"),
            None => ("Track".to_owned(), "chip"),
        };
        let pulse = pulse.map(|pulse| memo(move |_| pulse.line(column, waiting, minute.get())));
        // 再起動のあと Deck がこの作業をどう扱ったか（#491）。1日以内で、そのあと作業のセッションが
        // 話すまで出す。日付の添え方が変わるので、文言は画面全体の「今」（1分ごと）で作り直す。
        let restart = sessions.restart.map(|handling| {
            memo(move |_| agent_list::restart_label(&handling, minute.get(), utc_offset_secs()))
        });
        view! {
            <div class="work-details">
                <span class="work-chips">
                    <span class=kind.1>{kind.0}</span>
                    // エージェントの提案（#289）。利用者と bot の Track と見分けられるように、種類の札の隣に出す。
                    {proposed_by.map(|name| {
                        let title = format!("{name} が立てた提案");
                        view! { <span class="chip" data-ui="proposed-by" data-detail="more" title=title>{name}</span> }
                    })}
                    // Idea の精査（AI の意見）と、利用者が置いた保留（#163）。
                    {idea.map(|idea| view! {
                        {idea.chips().into_iter().map(|(ui, class, label)| view! {
                            <span class=class data-ui=ui title="AI の精査の目安。確度は自己申告で、本文は Issue のコメントにある">{label}</span>
                        }).collect_view()}
                        {idea.held_until.map(|until| {
                            let day = time::local_date(until);
                            let this_year = time::local_date(now()).year;
                            let label = if day.year == this_year {
                                format!("保留・{}/{} に戻る", day.month, day.day)
                            } else {
                                format!("保留・{}/{}/{} に戻る", day.year, day.month, day.day)
                            };
                            view! { <span class="chip" data-ui="idea-held" title="利用者が置いた保留。その日になるか、Deck の名義で Issue にふつうのコメントを書くと戻る">{label}</span> }
                        })}
                    })}
                    // 仕事の種類（#247）。選び直すのは作業の詳細の欄だけで、カードでは変えない。
                    <span
                        class="chip"
                        data-ui="track-kind"
                        title="この Track の仕事の種類。作業の詳細の欄で選ぶ"
                    >
                        {cards::track_kind_label(track_kind)}
                    </span>
                    // 計測の契約が付いているか（#205）。中身は作業の詳細の欄で見る。
                    <MeasurementChip target=MeasurementTarget::Track(TrackId(id.clone())) />
                    {ci.map(|(label, tone)| view! { <span class=format!("chip chip-tone {tone}")>{label}</span> })}
                    {queue.map(|label| view! { <span class="chip chip-tone ses-done" data-ui="queue-badge">{label}</span> })}
                </span>
                // 付け札は補足の項目。詰める密度（#238）では畳む。
                {tag_row(tags).map(|row| view! { <div class="work-tags" data-detail="more">{row}</div> })}
                {agent}
                {pulse.map(|line| view! {
                    <span
                        class=move || line.with(|l| format!("work-pulse {}", pulse_class(l)))
                        title=move || line.with(|l| l.note)
                        data-ui="work-pulse"
                    >
                        {move || line.with(|l| l.text.clone())}
                    </span>
                })}
                {restart.map(|text| view! { <span class="weak work-restart" data-ui="work-restart">{move || text.get()}</span> })}
                {lanes.map(lane_rows)}
                {order_rows(order)}
            </div>
        }
    };
    // Issue を開く先は面と下の入口で使う。
    let body = part(
        card,
        |c| c.issue.as_ref().map(|i| (i.href.clone(), i.external)),
        move |issue: IssueLink| match issue {
            Some((href, external)) => entry_link(href, external, "work-body", face.into_any()),
            None => view! { <div class="work-body">{face}</div> }.into_any(),
        },
    );
    // 開く入口。行き先と PR の札が変わったときだけ作り直す。
    let entries = part(
        card,
        |c| {
            let sessions = &c.sessions;
            (
                c.issue.as_ref().map(|i| (i.href.clone(), i.external)),
                c.pr.as_ref().map(|pr| (pr.url.clone(), pr.label.clone())),
                [
                    sessions.work.clone(),
                    sessions.chat.clone(),
                    sessions.app.clone(),
                    sessions.terminal.clone(),
                ],
            )
        },
        {
            let project = project.clone();
            let id = id.clone();
            move |targets: EntryTargets| entry_row(&project, &id, column, targets)
        },
    );
    view! {
        <li>
            <div
                class=move || {
                    card.with(|c| {
                        format!(
                            "plate work-card {} {}{}{}",
                            c.tone,
                            column_stage_class(column),
                            if c.idea.as_ref().is_some_and(|i| i.held_until.is_some()) {
                                " held"
                            } else {
                                ""
                            },
                            if more_open.get() { " open" } else { "" },
                        )
                    })
                }
                data-ui="work-card"
                data-ui-key=id.clone()
            >
                {selected.map(|selected| pick_check(id.clone(), selected))}
                {body}
                // 指で触る画面では、開く入口と操作は押すボタンで開く（カードの大きさは変えない）。
                // 指を乗せられる画面では、指を乗せたときだけ重ねて出すのでこのボタンは出さない。
                <button
                    type="button"
                    class="button work-more-toggle"
                    aria-expanded=move || more_open.get().to_string()
                    on:click=click_fn(move |_| more_open.update(|open| *open = !*open))
                >
                    {move || if more_open.get() { "操作を閉じる" } else { "操作・詳細" }}
                </button>
                // 開く入口と操作。指を乗せられる画面では指を乗せたときだけ、指で触る画面では
                // 「操作・詳細」のボタンで開いたときだけ、カードの下に重ねて出す（カードの大きさは変えない）。
                <div class="work-more">
                    {details}
                    {entries}
                    {part(card, |c| c.queue_move.clone(), {
                        let project = project.clone();
                        move |act: Option<cards::QueueMove>| act
                            .map(|act| view! { <QueueMoveButton project=ProjectId(project.clone()) act=act error=queue_error /> })
                            .into_any()
                    })}
                    {move || queue_error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
                    <div class="work-tools">
                        // bot が残した写真（#1225）は、見て決める列の、動かすアプリのあるカードだけに出す。
                        {(column == Column::Preview).then(|| part(card, |c| c.sessions.app.is_some(), {
                            let id = id.clone();
                            move |app: bool| app.then(|| view! { <TrackPhotosPanel track=id.clone() /> }).into_any()
                        }))}
                        {cards::shows_places(column).then(|| view! { <TrackPlacesPanel track=id.clone() /> })}
                        {part(
                            card,
                            |c| (c.lanes.as_ref().map(|l| l.overlaps.clone()).unwrap_or_default(), c.order.clone()),
                            {
                                let id = id.clone();
                                move |(overlaps, order): (Vec<cards::LaneOverlap>, Option<cards::OrderEntry>)| relations_panel(&id, overlaps, order).into_any()
                            },
                        )}
                        {part(card, |c| c.order_setting.clone(), {
                            let (project, id) = (project.clone(), id.clone());
                            move |setting: cards::OrderSetting| view! { <OrderPanel shared=shared project=project.clone() track=id.clone() setting=setting /> }.into_any()
                        })}
                        {part(card, |c| (c.model.clone(), c.work_kind), {
                            let (project, id) = (project.clone(), id.clone());
                            move |(model, kind): (Option<String>, Option<&'static str>)| view! { <TrackModelPanel track=id.clone() model=model project=project.clone() kind=kind /> }.into_any()
                        })}
                        {part(card, |c| (c.kind, c.track_tags.clone()), {
                            let id = id.clone();
                            move |(kind, tags): (Option<&'static str>, Vec<Tag>)| view! { <TrackKindPanel track=id.clone() kind=kind tags=tags /> }.into_any()
                        })}
                        <TrackCostPanel track=id.clone() />
                        <TrackProvenancePanel track=id.clone() />
                        <TrackTimeUsePanel track=id.clone() />
                        <MeasurementPanel target=MeasurementTarget::Track(TrackId(id.clone())) />
                        {(column == Column::Idea).then(|| view! { <IdeaConsultButton shared=shared track=id.clone() /> })}
                        // 保留と見送りはつないだ Issue に書くので、Issue のない Track には出さない。
                        {(column == Column::Idea).then(|| part(
                            card,
                            |c| (c.issue.is_some(), c.idea.as_ref().and_then(|i| i.held_until)),
                            {
                                let id = id.clone();
                                move |(has_issue, held_until): (bool, Option<deck_api::Timestamp>)| has_issue
                                    .then(|| view! { <IdeaTriagePanel track=id.clone() held_until=held_until /> })
                                    .into_any()
                            },
                        ))}
                        <MoveButtons id=id.clone() column=column />
                    </div>
                </div>
            </div>
        </li>
    }
}

/// Issue を開く先と、画面の外（新しいタブ）で開くか。
type IssueLink = Option<(String, bool)>;
/// 下の入口の行き先：Issue、PR（URL と札の文言）、Agent の会話・チャット・アプリ・ターミナル。
type EntryTargets = (IssueLink, Option<(String, String)>, [Option<String>; 4]);

/// カードの下の入口の並び。
fn entry_row(
    project: &str,
    track: &str,
    column: Column,
    (issue, pr, hrefs): EntryTargets,
) -> AnyView {
    let issue_entry = match issue {
        Some((href, external)) => entry_link(
            href,
            external,
            "entry-link",
            entry_icon(Entry::Requirements, true, "Issue を開く").into_any(),
        ),
        None => entry_icon(Entry::Requirements, false, "Issue 未紐づけ").into_any(),
    };
    let (pr_entry, pr_label) = match pr {
        Some((url, label)) => (
            entry_link(
                url,
                true,
                "entry-link",
                entry_icon(Entry::Pr, true, "PR を開く").into_any(),
            ),
            Some(label),
        ),
        None => (entry_icon(Entry::Pr, false, "PR 未紐づけ").into_any(), None),
    };
    let session_entry = |kind, href: Option<String>, open, none| match href {
        Some(href) => entry_link(
            href,
            false,
            "entry-link",
            entry_icon(kind, true, open).into_any(),
        ),
        None => entry_icon(kind, false, none).into_any(),
    };
    let [work, chat, app, terminal] = hrefs;
    // 始める前の列では、動かすアプリがまだない。
    let app_href = app.filter(|_| cards::shows_places(column));
    let terminal_href = terminal.filter(|_| cards::shows_places(column));
    let agent_entry = session_entry(
        Entry::Agent,
        work,
        "Agent の会話を開く",
        "Agent のセッションなし",
    );
    let chat_entry = session_entry(
        Entry::Chat,
        chat,
        "チャットの会話を開く",
        "チャットのセッションなし",
    );
    view! {
                    <span class="entries">
                        {issue_entry}
                        {pr_entry}
                        {agent_entry}
                        {chat_entry}
                        {app_href.map(|href| view! {
                            <a
                                class="entry-link entry-docs"
                                href=href
                                title="作っているアプリを見る"
                                aria-label="作っているアプリを見る"
                                data-ui="work-app"
                            >
                                "アプリ"
                            </a>
                        })}
                        {terminal_href.map(|href| view! {
                            <a
                                class="entry-link entry-docs"
                                href=href
                                title="作業のフォルダのターミナルを開く"
                                aria-label="作業のフォルダのターミナルを開く"
                                data-ui="work-terminal"
                            >
                                "ターミナル"
                            </a>
                        })}
                        <a
                            class="entry-link entry-docs"
                            href=route::docs_href(&ProjectId(project.to_owned()), Some(&TrackId(track.to_owned())))
                            title="この Track の書類を開く・作る"
                            aria-label="この Track の書類を開く・作る"
                            data-ui="work-docs"
                        >
                            "書類"
                        </a>
                        {pr_label.map(|label| view! { <span class="pr-label">{label}</span> })}
                    </span>
    }
    .into_any()
}

/// 作業の詳細の「重なりと順番」。カードでは件数と1行に省いた、区画が重なる Track の一覧と、前後の
/// Track と待ちの全文を出す。どちらもなければ出さない。
fn relations_panel(
    track: &str,
    overlaps: Vec<cards::LaneOverlap>,
    order: Option<cards::OrderEntry>,
) -> Option<impl IntoView + use<>> {
    let badge = order
        .as_ref()
        .and_then(|o| o.badge.as_ref().map(|(label, _)| label.clone()));
    let lines = order.as_ref().map(order_texts).unwrap_or_default();
    if overlaps.is_empty() && badge.is_none() && lines.is_empty() {
        return None;
    }
    let summary = if overlaps.is_empty() {
        "順番の全文".to_owned()
    } else {
        format!("重なりと順番（重なる {}）", overlaps.len())
    };
    Some(view! {
        <details class="fold" data-ui="track-relations" data-ui-key=track.to_owned()>
            <summary>{summary}</summary>
            {(!overlaps.is_empty()).then(|| view! {
                <p class="hint">"区画が重なり、今ぶつかりうる Track（作業中と Preview）。同じ区画の作業は同時に1つだけ走る"</p>
                <ul class="relation-list" data-ui="lane-overlap-list">
                    {overlaps
                        .into_iter()
                        .map(|o| view! { <li>{format!("{}（{}）", o.title, o.lanes.join("・"))}</li> })
                        .collect_view()}
                </ul>
            })}
            {badge.map(|label| view! { <p class="weak relation-text">{label}</p> })}
            {lines
                .into_iter()
                .map(|text| view! { <p class="weak relation-text">{text}</p> })
                .collect_view()}
        </details>
    })
}

/// 作業の詳細の「種類」（#247）。5つの仕事の種類から選ぶか、種類なしにする。選ぶと Track の更新で
/// `kind:` タグを1つだけ入れ替える。看板のカードには札だけを出し、ここでしか変えない。
#[component]
fn TrackKindPanel(track: String, kind: Option<&'static str>, tags: Vec<Tag>) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));
    let tags = StoredValue::new(tags);
    let choose = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        let chosen = cards::TRACK_KINDS
            .iter()
            .map(|(known, _)| *known)
            .find(|known| *known == value);
        if chosen == kind {
            return;
        }
        let next = tags.with_value(|tags| cards::with_track_kind(tags, chosen));
        let track = track.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            // 保存できると値が変わってこの欄は作り直され、欄の信号はなくなる。
            if let Err(failed) = client::set_track_tags(&track, next).await {
                error.try_set(Some(format!("保存できません：{failed}")));
            }
            busy.try_set(false);
        });
    };
    view! {
        <details class="fold" data-ui="track-kind-panel" data-ui-key=key>
            <summary>{cards::track_kind_label(kind)}</summary>
            <p class="hint">"この Track の仕事の種類。bot の実績を種類ごとに数えるのに使う"</p>
            <select
                aria-label="この Track の仕事の種類"
                data-ui="track-kind-select"
                disabled=move || busy.get()
                on:change=change_fn(choose)
            >
                <option value="" selected=kind.is_none()>"種類なし"</option>
                {cards::TRACK_KINDS
                    .iter()
                    .map(|(value, name)| {
                        let on = kind == Some(*value);
                        view! { <option value=*value selected=on>{*name}</option> }
                    })
                    .collect_view()}
            </select>
            {move || error.get().map(|e| view! {
                <Notice kind=NoticeKind::Error>{e}</Notice>
            })}
        </details>
    }
}

/// 企画の Track の場所（#488）。どれかのカードで「場所」の欄を開いたときに企画をまとめて1回で読み、
/// ほかのカードでも使う。サービスは git を動かして調べるので、看板を開いただけでは読まない。
#[derive(Clone, Copy)]
struct PlacesIndex {
    project: StoredValue<ProjectId>,
    /// 最後に読めた一覧。読み直している間も、前のものを出しておく。
    items: RwSignal<Option<Vec<deck_api::TrackPlaces>>>,
    error: RwSignal<Option<String>>,
    reading: RwSignal<bool>,
    /// 最後に読み始めた時刻（この端末の時計）。
    tried_at: StoredValue<Option<i64>>,
    /// 欄を開いているカードの Track。列の幅が変わるとカードは作り直されるので、開いたままにする。
    opened: StoredValue<Vec<String>>,
}

impl PlacesIndex {
    fn provide(project: ProjectId) {
        provide_context(PlacesIndex {
            project: StoredValue::new(project),
            items: RwSignal::new(None),
            error: RwSignal::new(None),
            reading: RwSignal::new(false),
            tried_at: StoredValue::new(None),
            opened: StoredValue::new(Vec::new()),
        });
    }
}

/// 作業の詳細の「場所」（#488）。中身は初めて開いたときに読む（[`places_body`]）。
#[component]
fn TrackPlacesPanel(track: String) -> impl IntoView {
    let index = use_context::<PlacesIndex>();
    let key = track.clone();
    let opened = index.is_some_and(|index| index.opened.with_value(|ids| ids.contains(&track)));
    let shown = RwSignal::new(opened);
    // カードの作り直しで開いた状態に戻しただけか。利用者が開いたのでなければ、読み直さない。
    let restored = StoredValue::new(opened);
    let track = StoredValue::new(track);
    let toggle = move |ev: leptos::ev::Event| {
        let open = event_target::<leptos::web_sys::HtmlElement>(&ev).has_attribute("open");
        // `open` を付けて作った欄でも `toggle` が届く。変わっていなければ何もしない。
        if shown.get_untracked() == open {
            return;
        }
        if let Some(index) = index {
            let id = track.get_value();
            index.opened.update_value(|ids| {
                ids.retain(|other| *other != id);
                if open {
                    ids.push(id);
                }
            });
        }
        restored.set_value(false);
        shown.set(open);
    };
    view! {
        <details class="fold" data-ui="track-places" data-ui-key=key open=opened on:toggle=toggle>
            <summary>"場所（worktree・ブランチ・PR）"</summary>
            {move || index.filter(|_| shown.get()).map(|index| {
                Part::new("場所")
                    .show(move || places_body(index, track.get_value(), restored.get_value()))
            })}
        </details>
    }
}

split_fn! {
    /// 「場所」の中身。看板を開くのに要らないので、WASM を分けるビルドでは別の WASM に置く（#520）。
    /// 一覧を読む所と行を作る所は、ここからだけ呼ぶ（ほかから呼ぶと、看板の WASM に戻る）。
    fn places_body(index: PlacesIndex, track: String, restored: bool) -> AnyView {
        view! { <PlacesBody index=index track=track restored=restored /> }.into_any()
    }
}

/// 企画の場所を読む。読んでいる最中と、読んだばかりのとき（[`cards::places_due`]）は何もしない。
fn read_places(index: PlacesIndex, track: &str) {
    let found = index.error.with_untracked(Option::is_none)
        && index.items.with_untracked(|items| {
            items
                .as_ref()
                .is_some_and(|items| items.iter().any(|places| places.track.0 == track))
        });
    let at = now().unix_secs();
    if index.reading.get_untracked() || !cards::places_due(at, index.tried_at.get_value(), found) {
        return;
    }
    index.tried_at.set_value(Some(at));
    index.reading.set(true);
    index.error.set(None);
    let project = index.project.get_value();
    spawn_local(async move {
        match client::fetch_track_places(&project).await {
            Ok(list) => {
                index.items.try_set(Some(list.items));
            }
            Err(failed) => {
                index
                    .error
                    .try_set(Some(format!("場所を取得できません：{failed}")));
            }
        }
        index.reading.try_set(false);
    });
}

/// worktree はブラウザから開けないので、パスと `cd` の行を写せるようにし、ブランチと PR は GitHub への
/// リンクにする。開けないものは押せない文字にして、理由を添える。
#[component]
fn PlacesBody(index: PlacesIndex, track: String, restored: bool) -> impl IntoView {
    if !restored || index.tried_at.get_value().is_none() {
        read_places(index, &track);
    }
    let copied = RwSignal::new(None::<&'static str>);
    // ほかの Track の場所だけが変わったときは作り直さない。
    let rows = memo(move |_| {
        index
            .items
            .with(|items| cards::track_place_rows(items.as_deref()?, &track))
    });
    view! {
        {move || match rows.get() {
            Some(rows) => place_rows(rows, copied),
            None if index.reading.get() => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
            None if index.error.with(Option::is_some) => ().into_any(),
            None => view! {
                <p class="weak">"worktree もブランチも PR も、まだ見つかりません"</p>
            }
            .into_any(),
        }}
        {move || index.error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
        <p class="hint" role="status">{move || copied.get()}</p>
    }
}

/// 「場所」の行。worktree・ブランチ・PR の順に並べる。
fn place_rows(rows: cards::PlaceRows, copied: RwSignal<Option<&'static str>>) -> AnyView {
    let copy_button = move |label: &'static str, done: &'static str, text: String| {
        let name = format!("{label}：{text}");
        view! {
            <button
                type="button"
                aria-label=name
                on:click=click_fn(move |ev| copy_place(event_target(&ev), text.clone(), done, copied))
            >
                {label}
            </button>
        }
    };
    let worktrees = rows.worktrees.into_iter().map(|row| {
        let path = row.path.clone();
        view! {
            <li data-ui="track-worktree">
                <span class="weak">{format!("worktree（{}）", row.host)}</span>
                <code>{row.path}</code>
                {row.notes.into_iter().map(|note| view! { <span class="weak">{note}</span> }).collect_view()}
                {row.cd.map(|cd| view! {
                    <span class="actions">
                        {copy_button("パスをコピー", "パスをコピーした", path)}
                        {copy_button("cd の行をコピー", "cd の行をコピーした", cd)}
                    </span>
                })}
            </li>
        }
        .into_any()
    });
    let links = rows.links.into_iter().map(|link| {
        view! {
            <li data-ui="track-place-link">
                {match link.href {
                    Some(href) => entry_link(href, true, "place-link", link.label.into_any()),
                    None => view! { <span>{link.label}</span> }.into_any(),
                }}
                {link.note.map(|note| view! { <span class="weak">{note}</span> })}
            </li>
        }
        .into_any()
    });
    let rows: Vec<AnyView> = worktrees.chain(links).collect();
    view! { <ul class="place-list">{rows}</ul> }.into_any()
}

/// 場所の文を写す。http で開いた画面では、写すときに焦点が隠した入力欄へ移って消える（[`copy_text`]）。
/// 詳細の重ねは、マウスも焦点もカードの外にあると隠れるので、その間は開いたことにして、ボタンに焦点を戻す。
fn copy_place(
    button: web_sys::HtmlElement,
    text: String,
    done: &'static str,
    copied: RwSignal<Option<&'static str>>,
) {
    let card = button
        .closest(".work-card")
        .ok()
        .flatten()
        .map(|card| card.class_list())
        .filter(|classes| !classes.contains("open"));
    copied.set(None);
    spawn_local(async move {
        if let Some(classes) = &card {
            let _ = classes.add_1("open");
        }
        let ok = copy_text(&text).await;
        let _ = button.focus();
        if let Some(classes) = &card {
            let _ = classes.remove_1("open");
        }
        copied.try_set(Some(if ok { done } else { "コピーできません" }));
    });
}

/// 企画の Track ごとの直近7日の時間の使い方（#254）。看板を開いたときに1回だけ読み、作業の詳細に配る。
/// 読めなかったときは `None` のままにして、欄を出さない（詳細のほかの部分は止めない）。
#[derive(Clone, Copy)]
struct TimeUseIndex {
    rows: RwSignal<Option<Vec<deck_api::WeeklyTimeUse>>>,
}

impl TimeUseIndex {
    fn provide(project: ProjectId) {
        let index = TimeUseIndex {
            rows: RwSignal::new(None),
        };
        spawn_local(async move {
            if let Ok(report) = client::fetch_time_use(&project).await {
                index.rows.try_set(Some(report.rows));
            }
        });
        provide_context(index);
    }
}

/// 作業の詳細の「時間の使い方（直近7日）」（#254）。その Track の行がないか、全部 0 なら欄ごと出さない。
#[component]
fn TrackTimeUsePanel(track: String) -> impl IntoView {
    let index = use_context::<TimeUseIndex>();
    let key = track.clone();
    let line = memo(move |_| {
        index?.rows.with(|rows| {
            cards::track_time_use(rows.as_deref()?, &track).and_then(cards::track_time_use_line)
        })
    });
    move || {
        line.get().map(|line| {
            view! {
                <details class="fold" data-ui="track-time-use" data-ui-key=key.clone()>
                    <summary>"時間の使い方（直近7日）"</summary>
                    <p class="weak">{line}</p>
                    <p class="hint">"判断の流れや確認の待ちを見直すための数字で、人の評価には使わない"</p>
                </details>
            }
        })
    }
}

/// 作業の詳細の「出どころ」（#319）。開いたときに Track の出所を読み、作った人と採用の記録を出す。
/// 看板の全部のカードで読むと重いので、カードの面には出さない。
#[component]
fn TrackProvenancePanel(track: String) -> impl IntoView {
    let lines = RwSignal::new(None::<Vec<String>>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));
    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        // 開くたびに読み直す。読めるまでは、前のものを出しておく。
        if !details.has_attribute("open") {
            return;
        }
        spawn_local(async move {
            let text = match client::fetch_track_provenance(&track.get_value()).await {
                Ok(provenance) => {
                    cards::track_provenance_lines(&provenance, now(), utc_offset_secs())
                }
                Err(failed) => vec![format!("出どころを取得できません：{failed}")],
            };
            lines.try_set(Some(text));
        });
    };
    view! {
        <details class="fold" data-ui="track-provenance" data-ui-key=key on:toggle=open>
            <summary>"出どころ"</summary>
            {move || match lines.get() {
                None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                Some(lines) => lines
                    .into_iter()
                    .map(|line| view! { <p class="weak">{line}</p> })
                    .collect_view()
                    .into_any(),
            }}
            <p class="hint">"Track を作った人と、Idea から上げた（採用した）記録"</p>
        </details>
    }
}

/// 作業の詳細の「費用（直近7日）」（#229 の③）。開いたときに費用の台帳を読み、この Track の行を出す。
/// 看板のカードには出さない。
#[component]
fn TrackCostPanel(track: String) -> impl IntoView {
    let line = RwSignal::new(None::<String>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));
    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        // 開くたびに読み直す。読めるまでは、前のものを出しておく。
        if !details.has_attribute("open") {
            return;
        }
        spawn_local(async move {
            let text = match client::fetch_cost_ledger().await {
                Ok(ledger) => crate::cost_ledger::track_cost_line(
                    &ledger,
                    &track.get_value(),
                    utc_offset_secs(),
                ),
                Err(failed) => format!("費用の台帳を取得できません：{failed}"),
            };
            line.try_set(Some(text));
        });
    };
    view! {
        <details class="fold" data-ui="track-cost" data-ui-key=key on:toggle=open>
            <summary>"費用（直近7日）"</summary>
            <p class="weak">{move || line.get().unwrap_or_else(|| "読み込み中…".to_owned())}</p>
            <p class="hint">"Claude Code がターンごとに出す API の単価での目安。サブスクリプションの請求とは一致しない"</p>
        </details>
    }
}
