//! 看板の「外部 PR」の帯（#319）。中身と決まりは [`crate::external_prs`]。
//!
//! 題は飾りのない文字で出し、リンク先は GitHub の PR だけにする。取り込む操作は、起きることを出して
//! 確かめてから行う。

use deck_api::{ExternalPrList, ProjectId};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::external_prs::{self as logic, Row};
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{Notice, NoticeKind};

/// 看板の上の、外部 PR の帯。看板を描くのに要らないので、WASM を分けるビルドでは別の WASM に置き、看板の
/// あとで読む（docs/wasm-size.md）。
#[cfg_attr(feature = "split", lazy)]
pub async fn external_pr_band(shared: Shared, project: ProjectId) -> AnyView {
    view! { <ExternalPrBand shared=shared project=project /> }.into_any()
}

/// 取り込む操作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    Track,
    Queue,
}

/// たたんで置き、「開く」で中身を出す。外部 PR も、読めなかった知らせもなければ出さない。
#[component]
fn ExternalPrBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let project = StoredValue::new(project);
    let minute = minute::current(shared.clock_skew);
    // 通信量を抑えるモードでは進めない（取るのは、看板を開いたときと取り込んだあとだけ）。
    let turn = Memo::new(move |last: Option<&i64>| {
        if shared.mode.get().mode.is_saver() {
            last.copied().unwrap_or(0)
        } else {
            let minutes = minute.get().unix_secs().div_euclid(60);
            minutes.div_euclid(logic::EVERY_MINUTES)
        }
    });
    // 取り込んだあとに増やす。入れない理由は、サービスが聞かれるたびに決め直す。
    let again = RwSignal::new(0_u32);
    let loaded = load::<ExternalPrList, _>(move || {
        turn.track();
        again.track();
        project.with_value(|p| client::fetch_external_prs(p.clone()))
    });
    let rows = Memo::new(move |_| {
        loaded.data.with(|list| {
            shared.snapshot.with(|state| match (list, state) {
                (Some(list), Some(state)) => logic::rows(list, state),
                _ => Vec::new(),
            })
        })
    });
    let warnings = move || {
        let mut texts = loaded
            .data
            .with(|list| list.as_ref().map(logic::warnings))
            .unwrap_or_default();
        if let Some(error) = loaded.error.get() {
            texts.push(format!("外部 PR の一覧を取得できません：{error}"));
        }
        texts
    };
    let open = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    view! {
        <Show when=move || rows.with(|r| !r.is_empty()) || !warnings().is_empty()>
            <section class="queue-band outside-band" class:open=move || open.get() data-ui="external-prs">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|o| *o = !*o)
                >
                    <span class="queue-band-title">{move || rows.with(|r| logic::heading(r))}</span>
                    <span class="queue-band-open">{move || if open.get() { "閉じる" } else { "開く" }}</span>
                </button>
                <Show when=move || open.get()>
                    <p class="hint outside-note">
                        "Deck が自動ではレビューもキュー投入もしない、開いている PR です。取り込むかはあなたが決めます。fork の PR は外の人が出したもので、bot には題も見せません。"
                    </p>
                    <ol class="queue-lines">
                        {move || rows.get().into_iter().map(|row| view! {
                            <ExternalRow project=project row=row busy=busy error=error again=again />
                        }).collect_view()}
                    </ol>
                    {move || warnings().into_iter().map(|text| view! {
                        <p class="hint outside-note">{text}</p>
                    }).collect_view()}
                    {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
                </Show>
            </section>
        </Show>
    }
}

#[component]
fn ExternalRow(
    project: StoredValue<ProjectId>,
    row: Row,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    again: RwSignal<u32>,
) -> impl IntoView {
    // 確かめている操作と、それで起きること。
    let asking = RwSignal::new(None::<(Take, String)>);
    // 送れたら、結果が状態に出て行が作り直されるまで、もう一度は押させない（Track が2つできるため）。
    let sent = RwSignal::new(false);
    let line = NodeRef::<leptos::html::Li>::new();
    // 押したボタンは消えるので、残るボタンへ焦点を移す。
    let refocus = move |selector: &'static str| {
        request_animation_frame(move || {
            let button = line
                .try_get_untracked()
                .flatten()
                .and_then(|line| line.query_selector(selector).ok().flatten())
                .and_then(|found| found.dyn_into::<leptos::web_sys::HtmlElement>().ok());
            if let Some(button) = button {
                let _ = button.focus();
            }
        });
    };
    let Row {
        key,
        pr,
        title,
        url,
        from_fork,
        facts,
        track,
        queue,
    } = row;
    let number = pr.number().0;
    let about = format!("external-take-{number}");
    let confirm = move |take: Take| {
        let project = project.get_value();
        let pr = pr.clone();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = match take {
                Take::Track => client::take_in_pr(&project, pr).await.map(|_| ()),
                Take::Queue => client::enqueue_pr(&project, &pr).await.map(|_| ()),
            };
            match result {
                Ok(()) => {
                    sent.try_set(true);
                }
                Err(e) => {
                    error.try_set(Some(format!("#{number} を取り込めません：{e}")));
                }
            }
            asking.try_set(None);
            busy.try_set(false);
            again.try_update(|n| *n += 1);
            refocus(".actions button");
        });
    };
    let ask = move |take: Take, label: &'static str, what: String| {
        view! {
            <button
                type="button"
                aria-label=format!("#{number}：{label}")
                disabled=move || busy.get()
                on:click=move |_| {
                    asking.set(Some((take, what.clone())));
                    refocus("[data-ui=external-cancel]");
                }
            >
                {label}
            </button>
        }
    };
    view! {
        <li class="queue-line outside-line external-line" node_ref=line data-ui="external-pr" data-ui-key=key>
            <a href=url target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("#{number} ")}
                <bdi>{title}</bdi>
            </a>
            {from_fork.then(|| view! { <span class="chip">"fork"</span> })}
            {facts.into_iter().map(|fact| view! { <span class="weak">{fact}</span> }).collect_view()}
            {move || match asking.get() {
                Some((take, what)) => {
                    let confirm = confirm.clone();
                    view! {
                    <p class="outside-confirm" id=about.clone()>
                        {what}
                    </p>
                    <span class="actions">
                        <button type="button" disabled=move || busy.get() on:click=move |_| confirm(take)>
                            {match take {
                                Take::Track => "Track にする",
                                Take::Queue => "キューに入れる",
                            }}
                        </button>
                        <button
                            type="button"
                            aria-describedby=about.clone()
                            disabled=move || busy.get()
                            data-ui="external-cancel"
                            on:click=move |_| {
                                asking.set(None);
                                refocus(".actions button");
                            }
                        >
                            "やめる"
                        </button>
                    </span>
                }
                .into_any()
                }
                None if sent.get() => view! { <span class="weak">"取り込みました"</span> }.into_any(),
                None => view! {
                    <span class="actions">
                        {track.clone().map(|what| ask(Take::Track, "Track にする…", what))}
                        {queue.clone().map(|what| ask(Take::Queue, "キューに入れる…", what))}
                    </span>
                }
                .into_any(),
            }}
        </li>
    }
}
