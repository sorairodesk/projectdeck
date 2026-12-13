//! Agent の一覧。区分、並び、状態はサービスが返したものをそのまま出す。

use deck_api::{SessionId, StateSnapshot};
use leptos::prelude::*;

use crate::agent_list::{self, RowView};
use crate::base::Connection;
use crate::client;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::ColumnHeading;
use crate::view::time::utc_offset_secs;
use crate::view::trace::SlowCallsView;
use crate::view::unread::{self as reads, NewMark};

#[component]
pub fn AgentsPage(shared: Shared) -> impl IntoView {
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
        // 開始の時刻と再起動のあとの扱いは一覧の応答にないので、手元のセッションから引く。
        let (started, restarts) = snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    let started = s
                        .sessions
                        .iter()
                        .filter_map(|x| x.started_at.map(|at| (x.id.clone(), at)))
                        .collect::<Vec<_>>();
                    let restarts = s
                        .sessions
                        .iter()
                        .filter_map(|x| {
                            agent_list::shown_restart(x, &s.said, now)
                                .map(|h| (x.id.clone(), h.clone()))
                        })
                        .collect::<Vec<_>>();
                    (started, restarts)
                })
                .unwrap_or_default()
        });
        let started_of = |id: &SessionId| {
            started
                .iter()
                .find_map(|(sid, at)| (sid == id).then_some(*at))
        };
        let restart_of = |id: &SessionId| {
            restarts
                .iter()
                .find_map(|(sid, h)| (sid == id).then(|| h.clone()))
        };
        loaded.data.with(|list| {
            list.as_ref().map(|list| {
                agent_list::sections(
                    list,
                    &started_of,
                    &restart_of,
                    offline.get(),
                    now,
                    utc_offset_secs(),
                )
            })
        })
    });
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
            {move || loaded.error.get().map(|error| view! { <p class="notice notice-error">{error}</p> })}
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
                    .map(|section| {
                        let count = section.rows.len();
                        view! {
                            <section class="pick-group">
                                <ColumnHeading name=section.name class=section.class count=Signal::stored(count) />
                                <ul class="pick-lines">
                                    {section.rows.into_iter().map(|row| agent_row(snapshot, row)).collect_view()}
                                </ul>
                            </section>
                        }
                    })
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
                    <span class="badge">{badge}</span>
                </span>
                {preview.map(|text| view! { <span class="pick-title">{text}</span> })}
                <span class="meta">{meta}</span>
                {restart.map(|text| view! { <span class="meta" data-ui="agent-restart">{text}</span> })}
            </a>
        </li>
    }
}
