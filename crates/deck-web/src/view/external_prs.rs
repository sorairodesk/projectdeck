//! 看板の「外部 PR」の帯（#319）。中身と決まりは [`crate::external_prs`]。
//!
//! 題は飾りのない文字で出し、リンク先は GitHub の PR だけにする。取り込む操作は、起きることを出して
//! 確かめてから行う。

use deck_api::{ExternalPrList, GitHubItem, IdempotencyKey, ProjectId};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::external_prs::{self as logic, Row};
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{Notice, NoticeKind};

/// 取り込む操作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    Track,
    Queue,
}

/// 帯が持つもの。一覧が変わると行は作り直されるので、行には持たせない。
#[derive(Clone, Copy)]
struct Band {
    project: StoredValue<ProjectId>,
    /// 「Track にする」の鍵の頭。この帯からの押し直しは、いつも同じ要求になる。
    retry: StoredValue<String>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    /// 取り込んだあとに増やす。入れない理由は、サービスが聞かれるたびに決め直す。
    again: RwSignal<u32>,
    /// 確かめている PR と操作。
    asking: RwSignal<Option<(String, Take)>>,
    /// Track にした PR。状態に出るのを待たずに、もう押させない。
    taken: RwSignal<Vec<String>>,
}

impl Band {
    fn send(self, key: String, pr: GitHubItem, take: Take) {
        let project = self.project.get_value();
        let retry = IdempotencyKey(format!("{}:{key}", self.retry.get_value()));
        self.busy.set(true);
        self.error.set(None);
        spawn_local(async move {
            let number = pr.number().0;
            let result = match take {
                Take::Track => client::take_in_pr(&project, pr, retry).await.map(|_| ()),
                Take::Queue => client::enqueue_pr(&project, &pr).await.map(|_| ()),
            };
            // 取り込めたら操作は減るので、いつも残る題のリンクへ移す。
            let next = if result.is_ok() { "a" } else { "button" };
            refocus(&key, next);
            match result {
                Ok(()) if take == Take::Track => {
                    self.taken.try_update(|t| t.push(key));
                }
                Ok(()) => {}
                Err(e) => {
                    let text = format!("#{number} を取り込めません：{e}");
                    self.error.try_set(Some(text));
                }
            }
            self.asking.try_set(None);
            self.busy.try_set(false);
            self.again.try_update(|n| *n += 1);
        });
    }
}

/// 押したボタンは消えるので、描き直したあとの行の中へ焦点を移す。行は作り直されるので、鍵で探す。
fn refocus(key: &str, inside: &str) {
    let selector = format!("[data-ui=external-pr][data-ui-key=\"{key}\"] {inside}");
    request_animation_frame(move || {
        let found = document().query_selector(&selector).ok().flatten();
        if let Some(found) = found.and_then(|f| f.dyn_into::<leptos::web_sys::HtmlElement>().ok()) {
            let _ = found.focus();
        }
    });
}

/// 看板の上の、外部 PR の帯。たたんで置き、「開く」で中身を出す。外部 PR も、読めなかった知らせもなければ
/// 出さない。
#[component]
pub fn ExternalPrBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let band = Band {
        project: StoredValue::new(project),
        retry: StoredValue::new(client::new_key().0),
        busy: RwSignal::new(false),
        error: RwSignal::new(None),
        again: RwSignal::new(0),
        asking: RwSignal::new(None),
        taken: RwSignal::new(Vec::new()),
    };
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
    let loaded = load::<ExternalPrList, _>(move || {
        turn.track();
        band.again.track();
        band.project
            .with_value(|p| client::fetch_external_prs(p.clone()))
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
                        {move || rows.get().into_iter().map(|row| external_row(band, row)).collect_view()}
                    </ol>
                    {move || warnings().into_iter().map(|text| view! {
                        <p class="hint outside-note">{text}</p>
                    }).collect_view()}
                    {move || band.error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
                </Show>
            </section>
        </Show>
    }
}

/// 1行。信号を読んで作るので、確かめを始めるか一覧が変わるかすると、作り直される。
fn external_row(band: Band, row: Row) -> AnyView {
    let key = row.key;
    let number = row.pr.number().0;
    let taken = band.taken.with(|t| t.contains(&key));
    let track = row.track.filter(|_| !taken);
    // 確かめている間に、できなくなっていれば閉じる。
    let asked = band.asking.get().filter(|(at, _)| *at == key);
    let asked = asked.and_then(|(_, take)| {
        let what = match take {
            Take::Track => track.clone(),
            Take::Queue => row.queue.clone(),
        };
        what.map(|what| (take, what))
    });
    let button = |label: &'static str, press: Callback<()>| {
        view! {
            <button
                type="button"
                aria-label=format!("#{number}：{label}")
                disabled=move || band.busy.get()
                on:click=move |_| press.run(())
            >
                {label}
            </button>
        }
    };
    let ask = |take: Take, label: &'static str| {
        let key = key.clone();
        let press = Callback::new(move |()| {
            // 「やめる」は最後に置く。
            refocus(&key, "button:last-child");
            band.asking.set(Some((key.clone(), take)));
        });
        button(label, press)
    };
    let (what, buttons) = match asked {
        Some((take, what)) => {
            let label = match take {
                Take::Track => "Track にする",
                Take::Queue => "キューに入れる",
            };
            let (at, pr) = (key.clone(), row.pr.clone());
            let go = Callback::new(move |()| band.send(at.clone(), pr.clone(), take));
            let at = key.clone();
            let stop = Callback::new(move |()| {
                refocus(&at, "button");
                band.asking.set(None);
            });
            (Some(what), vec![button(label, go), button("やめる", stop)])
        }
        None => {
            let track = track.map(|_| ask(Take::Track, "Track にする…"));
            let queue = row.queue.map(|_| ask(Take::Queue, "キューに入れる…"));
            (None, track.into_iter().chain(queue).collect())
        }
    };
    let facts = row.facts.into_iter();
    let facts = facts.chain(taken.then(|| "Track にしました".to_owned()));
    view! {
        <li class="queue-line outside-line external-line" data-ui="external-pr" data-ui-key=key>
            <a href=row.url target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("#{number} ")}
                <bdi>{row.title}</bdi>
            </a>
            {row.from_fork.then(|| view! { <span class="chip">"fork"</span> })}
            {facts.map(|fact| view! { <span class="weak">{fact}</span> }).collect_view()}
            {what.map(|what| view! { <p class="outside-confirm" role="status">{what}</p> })}
            <span class="actions">{buttons}</span>
        </li>
    }
    .into_any()
}
