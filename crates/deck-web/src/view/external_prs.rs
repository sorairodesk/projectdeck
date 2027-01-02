//! 看板の「外部 PR」の帯（#319）。中身と決まりは [`crate::external_prs`]。
//!
//! 題は飾りのない文字で出し、リンク先は GitHub の PR だけにする。取り込む操作は、起きることを出して
//! 確かめてから行う。

use deck_api::{ExternalPrList, GitHubItem, IdempotencyKey, ProjectId};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::client;
use crate::external_prs::{self as logic, Row};
use crate::sync::Shared;
use crate::view::lazy_part::{Part, split_fn};
use crate::view::load::load;
use crate::view::minute;
use crate::view::small::{click_fn, follow, memo, spawn_local};

/// 取り込む操作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    Track,
    Queue,
}

/// 行のボタン。
#[derive(Clone, Copy)]
enum Press {
    Ask(Take),
    Go(Take),
    Stop,
}

/// 帯が持つもの。一覧が変わると行は並びの順に描き直されるので、行には持たせない。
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
    fn press(self, key: String, pr: GitHubItem, press: Press) {
        match press {
            Press::Ask(take) => {
                // 「やめる」は最後に置く。
                refocus(&key, "button:last-child");
                self.asking.set(Some((key, take)));
            }
            Press::Go(take) => self.send(key, pr, take),
            Press::Stop => {
                refocus(&key, "button");
                self.asking.set(None);
            }
        }
    }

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
            // 待つ間にほかへ焦点を移していれば、動かさない（押したボタンは `busy` で使えなくなっている）。
            let here = document().active_element();
            if here.is_none_or(|a| a.matches("body,:disabled").unwrap_or(true)) {
                refocus(&key, if result.is_ok() { "a" } else { "button" });
            }
            match result {
                Ok(()) if take == Take::Track => {
                    self.taken.try_update(|t| t.push(key));
                }
                Ok(()) => {}
                Err(e) => {
                    let text = format!("#{number} の取り込みを確かめられません：{e}");
                    self.error.try_set(Some(text));
                }
            }
            self.asking.try_set(None);
            self.busy.try_set(false);
            self.again.try_update(|n| *n += 1);
        });
    }
}

/// 押したボタンは消えるので、描き直したあとの行の中へ焦点を移す。行の要素は別の PR に使い回されるので、鍵で探す。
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
    Part::new("外部 PR の帯")
        .loading(|| ())
        .show(move || external_pr_band(shared, project.clone()))
}

split_fn! {
    /// 外部 PR があるときにだけ使うので、WASM を分けるビルドでは別の WASM から読む（#520）。看板の WASM を
    /// 大きくしない。
    fn external_pr_band(shared: Shared, project: ProjectId) -> AnyView {
        view! { <LoadedBand shared=shared project=project /> }.into_any()
    }
}

#[component]
fn LoadedBand(shared: Shared, project: ProjectId) -> impl IntoView {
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
    let turn = memo(move |last: Option<&i64>| {
        if shared.mode.get().mode.is_saver() {
            last.copied().unwrap_or(0)
        } else {
            let minutes = minute.get().unix_secs().div_euclid(60);
            minutes.div_euclid(logic::EVERY_MINUTES)
        }
    });
    let loaded = load::<ExternalPrList, _>(move || {
        follow(turn);
        band.again.track();
        band.project
            .with_value(|p| client::fetch_external_prs(p.clone()))
    });
    let rows = memo(move |_| {
        loaded.data.with(|list| {
            shared.snapshot.with(|state| match (list, state) {
                (Some(list), Some(state)) => logic::rows(list, state),
                _ => Vec::new(),
            })
        })
    });
    let open = RwSignal::new(false);
    // まとめて1つで描く。信号ごとに分けると、そのぶん WASM が大きくなる（要素は使い回されるので、焦点は残る）。
    move || {
        let rows = rows.get();
        let mut texts = loaded
            .data
            .with(|list| list.as_ref().map(logic::warnings))
            .unwrap_or_default();
        if let Some(error) = loaded.error.get() {
            texts.push(format!("外部 PR の一覧を取得できません：{error}"));
        }
        if rows.is_empty() && texts.is_empty() {
            return None;
        }
        let opened = open.get();
        let heading = logic::heading(&rows);
        let body = opened.then(|| {
            texts.extend(band.error.get());
            let rows: Vec<_> = rows.into_iter().map(|row| external_row(band, row)).collect();
            let texts: Vec<_> = texts
                .into_iter()
                .map(|text| view! { <p class="hint outside-note" role="status">{text}</p> })
                .collect();
            view! {
                <p class="hint outside-note">
                    "Deck が自動ではレビューもキュー投入もしない、開いている PR です。取り込むかはあなたが決めます。fork の PR は外の人が出せるもので、Deck は bot に題を渡しません。"
                </p>
                <ol class="queue-lines">{rows}</ol>
                {texts}
            }
        });
        Some(view! {
            <section class="queue-band outside-band" class:open=opened data-ui="external-prs">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=opened.to_string()
                    on:click=click_fn(move |_| open.update(|o| *o = !*o))
                >
                    <span class="queue-band-title">{heading}</span>
                    <span class="queue-band-open">{if opened { "閉じる" } else { "開く" }}</span>
                </button>
                {body}
            </section>
        })
    }
}

/// 1行。
fn external_row(band: Band, row: Row) -> impl IntoView {
    let Row { key, pr, .. } = row;
    let number = pr.number().0;
    let taken = band.taken.with(|t| t.contains(&key));
    // つないだ Track が状態に出れば、`facts` に入る。
    let done = (taken && row.track.is_some()).then(|| "Track にしました".to_owned());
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
    let mut buttons = Vec::new();
    let what = match asked {
        Some((take, what)) => {
            let label = match take {
                Take::Track => "Track にする",
                Take::Queue => "キューに入れる",
            };
            buttons.push((label, Press::Go(take)));
            buttons.push(("やめる", Press::Stop));
            Some(what)
        }
        None => {
            if track.is_some() {
                buttons.push(("Track にする…", Press::Ask(Take::Track)));
            }
            if row.queue.is_some() {
                buttons.push(("キューに入れる…", Press::Ask(Take::Queue)));
            }
            None
        }
    };
    let busy = band.busy.get();
    let buttons: Vec<_> = buttons
        .into_iter()
        .map(|(label, press)| {
            let (key, pr) = (key.clone(), pr.clone());
            view! {
                <button
                    type="button"
                    aria-label=format!("#{number}：{label}")
                    disabled=busy
                    on:click=click_fn(move |_| band.press(key.clone(), pr.clone(), press))
                >
                    {label}
                </button>
            }
        })
        .collect();
    let mut facts = row.facts;
    facts.extend(done);
    let facts: Vec<_> = facts
        .into_iter()
        .map(|fact| view! { <span class="weak">{fact}</span> })
        .collect();
    view! {
        <li class="queue-line outside-line external-line" data-ui="external-pr" data-ui-key=key>
            <a href=row.url target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("#{number} ")}
                <bdi>{row.title}</bdi>
            </a>
            {row.from_fork.then(|| view! { <span class="chip">"fork"</span> })}
            {facts}
            {what.map(|what| view! { <p class="outside-confirm" role="status">{what}</p> })}
            <span class="actions">{buttons}</span>
        </li>
    }
}
