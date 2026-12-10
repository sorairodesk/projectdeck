//! 「Orca」のタブ。Needs you と、bot ごとのチャット・エージェントの一覧。読み取りだけ。

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{OrcaAgent, OrcaQuestion, Timestamp};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::base::ClientError;
use crate::cards;
use crate::client;
use crate::orca::{self, OrcaGroup};
use crate::route;
use crate::sync::Shared;
use crate::view::load::{Loaded, load};
use crate::view::parts::{
    Chip, ColumnHeading, Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle,
};
use crate::view::time::{local_time, now};

/// 時刻を進め、取り直すかを見る間隔。
const TICK_SECS: u32 = 5;
const LIST_SECS: u32 = 20;

/// 時間をおいて取り直す値。
pub(super) struct Polled<T: Send + Sync + 'static> {
    pub loaded: Loaded<T>,
    /// 増やすと取り直す。
    pub again: RwSignal<u32>,
    /// 画面の今の時刻。値が古くなったことを出すのに使う。
    pub clock: RwSignal<Timestamp>,
}

impl<T: Send + Sync + 'static> Clone for Polled<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Send + Sync + 'static> Copy for Polled<T> {}

/// `every` 秒ごとに取り直す。前の取得が終わるまでは次を始めない。
/// 通信量を抑えるモードでは、開いたときと `again` を増やしたときだけ取る。
pub(super) fn poll<T, Fut>(
    every: u32,
    saver: Memo<bool>,
    fetch: impl Fn() -> Fut + 'static,
) -> Polled<T>
where
    T: Send + Sync + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    let again = RwSignal::new(0_u32);
    let clock = RwSignal::new(now());
    let busy = Rc::new(Cell::new(false));
    let loaded = load({
        let busy = Rc::clone(&busy);
        move || {
            again.track();
            let future = fetch();
            let busy = Rc::clone(&busy);
            busy.set(true);
            async move {
                let result = future.await;
                busy.set(false);
                result
            }
        }
    });
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = Arc::clone(&alive);
        move || alive.store(false, Ordering::Relaxed)
    });
    spawn_local(async move {
        let mut waited = 0;
        loop {
            client::sleep(TICK_SECS as i32 * 1000).await;
            if !alive.load(Ordering::Relaxed) {
                break;
            }
            clock.set(now());
            if busy.get() {
                waited = 0;
                continue;
            }
            waited += TICK_SECS;
            if waited >= every && !saver.get_untracked() {
                waited = 0;
                again.update(|n| *n += 1);
            }
        }
    });
    Polled {
        loaded,
        again,
        clock,
    }
}

/// 取得した時刻の行。
pub(super) fn fetched_line(fetched_at: Timestamp, now: Timestamp, stale: bool) -> String {
    let unconfirmed = if stale {
        "・今の状態は未確認です"
    } else {
        ""
    };
    format!(
        "取得：{}（{}）{unconfirmed}",
        local_time(fetched_at),
        cards::ago(fetched_at, now)
    )
}

#[component]
pub fn OrcaPage(shared: Shared) -> impl IntoView {
    let saver = Memo::new(move |_| shared.mode.get().mode.is_saver());
    let overview = poll(LIST_SECS, saver, client::fetch_orca_overview);
    let detail = Memo::new(move |_| shared.mode.get().mode.detail());
    let questions = poll(LIST_SECS, saver, move || {
        client::fetch_orca_questions(detail.get())
    });
    let refresh = move |_| {
        overview.again.update(|n| *n += 1);
        questions.again.update(|n| *n += 1);
    };

    view! {
        <PageHead>
            <PageTitle>"Orca"</PageTitle>
            <button type="button" on:click=refresh>"更新"</button>
        </PageHead>
        <p class="weak">"読み取り専用です。送信と回答は Orca の画面で行います。"</p>
        <Questions questions=questions />
        <Agents overview=overview />
    }
}

#[component]
fn Questions(questions: Polled<deck_api::OrcaQuestionList>) -> impl IntoView {
    let Polled { loaded, clock, .. } = questions;
    // 中身が変わったときだけ描き直す（文字の選択を保つ）。
    let list = Memo::new(move |_| {
        loaded
            .data
            .with(|d| d.as_ref().map(|d| d.questions.clone()))
    });
    let fetched = Memo::new(move |_| loaded.data.with(|d| d.as_ref().map(|d| d.fetched_at)));
    let stale = Memo::new(move |_| {
        loaded.error.with(Option::is_some)
            || fetched
                .get()
                .is_some_and(|at| orca::is_stale(at, clock.get()))
    });

    view! {
        <section class="cards">
            // 一度も読めていないあいだは件数を出さない（0件と読み違えないように）。
            {move || match list.with(|l| l.as_ref().map(Vec::len)) {
                Some(count) => view! {
                    <ColumnHeading name="Needs you" class="ses-waiting" count=count />
                }.into_any(),
                None => view! { <SectionTitle>"Needs you"</SectionTitle> }.into_any(),
            }}
            {move || loaded.error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("Needs you を読めません：{error}")}</Notice>
            })}
            {move || fetched.get().map(|at| view! {
                <p class="weak">{fetched_line(at, clock.get(), stale.get())}</p>
            })}
            {move || match list.get() {
                None => loaded.error.with(Option::is_none)
                    .then(|| view! { <Loading /> })
                    .into_any(),
                Some(list) if list.is_empty() => view! { <p class="weak">"Needs you はありません"</p> }.into_any(),
                Some(list) => list
                    .into_iter()
                    .map(|question| view! { <QuestionCard question=question clock=clock /> })
                    .collect_view()
                    .into_any(),
            }}
        </section>
    }
}

#[component]
fn QuestionCard(question: OrcaQuestion, clock: RwSignal<Timestamp>) -> impl IntoView {
    let origin = format!("{}・Item {}", question.bot, question.item_number);
    let updated = question
        .updated_at
        .map(|at| move || cards::ago(at, clock.get()));
    let decisions = question
        .decisions
        .into_iter()
        .map(|decision| {
            let replies = decision
                .replies
                .into_iter()
                .map(|reply| {
                    view! {
                        <div class="option" class:on=reply.recommended>
                            <span class="option-box" aria-hidden="true"></span>
                            <span>{reply.label}</span>
                            {reply.recommended.then(|| view! { <Chip>"推奨"</Chip> })}
                        </div>
                    }
                })
                .collect_view();
            view! {
                <p class="md-text">{decision.question}</p>
                {replies}
            }
        })
        .collect_view();
    view! {
        <article class="card attention-card">
            <div class="attention-kind">
                <span class="kind-name">{origin}</span>
                {updated.map(|updated| view! { <span class="weak">{updated}</span> })}
            </div>
            <p class="attention-ask">{question.title}</p>
            {question.context.map(|context| view! { <p class="md-text">{context}</p> })}
            {decisions}
            {question.chat.map(|chat| view! {
                <div class="actions">
                    <a class="button" href=route::orca_chat_href(&chat)>"チャットを読む"</a>
                </div>
            })}
        </article>
    }
}

#[component]
fn Agents(overview: Polled<deck_api::OrcaOverview>) -> impl IntoView {
    let Polled { loaded, clock, .. } = overview;
    let groups = Memo::new(move |_| loaded.data.with(|d| d.as_ref().map(orca::groups)));
    let fetched = Memo::new(move |_| loaded.data.with(|d| d.as_ref().map(|d| d.fetched_at)));
    let stale = Memo::new(move |_| {
        loaded.error.with(Option::is_some)
            || fetched
                .get()
                .is_some_and(|at| orca::is_stale(at, clock.get()))
    });
    // 閉じたチャットを開いているまとまり（bot の名前。`None` は「ほかのエージェント」）。
    let shown = RwSignal::new(Vec::<Option<String>>::new());

    view! {
        <section class="cards">
            <SectionTitle>"bot とエージェント"</SectionTitle>
            {move || loaded.error.get().map(|error| view! {
                <Notice kind=NoticeKind::Error>{format!("Orca を読めません：{error}")}</Notice>
            })}
            {move || fetched.get().map(|at| view! {
                <p class="weak">{fetched_line(at, clock.get(), stale.get())}</p>
            })}
            {move || match groups.get() {
                None => loaded.error.with(Option::is_none)
                    .then(|| view! { <Loading /> })
                    .into_any(),
                Some(groups) if groups.is_empty() => {
                    view! { <p class="weak">"表示できるエージェントはありません"</p> }.into_any()
                }
                Some(groups) => {
                    let stale = stale.get();
                    groups
                        .into_iter()
                        .map(|group| view! { <Group group=group stale=stale clock=clock shown=shown /> })
                        .collect_view()
                        .into_any()
                }
            }}
        </section>
    }
}

#[component]
fn Group(
    group: OrcaGroup,
    stale: bool,
    clock: RwSignal<Timestamp>,
    shown: RwSignal<Vec<Option<String>>>,
) -> impl IntoView {
    let key = group.bot.as_ref().map(|bot| bot.name.clone());
    let name = key
        .clone()
        .unwrap_or_else(|| "ほかのエージェント".to_owned());
    let count = group.chats.len() + group.others.len();
    let specialty = group.bot.as_ref().and_then(|bot| bot.specialty.clone());
    let paused = group.bot.as_ref().is_some_and(|bot| bot.paused);
    let rows = move |agents: Vec<OrcaAgent>| {
        agents
            .into_iter()
            .map(|agent| view! { <AgentRow agent=agent stale=stale clock=clock /> })
            .collect_view()
    };
    let closed = (!group.closed.is_empty()).then(|| {
        let number = group.closed.len();
        let agents = group.closed;
        let open = Memo::new({
            let key = key.clone();
            move |_| shown.with(|s| s.contains(&key))
        });
        let toggle = move |_| {
            let key = key.clone();
            shown.update(|s| match s.iter().position(|k| *k == key) {
                Some(index) => {
                    s.remove(index);
                }
                None => s.push(key),
            });
        };
        view! {
            <div class="actions">
                <button type="button" aria-expanded=move || open.get().to_string() on:click=toggle>
                    {move || if open.get() {
                        "閉じたチャットを隠す".to_owned()
                    } else {
                        format!("閉じたチャット {number}")
                    }}
                </button>
            </div>
            {move || open.get().then(|| view! { <ul class="cards">{rows(agents.clone())}</ul> })}
        }
    });
    view! {
        <ColumnHeading name=name class="col-todo" count=count />
        {specialty.map(|specialty| view! { <p class="weak">{specialty}</p> })}
        {paused.then(|| view! { <p class="weak">"一時停止"</p> })}
        <ul class="cards">{rows(group.chats)}</ul>
        {(!group.others.is_empty()).then(|| view! {
            <p class="weak">{format!("開いているエージェント {}", group.others.len())}</p>
            <ul class="cards">{rows(group.others)}</ul>
        })}
        {closed}
    }
}

#[component]
fn AgentRow(agent: OrcaAgent, stale: bool, clock: RwSignal<Timestamp>) -> impl IntoView {
    let (label, tone) = orca::status(&agent, stale);
    let place = orca::place(&agent);
    let updated_at = agent.updated_at;
    let detail = move || {
        let mut parts = place.clone();
        parts.extend(updated_at.map(|at| cards::ago(at, clock.get())));
        parts.join("・")
    };
    let href = route::orca_chat_href(&agent.id);
    let title = orca::title(&agent).to_owned();
    view! {
        <li class=format!("plate thread-row {tone}")>
            <a class="thread-link" href=href>
                <span class="thread-text">
                    <span class="thread-name">{title}</span>
                    {agent.last_message_preview.map(|preview| view! { <span class="weak">{preview}</span> })}
                    <span class="weak">{detail}</span>
                </span>
                <span class="badge">{label}</span>
            </a>
        </li>
    }
}
