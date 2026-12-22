//! 看板の「外部 PR」の帯（#319）。中身と決まりは [`crate::external_prs`]。
//!
//! 題は飾りのない文字で出し、リンク先は GitHub の PR だけにする。取り込む操作は、起きることを出して
//! 確かめてから行う。

use deck_api::{ExternalPrList, ProjectId};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::external_prs::{self as logic, Row, Take};
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{Notice, NoticeKind};

/// 看板の上の、外部 PR の帯。たたんで置き、「開く」で中身を出す。外部 PR も、読めなかった知らせもなければ
/// 出さない。
#[component]
pub fn ExternalPrBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let project = StoredValue::new(project);
    let minute = minute::current(shared.clock_skew);
    // 通信量を抑えるモードでは、開いたときに1回だけ取る。
    let turn = Memo::new(move |_| match shared.mode.get().mode.is_saver() {
        true => 0,
        false => minute
            .get()
            .unix_secs()
            .div_euclid(60 * logic::EVERY_MINUTES),
    });
    let loaded = load::<ExternalPrList, _>(move || {
        turn.track();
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
    let warnings = Memo::new(move |_| {
        let mut texts = loaded
            .data
            .with(|list| list.as_ref().map(logic::warnings))
            .unwrap_or_default();
        if let Some(error) = loaded.error.get() {
            texts.push(format!("外部 PR の一覧を取得できません：{error}"));
        }
        texts
    });
    let open = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    view! {
        <Show when=move || rows.with(|r| !r.is_empty()) || warnings.with(|w| !w.is_empty())>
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
                        <For
                            each=move || rows.get()
                            key=|row| row.clone()
                            children=move |row| view! {
                                <ExternalRow project=project.get_value() row=row busy=busy error=error />
                            }
                        />
                    </ol>
                    {move || warnings.get().into_iter().map(|text| view! {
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
    project: ProjectId,
    row: Row,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let asking = RwSignal::new(None::<Take>);
    let row = StoredValue::new(row);
    let number = row.with_value(|r| r.pr.number().0);
    let confirm = move |take: Take| {
        let project = project.clone();
        let pr = row.with_value(|r| r.pr.clone());
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = match take {
                Take::Track => client::take_in_pr(&project, pr).await.map(|_| ()),
                Take::Queue => client::enqueue_pr(&project, &pr).await.map(|_| ()),
            };
            if let Err(e) = result {
                error.try_set(Some(format!("#{number} を取り込めません：{e}")));
            }
            asking.try_set(None);
            busy.try_set(false);
        });
    };
    let ask = move |take: Take, label: &'static str| {
        view! {
            <button
                type="button"
                aria-label=format!("#{number} を{label}")
                disabled=move || busy.get()
                on:click=move |_| asking.set(Some(take))
            >
                {label}
            </button>
        }
    };
    let Row {
        key,
        title,
        url,
        author,
        base,
        from_fork,
        notes,
        reason,
        taken,
        can_track,
        can_queue,
        ..
    } = row.get_value();
    view! {
        <li class="queue-line outside-line" data-ui="external-pr" data-ui-key=key>
            <a href=url target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("#{number} ")}
                <bdi>{title}</bdi>
            </a>
            {from_fork.then(|| view! { <span class="chip">"fork"</span> })}
            <span class="weak">{format!("出した人 @{author}・{base} 向け")}</span>
            {notes.into_iter().map(|note| view! { <span class="weak">{note}</span> }).collect_view()}
            <span class="weak">{format!("入れない理由：{reason}")}</span>
            {taken.map(|text| view! { <span class="weak">{text}</span> })}
            {move || match asking.get() {
                Some(take) => {
                    let confirm = confirm.clone();
                    view! {
                        <p class="outside-confirm" role="status">
                            {row.with_value(|r| logic::consequence(r, take))}
                        </p>
                        <span class="actions">
                            <button type="button" disabled=move || busy.get() on:click=move |_| confirm(take)>
                                {match take {
                                    Take::Track => "Track にする",
                                    Take::Queue => "キューに入れる",
                                }}
                            </button>
                            <button type="button" disabled=move || busy.get() on:click=move |_| asking.set(None)>
                                "やめる"
                            </button>
                        </span>
                    }
                    .into_any()
                }
                None => view! {
                    <span class="actions">
                        {can_track.then(|| ask(Take::Track, "Track にする…"))}
                        {can_queue.then(|| ask(Take::Queue, "キューに入れる…"))}
                    </span>
                }
                .into_any(),
            }}
        </li>
    }
}
