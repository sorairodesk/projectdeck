//! Agent の一覧。自分を待っている順の組に分けて出す（[`agent_list::queue`]）。状態はサービスが返したものをそのまま
//! 出す。判断待ちの画面にも、同じ行を続けて並べる（[`AttentionRest`]、#482）。

use deck_api::{SessionId, StateSnapshot};
use leptos::prelude::*;

use crate::agent_list::{self, RowView, SectionView};
use crate::base::Connection;
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::ColumnHeading;
use crate::view::time::utc_offset_secs;
use crate::view::trace::SlowCallsView;
use crate::view::unread::{self as reads, NewMark};

/// 組に分けた一覧と、直近の取り直しの失敗。
struct Queue {
    sections: Memo<Option<Vec<SectionView>>>,
    error: RwSignal<Option<String>>,
}

/// セッションを、自分を待っている順の組に分けたもの（[`agent_list::queue`]、#482）。
fn queue(shared: Shared) -> Queue {
    let Shared {
        snapshot,
        connection,
        clock_skew,
        ..
    } = shared;
    // 一覧の元になる値と接続が変わったら取り直す。値は出来事（SSE）で手元の状態に入る。
    let inputs = Memo::new(move |_| {
        let online = connection.with(|c| *c == Connection::Online);
        snapshot.with(|s| {
            let values = s.as_ref().map(|s| {
                (
                    s.sessions.clone(),
                    s.bindings.clone(),
                    s.attention.clone(),
                    s.projects.clone(),
                    s.works.clone(),
                    s.tracks.clone(),
                )
            });
            (online, values)
        })
    });
    let loaded = load(move || {
        // Memo は読むまで元の値を購読しない。`track` だけでは取り直しが起きない。
        inputs.with(|_| ());
        client::fetch_agents()
    });
    let offline = Memo::new(move |_| {
        connection.with(|c| matches!(c, Connection::Offline(_)))
            || loaded.error.with(Option::is_some)
    });
    // 「何分前」は1分ごとに進める。比べる相手はサービスの時刻なので、サービスの時計に寄せる。
    let minute = minute::current(clock_skew);
    let sections = Memo::new(move |_| {
        let now = minute.get();
        snapshot.with(|s| {
            // 一覧の応答にない事柄は、手元の状態から引く。
            let side = |id: &SessionId| {
                s.as_ref()
                    .map(|s| agent_list::side_of(s, id, reads::session_is_new(s, id), now))
                    .unwrap_or_default()
            };
            loaded.data.with(|list| {
                let list = list.as_ref()?;
                Some(agent_list::queue(
                    list,
                    &side,
                    offline.get(),
                    now,
                    utc_offset_secs(),
                ))
            })
        })
    });
    Queue {
        sections,
        error: loaded.error,
    }
}

/// 組1つ。見出しと行。
fn section_view(
    snapshot: RwSignal<Option<StateSnapshot>>,
    name: &'static str,
    class: &'static str,
    rows: Vec<RowView>,
) -> impl IntoView {
    view! {
        <section class="pick-group" data-ui="agent-group" data-ui-key=name>
            <ColumnHeading name=name class=class count=Signal::stored(rows.len()) />
            <ul class="pick-lines">
                {rows.into_iter().map(|row| agent_row(snapshot, row)).collect_view()}
            </ul>
        </section>
    }
}

/// 判断待ちの画面で、判断待ちの一覧の続きに並べる組（#482）：終わって未読、動いている、待機。その前に、
/// 判断待ちを出さずに止まっているもの（失敗など）を置く。WASM を分けるビルドでは、Agent の一覧と同じく
/// あとから読む（#520）。最初に読む WASM を増やさず、判断待ちの一覧も待たせない。
#[component]
pub fn AttentionRest(shared: Shared) -> impl IntoView {
    view! {
        <Suspense fallback=|| ()>{Suspend::new(attention_rest(shared))}</Suspense>
    }
}

#[cfg_attr(feature = "split", lazy)]
async fn attention_rest(shared: Shared) -> AnyView {
    let snapshot = shared.snapshot;
    let Queue { sections, error } = queue(shared);
    view! {
        {move || error.get().map(|error| view! { <p class="notice notice-error">{error}</p> })}
        {move || agent_list::after_questions(sections.get().unwrap_or_default())
            .into_iter()
            .map(|s| section_view(snapshot, s.name, s.class, s.rows))
            .collect_view()}
        <a class="weak" href=route::AGENTS_HREF data-ui="attention-agents">
            "未確認と終了も含めて Agent の一覧で見る"
        </a>
    }
    .into_any()
}

#[component]
pub fn AgentsPage(shared: Shared) -> impl IntoView {
    let snapshot = shared.snapshot;
    let Queue { sections, error } = queue(shared);
    // どれかに新着があれば、まとめて既読にする操作を出す。
    let any_new =
        Memo::new(move |_| snapshot.with(|s| s.as_ref().is_some_and(reads::agents_any_new)));
    let read_all = move |_| {
        snapshot.try_with_untracked(|s| {
            if let Some(s) = s {
                reads::read_all_agents(s);
            }
        });
    };
    view! {
        <div class="pick">
            {move || error.get().map(|error| view! { <p class="notice notice-error">{error}</p> })}
            <Show when=move || any_new.get()>
                <div class="actions">
                    <button type="button" data-ui="agents-read-all" on:click=read_all>
                        "すべて既読にする"
                    </button>
                </div>
            </Show>
            {move || match sections.get() {
                None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                Some(sections) if sections.is_empty() => {
                    view! { <p class="weak">"Agent のセッションはありません。"</p> }.into_any()
                }
                Some(sections) => sections
                    .into_iter()
                    .map(|s| section_view(snapshot, s.name, s.class, s.rows))
                    .collect_view()
                    .into_any(),
            }}
            <SlowCallsView snapshot=snapshot />
            <p class="weak">
                "5分以上観測がなければ「未確認」です。未確認の行には、いつから観測がないかを出します。止まったのか、観測できていないだけなのかは、会話を開いて確かめてください。"
            </p>
        </div>
    }
}

fn agent_row(snapshot: RwSignal<Option<StateSnapshot>>, row: RowView) -> impl IntoView {
    let RowView {
        key,
        href,
        class,
        title,
        badge,
        moved,
        pr,
        checks,
        asking: _,
        preview,
        meta,
        restart,
    } = row;
    // まだ読んでいない bot の返答か節目の知らせがあれば、印を添える。
    let session = SessionId(key.clone());
    let fresh = move || {
        snapshot.with(|s| {
            s.as_ref()
                .is_some_and(|s| reads::session_is_new(s, &session))
        })
    };
    view! {
        <li>
            <a class=format!("plate {class}") href=href data-ui="agent-row" data-ui-key=key>
                <span class="work-row">
                    <span class="pick-title">{title}</span>
                    {move || fresh().then(|| view! { <NewMark /> })}
                </span>
                // 状態・最後の動き・PR の検査を1行で見比べられるようにする（#482）。
                <span class="agent-now" data-ui="agent-now">
                    <span class="badge">{badge}</span>
                    {moved.map(|text| view! { <span class="meta">{text}</span> })}
                    {pr.map(|text| view! { <span class="meta">{text}</span> })}
                    {checks.map(|(text, tone)| view! {
                        <span class=format!("badge {tone}") data-ui="agent-checks">{text}</span>
                    })}
                </span>
                {preview.map(|text| view! { <span class="pick-title">{text}</span> })}
                <span class="meta">{meta}</span>
                {restart.map(|text| view! { <span class="meta" data-ui="agent-restart">{text}</span> })}
            </a>
        </li>
    }
}
