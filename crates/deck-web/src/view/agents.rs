//! Agent の一覧。自分を待っている順の組に分けて出す（[`agent_list::queue`]）。状態はサービスが返したものをそのまま
//! 出す。判断待ちの画面にも、同じ行を続けて並べる（[`AttentionRest`]、#482）。

use deck_api::{SessionId, StateSnapshot};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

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

/// 判断待ちの画面で、一覧を取り直す間（ミリ秒）。後ろは「通信量を抑える」のとき。
const REST_REFETCH_MS: (i32, i32) = (3_000, 10_000);

/// `inputs` が変わったことを知らせる。最初の変化はすぐ知らせ、続く変化は `REST_REFETCH_MS` ごとに1回にまとめる。
fn paced<T: PartialEq + Send + Sync + 'static>(shared: Shared, inputs: Memo<T>) -> RwSignal<u32> {
    let tick = RwSignal::new(0_u32);
    // 待っている間か、その間に変わったか。
    let waiting = StoredValue::new(false);
    let changed = StoredValue::new(false);
    Effect::new(move |ran: Option<()>| {
        // Memo は読むまで元の値を購読しない。
        inputs.with(|_| ());
        if ran.is_none() {
            return;
        }
        if waiting.get_value() {
            changed.set_value(true);
            return;
        }
        waiting.set_value(true);
        tick.update(|n| *n += 1);
        spawn_local(async move {
            loop {
                let saver = shared.mode.get_untracked().mode.is_saver();
                client::sleep(if saver {
                    REST_REFETCH_MS.1
                } else {
                    REST_REFETCH_MS.0
                })
                .await;
                // 待っている間に画面を離れたら終わる。
                match changed.try_update_value(std::mem::take) {
                    Some(true) => {
                        tick.try_update(|n| *n += 1);
                    }
                    Some(false) => {
                        waiting.try_set_value(false);
                        return;
                    }
                    None => return,
                }
            }
        });
    });
    tick
}

/// セッションを、自分を待っている順の組に分けたもの（[`agent_list::queue`]、#482）。`pace` なら、一覧の取り直しを
/// 間を空けてまとめる（判断待ちの画面は開いたままにすることが多く、一覧は長いため）。
fn queue(shared: Shared, pace: bool) -> Queue {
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
    let paced = pace.then(|| paced(shared, inputs));
    let loaded = load(move || {
        match paced {
            Some(tick) => tick.track(),
            // Memo は読むまで元の値を購読しない。`track` だけでは取り直しが起きない。
            None => inputs.with(|_| ()),
        }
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

/// 組の並び。組も行も、中身が変わったところだけ描き直す（組の中にとどまるかぎり、行に置いた
/// 焦点を落とさない）。
#[component]
fn Sections(
    snapshot: RwSignal<Option<StateSnapshot>>,
    #[prop(into)] sections: Signal<Vec<SectionView>>,
) -> impl IntoView {
    view! {
        <For
            each=move || sections.get()
            key=|section| section.name
            children=move |section| {
                let name = section.name;
                let rows = Memo::new(move |_| {
                    sections.with(|all| {
                        all.iter()
                            .find(|s| s.name == name)
                            .map(|s| s.rows.clone())
                            .unwrap_or_default()
                    })
                });
                let count = Signal::derive(move || rows.with(Vec::len));
                view! {
                    <section class="pick-group" data-ui="agent-group" data-ui-key=name>
                        <ColumnHeading name=name class=section.class count=count />
                        <ul class="pick-lines">
                            <For
                                each=move || rows.get()
                                key=|row| row.key.clone()
                                children=move |row| view! { <AgentRow snapshot=snapshot rows=rows first=row /> }
                            />
                        </ul>
                    </section>
                }
            }
        />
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
    let Queue { sections, error } = queue(shared, true);
    let shown = Memo::new(move |_| agent_list::after_questions(sections.get().unwrap_or_default()));
    view! {
        {move || error.get().map(|error| view! { <p class="notice notice-error">{error}</p> })}
        <Sections snapshot=snapshot sections=shown />
        <a class="weak" href=route::AGENTS_HREF data-ui="attention-agents">
            "未確認と終了も含めて Agent の一覧で見る"
        </a>
    }
    .into_any()
}

#[component]
pub fn AgentsPage(shared: Shared) -> impl IntoView {
    let snapshot = shared.snapshot;
    let Queue { sections, error } = queue(shared, false);
    let shown = Memo::new(move |_| sections.get().unwrap_or_default());
    let count = Memo::new(move |_| sections.with(|s| s.as_ref().map(Vec::len)));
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
            {move || match count.get() {
                None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                Some(0) => view! { <p class="weak">"Agent のセッションはありません。"</p> }.into_any(),
                Some(_) => ().into_any(),
            }}
            <Sections snapshot=snapshot sections=shown />
            <SlowCallsView snapshot=snapshot />
            <p class="weak">
                "5分以上観測がなければ「未確認」です。未確認の行には、いつから観測がないかを出します。止まったのか、観測できていないだけなのかは、会話を開いて確かめてください。"
            </p>
        </div>
    }
}

/// 行1つ。`first` は作ったときの中身で、そのあとは `rows` の同じセッションの行に合わせて描き直す。
#[component]
fn AgentRow(
    snapshot: RwSignal<Option<StateSnapshot>>,
    rows: Memo<Vec<RowView>>,
    first: RowView,
) -> impl IntoView {
    let key = first.key.clone();
    let href = first.href.clone();
    let row = {
        let key = key.clone();
        Memo::new(move |_| {
            rows.with(|rows| rows.iter().find(|row| row.key == key).cloned())
                .unwrap_or_else(|| first.clone())
        })
    };
    // まだ読んでいない bot の返答か節目の知らせがあれば、印を添える。
    let session = SessionId(key.clone());
    let fresh = Memo::new(move |_| {
        snapshot.with(|s| {
            s.as_ref()
                .is_some_and(|s| reads::session_is_new(s, &session))
        })
    });
    view! {
        <li>
            <a
                class=move || format!("plate {}", row.with(|row| row.class))
                href=href
                data-ui="agent-row"
                data-ui-key=key
            >
                {move || row_body(row.get(), fresh)}
            </a>
        </li>
    }
}

/// 行の中身。
fn row_body(row: RowView, fresh: Memo<bool>) -> impl IntoView {
    let RowView {
        title,
        badge,
        moved,
        pr,
        checks,
        preview,
        meta,
        restart,
        ..
    } = row;
    view! {
        <span class="work-row">
            <span class="pick-title">{title}</span>
            {move || fresh.get().then(|| view! { <NewMark /> })}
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
    }
}
