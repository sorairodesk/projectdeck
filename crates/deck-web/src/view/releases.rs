//! 看板の「main に入れる」の帯（#252）。中身と決まりは [`crate::releases`]。
//!
//! 材料は PR の題と本文の写しなので、Markdown として描き、押せるのはほかの Markdown と同じ安全なリンクだけ。

use deck_api::{AttentionId, ProjectId, ReleaseList, RepoRef};
use leptos::prelude::*;

use crate::client;
use crate::releases::{self as logic, Row};
use crate::route;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::markdown::markdown_view;
use crate::view::minute;
use crate::view::small::{click_fn, effect, memo, spawn_local};

/// 帯が持つもの。
#[derive(Clone, Copy)]
struct Band {
    project: StoredValue<ProjectId>,
    /// 最後に取れた一覧。
    list: RwSignal<Option<ReleaseList>>,
    /// 増やすと一覧を取り直す。
    again: RwSignal<u32>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    /// 開いている材料（読めるまでは本文がない）。
    material: RwSignal<Option<(AttentionId, Option<String>)>>,
}

impl Band {
    fn start(self, repo: RepoRef) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        self.material.set(None);
        let project = self.project.get_value();
        spawn_local(async move {
            match client::start_release(project, repo).await {
                // 始めた時点の一覧。これで取り直しの輪が始まるので、次の取得に失敗しても止まらない。
                Ok(list) => {
                    self.list.try_set(Some(list));
                }
                Err(error) => {
                    let text = format!("材料を作り始められません：{error}");
                    self.error.try_set(Some(text));
                }
            }
            self.busy.try_set(false);
            self.again.try_update(|n| *n += 1);
        });
    }

    fn toggle(self, id: AttentionId) {
        self.error.set(None);
        if self.shows(&id) {
            self.material.set(None);
            return;
        }
        self.material.set(Some((id.clone(), None)));
        spawn_local(async move {
            let found = client::fetch_release_material(&id).await;
            // 待つ間に閉じたか、別の材料を開いていたら捨てる。
            let wanted = self
                .material
                .try_with_untracked(|m| m.as_ref().is_some_and(|(open, _)| *open == id));
            if wanted != Some(true) {
                return;
            }
            match found {
                Ok(text) => {
                    self.material.try_set(Some((id, Some(text.markdown))));
                }
                Err(error) => {
                    self.material.try_set(None);
                    self.error
                        .try_set(Some(format!("材料を読めません：{error}")));
                }
            }
        });
    }

    fn shows(self, id: &AttentionId) -> bool {
        self.material
            .with(|m| m.as_ref().is_some_and(|(open, _)| open == id))
    }
}

/// 看板の上の、main に入れる帯。たたんで置き、「開く」で中身を出す。マージキューを設定したリポジトリがなければ
/// 出さない。
#[component]
pub fn ReleaseBand(shared: Shared, project: ProjectId) -> impl IntoView {
    view! {
        <Suspense fallback=|| ()>
            {Suspend::new(release_band(shared, project))}
        </Suspense>
    }
}

/// たまにしか使わないので、WASM を分けるビルドでは別の WASM から読む（#520）。看板の WASM を大きくしない。
#[cfg_attr(feature = "split", lazy)]
async fn release_band(shared: Shared, project: ProjectId) -> AnyView {
    view! { <LoadedBand shared=shared project=project /> }.into_any()
}

#[component]
fn LoadedBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let project = StoredValue::new(project);
    let again = RwSignal::new(0);
    let minute = minute::current(shared.clock_skew);
    let asks = memo(move |_| {
        let state = |s: &Option<_>| s.as_ref().map(logic::open_asks).unwrap_or_default();
        shared.snapshot.with(state)
    });
    let loaded = load::<ReleaseList, _>(move || {
        again.track();
        // `track` だけでは、一度も読んでいない `memo` は計算されず、変わっても届かない。
        asks.with(|_| ());
        project.with_value(|p| client::fetch_releases(p.clone()))
    });
    let band = Band {
        project,
        list: loaded.data,
        again,
        busy: RwSignal::new(false),
        error: RwSignal::new(None),
        material: RwSignal::new(None),
    };
    // 集めている間・PR を作っている間・取得に失敗したあとだけ、待って取り直す。待つのは1つだけにする。
    let sleeping = StoredValue::new(false);
    effect(move |_| {
        let failed = loaded.error.with(Option::is_some);
        let wait = loaded
            .data
            .with(|list| logic::wait_ms(list.as_ref(), failed));
        let Some(wait) = wait.filter(|_| !sleeping.get_value()) else {
            return;
        };
        sleeping.set_value(true);
        spawn_local(async move {
            client::sleep(wait).await;
            if sleeping.try_set_value(false).is_none() {
                band.again.try_update(|n| *n += 1);
            }
        });
    });
    let open = RwSignal::new(false);
    // まとめて1つで描く。信号ごとに分けると、そのぶん WASM が大きくなる（要素は使い回されるので、焦点は残る）。
    move || {
        let list = loaded.data.get()?;
        if list.repos.is_empty() {
            return None;
        }
        let opened = open.get();
        let body = opened.then(|| {
            let now = minute.get();
            let rows: Vec<_> = list
                .repos
                .iter()
                .map(|repo| release_row(band, logic::row(repo, now), repo.repo.clone()))
                .collect();
            let lost = loaded.error.get();
            let lost = lost.map(|e| format!("今の様子を取得できません：{e}"));
            let texts: Vec<_> = band
                .error
                .get()
                .into_iter()
                .chain(lost)
                .map(|text| view! { <p class="hint outside-note" role="status">{text}</p> })
                .collect();
            view! {
                <p class="hint outside-note">
                    "main にまだない PR と確かめることを1枚に集め、main への PR（Draft）を作るかを判断待ちで聞きます。main への merge は、あなたが GitHub で行います。"
                </p>
                <ol class="queue-lines">{rows}</ol>
                {texts}
            }
        });
        Some(view! {
            <section class="queue-band release-band" class:open=opened data-ui="releases">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=opened.to_string()
                    on:click=click_fn(move |_| open.update(|o| *o = !*o))
                >
                    <span class="queue-band-title">{logic::heading(&list)}</span>
                    <span class="queue-band-open">{if opened { "閉じる" } else { "開く" }}</span>
                </button>
                {body}
            </section>
        })
    }
}

/// リポジトリ1つ。
fn release_row(band: Band, row: Row, repo: RepoRef) -> impl IntoView {
    let name = row.name;
    let facts: Vec<_> = row
        .facts
        .into_iter()
        .map(|fact| view! { <li>{fact}</li> })
        .collect();
    let ask = row.ask.map(|id| {
        view! { <a href=route::attention_href(&id)>"判断待ちで答える"</a> }
    });
    let pr = row.pr.map(|(number, url)| {
        view! {
            <a href=url target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("Draft の PR #{number}")}
            </a>
        }
    });
    // 押せない間も `disabled` にしない。押した人の焦点が外れるため。
    let (label, ready) = row.start;
    let start = view! {
        <button
            type="button"
            aria-label=format!("{name}：{label}")
            aria-disabled=(!ready || band.busy.get()).to_string()
            on:click=click_fn(move |_| {
                if ready {
                    band.start(repo.clone());
                }
            })
        >
            {label}
        </button>
    };
    let status: Vec<_> = row
        .status
        .into_iter()
        .map(|line| view! { <p>{line}</p> })
        .collect();
    let shown = row.material.as_ref().is_some_and(|id| band.shows(id));
    let toggle = row.material.map(|id| {
        let label = if shown {
            "材料を閉じる"
        } else {
            "材料を見る"
        };
        view! {
            <button
                type="button"
                aria-label=format!("{name}：{label}")
                aria-expanded=shown.to_string()
                on:click=click_fn(move |_| band.toggle(id.clone()))
            >
                {label}
            </button>
        }
    });
    let text = shown.then(|| {
        let text = band.material.get().and_then(|(_, text)| text);
        view! {
            <div class="release-material" tabindex="0" role="region" aria-label=format!("{name} の材料")>
                {match text {
                    Some(text) => markdown_view(&text).into_any(),
                    None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                }}
            </div>
        }
    });
    view! {
        <li class="queue-line outside-line release-line">
            <strong>{name.clone()}</strong>
            {ask}
            {pr}
            <span class="actions">{toggle}{start}</span>
            <div class="release-status" role="status">{status}</div>
            <ul class="release-facts">{facts}</ul>
            {text}
        </li>
    }
}
