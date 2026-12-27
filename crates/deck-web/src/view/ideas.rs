//! Idea の画面。一言を保存し、一覧から作成先を選んで、下書きか一言のまま GitHub の Issue にする。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::rc::Rc;

use deck_api::{
    IDEA_TEXT_MAX_CHARS, Idea, IdeaDraft, IdeaId, IdeaList, IdeaState, MeasurementTarget,
    ProjectId, PromoteIdeaRequest,
};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::idea_draft::{self, DraftEdit};
use crate::ideas::{self, IdeaFilter, NextStep, ProjectChoice, SendKey, StageFilter};
use crate::markdown::safe_external;
use crate::route;
use crate::sync::Shared;
use crate::view::idea_draft::{AutoSetting, DraftEditor};
use crate::view::load::{Loaded, load};
use crate::view::markdown::markdown_view;
use crate::view::measurement::{MeasurementIndex, MeasurementPanel};
use crate::view::parts::{
    BackLink, ColumnHeading, Loading, Notice, NoticeKind, PageHead, PageTitle,
};
use crate::view::small::{For, Memo, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::local_time;

/// サービスの処理が続いている間に、一覧を取り直す間隔。
const POLL_MS: i32 = 3_000;

/// 画面を切り替えても残す状態。書きかけの文と、送っている途中の操作があるので、画面の外で1つだけ持つ。
/// Idea ごとの値は、Idea の ID で引く。
#[derive(Clone, Copy)]
pub struct IdeasState {
    text: RwSignal<String>,
    send_key: StoredValue<SendKey>,
    saving: RwSignal<bool>,
    save_error: RwSignal<Option<String>>,
    /// 利用者が選び直した、これから保存する Idea の作成先（企画の ID と `owner/name`）。画面を
    /// 開いた企画の ID（全体の画面は空）で引く。選んだ企画が空なら作成先なし。
    destinations: RwSignal<BTreeMap<String, (String, String)>>,
    /// 画面で直した下書き。
    edits: RwSignal<BTreeMap<String, DraftEdit>>,
    /// 選んだ作成先（企画の ID と `owner/name`）。一覧を取り直しても残す。
    selected: RwSignal<BTreeMap<String, (String, String)>>,
    /// 要求を送っている途中の Idea。
    sending: RwSignal<BTreeSet<String>>,
    send_errors: RwSignal<BTreeMap<String, String>>,
    /// 増やすと一覧を取り直す。Idea の変化は出来事のストリームで届かない。
    reload: RwSignal<u32>,
    /// 一覧の探し方（#353）。画面を切り替えても残す。
    filter: RwSignal<IdeaFilter>,
    /// 本文を直している Idea と、書きかけの本文（#348）。一覧を取り直してカードを作り直しても残す。
    rewrites: RwSignal<BTreeMap<String, String>>,
}

impl IdeasState {
    pub fn new() -> Self {
        Self {
            text: RwSignal::new(String::new()),
            send_key: StoredValue::new(SendKey::default()),
            saving: RwSignal::new(false),
            save_error: RwSignal::new(None),
            destinations: RwSignal::new(BTreeMap::new()),
            edits: RwSignal::new(BTreeMap::new()),
            selected: RwSignal::new(BTreeMap::new()),
            sending: RwSignal::new(BTreeSet::new()),
            send_errors: RwSignal::new(BTreeMap::new()),
            reload: RwSignal::new(0),
            filter: RwSignal::new(IdeaFilter::default()),
            rewrites: RwSignal::new(BTreeMap::new()),
        }
    }

    fn reload(self) {
        self.reload.update(|n| *n += 1);
    }

    /// 欄の文を保存する。保存できたときだけ欄を空にする。
    fn save(self, choices: Memo<Vec<ProjectChoice>>, destination: (String, String)) {
        if self.saving.get_untracked() {
            return;
        }
        let (project, repo) = destination;
        let input = self
            .text
            .with_untracked(|raw| ideas::input_text(raw))
            .and_then(|text| {
                let target = choices.with_untracked(|c| ideas::input_target(c, &project, &repo))?;
                Ok((text, target))
            });
        let (text, target) = match input {
            Ok(input) => input,
            Err(reason) => {
                self.save_error.set(Some(reason));
                return;
            }
        };
        let Some(request) = self
            .send_key
            .try_update_value(|key| key.request(&text, target, client::new_key))
        else {
            return;
        };
        self.saving.set(true);
        self.save_error.set(None);
        spawn_local(async move {
            match client::create_idea(&request).await {
                Ok(_) => {
                    self.send_key.update_value(SendKey::saved);
                    self.text.set(String::new());
                }
                Err(error) => self
                    .save_error
                    .set(Some(format!("保存に失敗しました：{error}"))),
            }
            self.saving.set(false);
            self.reload();
        });
    }

    /// Idea を Issue にする。
    fn promote(self, id: IdeaId, request: PromoteIdeaRequest) {
        self.send(
            id,
            |id| async move { client::promote_idea(&id, &request).await },
        );
    }

    /// 下書きを作る（作り直す）。
    fn draft(self, id: IdeaId) {
        self.send(id, |id| async move { client::create_idea_draft(&id).await });
    }

    /// 本文を書き直す。できたら直す欄を閉じ、前の本文の下書きを直した分は捨てる（下書きは作り直しになる）。
    fn rewrite(self, id: IdeaId, text: String) {
        let key = id.0.clone();
        self.send_then(
            id,
            |id| async move { client::update_idea(&id, text).await },
            move || {
                self.rewrites.update(|all| {
                    all.remove(&key);
                });
                self.edits.update(|all| {
                    all.remove(&key);
                });
            },
        );
    }

    /// 一覧から消す。消せたら、その Idea について画面に持っている値も捨てる。
    fn delete(self, id: IdeaId) {
        let key = id.0.clone();
        self.send_then(
            id,
            |id| async move { client::delete_idea(&id).await },
            move || {
                self.rewrites.update(|all| {
                    all.remove(&key);
                });
                self.edits.update(|all| {
                    all.remove(&key);
                });
                self.selected.update(|all| {
                    all.remove(&key);
                });
            },
        );
    }

    /// Idea 1件への要求を送る。同じ Idea の要求を送っている間は、もう送らない。
    fn send<Fut>(self, id: IdeaId, call: impl FnOnce(IdeaId) -> Fut)
    where
        Fut: Future<Output = Result<Idea, ClientError>> + 'static,
    {
        self.send_then(id, call, || ());
    }

    /// [`Self::send`] に、うまくいったときにすることを足したもの。
    fn send_then<Fut>(
        self,
        id: IdeaId,
        call: impl FnOnce(IdeaId) -> Fut,
        on_ok: impl FnOnce() + 'static,
    ) where
        Fut: Future<Output = Result<Idea, ClientError>> + 'static,
    {
        if self.sending.with_untracked(|ids| ids.contains(&id.0)) {
            return;
        }
        self.sending.update(|ids| {
            ids.insert(id.0.clone());
        });
        self.send_errors.update(|errors| {
            errors.remove(&id.0);
        });
        let key = id.0.clone();
        let future = call(id);
        spawn_local(async move {
            match future.await {
                Ok(_) => on_ok(),
                Err(error) => self.send_errors.update(|errors| {
                    errors.insert(key.clone(), error.to_string());
                }),
            }
            self.sending.update(|ids| {
                ids.remove(&key);
            });
            self.reload();
        });
    }
}

#[component]
pub fn IdeasPage(
    shared: Shared,
    state: IdeasState,
    /// 画面を開いた企画。
    project: Option<ProjectId>,
    /// 一言の入力欄に焦点を置いて開く（`#/ideas/new`。ホーム画面のショートカットから開く）。
    #[prop(optional)]
    compose: bool,
) -> impl IntoView {
    let loaded = load(move || {
        state.reload.track();
        client::fetch_ideas()
    });
    // Idea の詳細の「計測の契約」の欄が使う一覧（#205）。
    MeasurementIndex::provide();
    let choices = memo(move |_| {
        shared.snapshot.with(|snapshot| {
            snapshot
                .as_ref()
                .map(|s| ideas::project_choices(&s.projects))
        })
    });

    let choices_or_empty = memo(move |_| choices.get().unwrap_or_default());
    poll_while_in_progress(loaded, state);
    let page = StoredValue::new(project.clone());
    // 企画の画面では、その企画を作成先にした Idea だけを出す。
    let shown = memo(move |_| {
        loaded.data.with(|list| {
            list.as_ref()
                .map(|list| page.with_value(|page| ideas::shown_ideas(&list.ideas, page.as_ref())))
        })
    });
    let name = memo(move |_| {
        page.with_value(|page| {
            let page = page.as_ref()?;
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| &p.id == page))
                    .map(|p| p.name.clone())
            })
        })
    });
    let head = match &project {
        Some(id) => {
            let back = route::works_href(id);
            view! {
                <PageHead>
                    <BackLink href=back label=Signal::derive(move || name.get().unwrap_or_default()) />
                    <PageTitle>{move || format!("{} の Idea", name.get().unwrap_or_default())}</PageTitle>
                </PageHead>
            }
            .into_any()
        }
        None => view! {
            <PageHead>
                <PageTitle>"Idea"</PageTitle>
            </PageHead>
        }
        .into_any(),
    };
    // 探し方で絞り込んで並べた一覧。
    let listed = memo(move |_| {
        shown.with(|s| {
            s.as_ref().map(|(shown, _)| {
                state
                    .filter
                    .with(|filter| ideas::filter_ideas(shown, filter))
            })
        })
    });
    let total = memo(move |_| shown.with(|s| s.as_ref().map_or(0, |(shown, _)| shown.len())));
    // 取れていなければ `None`、取れていれば空かどうか。取り直すたびに一覧を作り直さないように分ける。
    let empty = memo(move |_| listed.with(|s| s.as_ref().map(Vec::is_empty)));
    let hidden = memo(move |_| shown.with(|s| s.as_ref().map_or(0, |(_, hidden)| *hidden)));
    let narrowed = memo(move |_| state.filter.with(IdeaFilter::is_narrowed));
    let on_page = project.is_some();
    view! {
        {head}
        <IdeaInput shared=shared choices=choices_or_empty state=state page_project=project compose=compose />
        <ColumnHeading
            name="Idea"
            class="col-idea"
            count=Signal::derive(move || listed.with(|s| s.as_ref().map_or(0, Vec::len)))
        />
        {move || (total.get() > 0).then(|| view! {
            <IdeaFilterBar state=state choices=choices_or_empty on_page=on_page />
        })}
        {move || narrowed.get().then(|| view! {
            <p class="hint idea-filter-count">
                {move || format!("{} 件中 {} 件を表示しています。", total.get(), listed.with(|s| s.as_ref().map_or(0, Vec::len)))}
                <button type="button" class="idea-filter-clear" on:click=click_fn(move |_| state.filter.set(IdeaFilter::default()))>"条件を外す"</button>
            </p>
        })}
        {move || {
            choices
                .with(|c| c.as_ref().is_some_and(Vec::is_empty))
                .then(|| view! { <p class="weak">"Issue を作れる企画（リポジトリのある企画）がありません"</p> })
        }}
        {move || loaded.error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
        {move || match empty.get() {
            None => (loaded.error.get().is_none())
                .then(|| view! { <Loading /> })
                .into_any(),
            Some(true) if narrowed.get() => view! { <p class="weak">"条件に合う Idea はありません"</p> }.into_any(),
            Some(true) => view! { <p class="weak">"Idea はまだありません"</p> }.into_any(),
            Some(false) => view! {
                <ul class="cards" aria-label="Idea">
                    // 中身が変わった Idea だけを作り直し、ほかの欄の入力中の位置は残す。
                    <For
                        each=move || listed.get().unwrap_or_default()
                        key=|idea| (idea.id.0.clone(), format!("{idea:?}"))
                        children=move |idea| view! {
                            <IdeaCard idea=idea choices=choices_or_empty state=state page=page.get_value() />
                        }
                    />
                </ul>
            }
            .into_any(),
        }}
        {move || (hidden.get() > 0).then(|| view! {
            <p class="weak">
                {format!("ほかの企画と、作成先のない Idea が {} 件あります。", hidden.get())}
                <a href=route::IDEAS_HREF>"全体の Idea を開く"</a>
            </p>
        })}
    }
}

/// 下書きの作成や Issue の作成が続いている Idea がある間は、時間をおいて一覧を取り直す。
fn poll_while_in_progress(loaded: Loaded<IdeaList>, state: IdeasState) {
    let waiting = Rc::new(Cell::new(false));
    effect(move |_| {
        // 取り直しに失敗したときも続ける。
        loaded.error.track();
        let needed = loaded.data.with(|list| {
            list.as_ref()
                .is_some_and(|list| list.ideas.iter().any(idea_draft::in_progress))
        });
        if !needed || waiting.replace(true) {
            return;
        }
        let waiting = Rc::clone(&waiting);
        spawn_local(async move {
            client::sleep(POLL_MS).await;
            waiting.set(false);
            state.reload();
        });
    });
}

/// 一言の入力欄。作成先の企画は、選ばなくても保存できる。
///
/// `compose` のとき（ホーム画面のショートカットから開いたとき）は、欄を広めにして焦点を置く。
/// iOS は利用者が触れずに置いた焦点ではキーボードを出さないが、欄は画面のいちばん上にあるので、
/// 触れればすぐ書ける。音声入力は端末のキーボードのマイクに任せ（Deck では文字起こしをしない）、
/// 入った文は欄の中で直してから「保存」で残す（誤認識をそのまま残さない）。
#[component]
fn IdeaInput(
    shared: Shared,
    choices: Memo<Vec<ProjectChoice>>,
    state: IdeasState,
    page_project: Option<ProjectId>,
    compose: bool,
) -> impl IntoView {
    let area = NodeRef::<leptos::html::Textarea>::new();
    if compose {
        // 焦点は autofocus ではなくここで置く（autofocus は文書の最初の1回しか効かないため）。
        effect(move |_| {
            let Some(area) = area.try_get().flatten() else {
                return;
            };
            let _ = area.focus();
            // 書きかけの文が残っていれば、続きから書けるようにカーソルを末尾に置く。
            let end = u32::try_from(area.value().encode_utf16().count()).unwrap_or(u32::MAX);
            let _ = area.set_selection_range(end, end);
        });
    }
    let length = move || state.text.with(|raw| ideas::normalize(raw).chars().count());
    let page_key = page_project
        .as_ref()
        .map(|id| id.0.clone())
        .unwrap_or_default();
    let destination = memo({
        let page_key = page_key.clone();
        move |_| {
            state
                .destinations
                .with(|all| all.get(&page_key).cloned())
                .unwrap_or_else(|| {
                    choices.with(|c| ideas::default_destination(c, page_project.as_ref()))
                })
        }
    });
    let project = memo(move |_| destination.with(|(project, _)| project.clone()));
    let select = Callback::new(move |value| {
        state.destinations.update(|all| {
            all.insert(page_key.clone(), value);
        });
        state.save_error.set(None);
    });
    view! {
        <div class="cards">
            <section class="card post" aria-label="Idea を残す">
                <textarea
                    class="draft-text"
                    node_ref=area
                    rows=if compose { "5" } else { "3" }
                    aria-label="一言"
                    placeholder="思いついたことを一言で"
                    autofocus=compose
                    prop:value=move || state.text.get()
                    prop:readOnly=move || state.saving.get()
                    on:input=change_fn(move |ev| {
                        state.text.set(event_target_value(&ev));
                        state.save_error.set(None);
                    })
                ></textarea>
                // 指で触る端末だけに出す（幅では切り替えない。350-touch.css の (pointer: coarse) の側だけを使う）。
                <p class="hint idea-voice-hint">"キーボードのマイクで話して入れられます（保存する前に直せます）"</p>
                <div class="actions">
                    <DestinationSelect
                        choices=choices
                        selected=destination
                        empty="作成先：未選択（あとで選べます）"
                        disabled=state.saving
                        select=select
                    />
                    <button
                        type="button"
                        class="primary"
                        disabled=move || state.saving.get()
                        on:click=click_fn(move |_| state.save(choices, destination.get_untracked()))
                    >
                        {move || if state.saving.get() { "保存中…" } else { "保存" }}
                    </button>
                    <span class="hint">{move || format!("{} / {IDEA_TEXT_MAX_CHARS} 文字", length())}</span>
                </div>
                {move || {
                    let project = project.get();
                    (!project.is_empty()).then(|| view! {
                        <AutoSetting shared=shared project=ProjectId(project) />
                    })
                }}
                {move || state.save_error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
            </section>
        </div>
    }
}

/// 一覧の探し方の欄（#353）。語で探す・作成先の企画と状態で絞る・並べ方を変える。
/// 企画の画面ではその企画の Idea だけを出すので、企画の絞り込みは全体の画面にだけ出す。
#[component]
fn IdeaFilterBar(
    state: IdeasState,
    choices: Memo<Vec<ProjectChoice>>,
    on_page: bool,
) -> impl IntoView {
    let set = move |apply: &dyn Fn(&mut IdeaFilter)| state.filter.update(|filter| apply(filter));
    let project_select = (!on_page).then(|| {
        view! {
            <select
                aria-label="作成先で絞り込む"
                on:change=change_fn(move |ev| {
                    let value = event_target_value(&ev);
                    set(&|filter| filter.project.clone_from(&value));
                })
            >
                <option value="" selected=move || state.filter.with(|f| f.project.is_empty())>"すべての作成先"</option>
                <option value=ideas::NO_PROJECT selected=move || state.filter.with(|f| f.project == ideas::NO_PROJECT)>"作成先なし"</option>
                {move || {
                    choices
                        .get()
                        .into_iter()
                        .map(|choice| {
                            let value = choice.id.0.clone();
                            let chosen = state.filter.with_untracked(|f| f.project == value);
                            view! { <option value=value selected=chosen>{choice.name}</option> }
                        })
                        .collect_view()
                }}
            </select>
        }
    });
    view! {
        <div class="idea-filter" role="search" aria-label="Idea を探す">
            <input
                type="search"
                class="draft-text idea-filter-query"
                aria-label="Idea を語で探す"
                placeholder="語で探す（一言・下書きの題・#番号）"
                prop:value=move || state.filter.with(|f| f.query.clone())
                on:input=change_fn(move |ev| {
                    let value = event_target_value(&ev);
                    set(&|filter| filter.query.clone_from(&value));
                })
            />
            {project_select}
            <select
                aria-label="状態で絞り込む"
                on:change=change_fn(move |ev| {
                    let stage = StageFilter::from_value(&event_target_value(&ev));
                    set(&|filter| filter.stage = stage);
                })
            >
                {StageFilter::ALL
                    .into_iter()
                    .map(|stage| view! {
                        <option value=stage.value() selected=move || state.filter.with(|f| f.stage == stage)>{stage.label()}</option>
                    })
                    .collect_view()}
            </select>
            <select
                aria-label="並べ方"
                on:change=change_fn(move |ev| {
                    let oldest = event_target_value(&ev) == "oldest";
                    set(&|filter| filter.oldest_first = oldest);
                })
            >
                <option value="newest" selected=move || state.filter.with(|f| !f.oldest_first)>"新しい順"</option>
                <option value="oldest" selected=move || state.filter.with(|f| f.oldest_first)>"古い順"</option>
            </select>
        </div>
    }
}

/// 作成先の企画の選択欄。リポジトリが複数ある企画を選んだときだけ、リポジトリも選ぶ。
#[component]
fn DestinationSelect(
    choices: Memo<Vec<ProjectChoice>>,
    /// 選んでいる値（企画の ID と `owner/name`）。
    #[prop(into)]
    selected: Signal<(String, String)>,
    /// 企画を選んでいないときの選択肢の表示。
    empty: &'static str,
    #[prop(into)] disabled: Signal<bool>,
    select: Callback<(String, String)>,
) -> impl IntoView {
    let project_options = move || {
        choices
            .get()
            .into_iter()
            .map(|choice| {
                let value = choice.id.0.clone();
                let chosen = selected.with_untracked(|(project, _)| *project == value);
                view! { <option value=value selected=chosen>{choice.name}</option> }
            })
            .collect_view()
    };
    let repo_select = move || {
        let (project, chosen) = selected.get();
        let repos = choices.with(|choices| {
            choices
                .iter()
                .find(|c| c.id.0 == project)
                .map(|c| c.repos.clone())
        })?;
        (repos.len() > 1).then(|| {
            view! {
                <select
                    aria-label="リポジトリ"
                    disabled=move || disabled.get()
                    on:change=change_fn(move |ev| select.run((project.clone(), event_target_value(&ev))))
                >
                    <option value="">"リポジトリを選ぶ"</option>
                    {repos
                        .iter()
                        .map(|repo| {
                            let label = ideas::repo_label(repo);
                            view! { <option value=label.clone() selected={label == chosen}>{label.clone()}</option> }
                        })
                        .collect_view()}
                </select>
            }
        })
    };
    view! {
        <select
            aria-label="企画"
            disabled=move || disabled.get()
            on:change=change_fn(move |ev| select.run((event_target_value(&ev), String::new())))
        >
            <option value="">{empty}</option>
            {project_options}
        </select>
        {repo_select}
    }
}

#[component]
fn IdeaCard(
    idea: Idea,
    choices: Memo<Vec<ProjectChoice>>,
    state: IdeasState,
    /// 画面を開いた企画。作成先を選んでいない Idea の、Issue にする先と相談の既定にする。
    page: Option<ProjectId>,
) -> impl IntoView {
    let step = ideas::next_step(&idea);
    let label = ideas::state_label(idea.state);
    let done = idea.state == IdeaState::Promoted;
    let half_done = matches!(idea.state, IdeaState::Creating | IdeaState::ColumnPending);
    let issue = idea.issue.clone().map(|issue| {
        let repo = idea
            .target
            .as_ref()
            .map(|target| ideas::repo_label(&target.repo))
            .unwrap_or_default();
        view! {
            <p class="meta">
                <a href=safe_external(issue.url) target="_blank" rel="noopener">{format!("{repo}#{}", issue.number.0)}</a>
            </p>
        }
    });
    // 直近に押したときの失敗があればそれを、なければサービスに残っている失敗を出す。
    let failure = {
        let (id, saved) = (idea.id.0.clone(), idea.error.clone());
        // Issue にし終えた Idea でも、消すのに失敗したときは出す。
        move || {
            state
                .send_errors
                .with(|errors| errors.get(&id).cloned())
                .or_else(|| (!done).then(|| saved.clone()).flatten())
        }
    };
    let busy = memo({
        let id = idea.id.0.clone();
        move |_| state.sending.with(|ids| ids.contains(&id))
    });
    let action = match step {
        NextStep::Promote { resume } => {
            let drafting = (idea.draft == Some(IdeaDraft::Pending))
                .then(|| view! {
                    <p class="hint idea-drafting" role="status">
                        "保存しました。AI が Issue の下書きを作っています。できたらここに出ます（待たずに一言のまま Issue にもできます）。"
                    </p>
                });
            let draft_failure = match &idea.draft {
                Some(IdeaDraft::Failed(reason)) if idea.state == IdeaState::Saved => Some(
                    view! { <p class="notice notice-error">{format!("下書きを作れませんでした：{reason}")}</p> },
                ),
                _ => None,
            };
            let editor = idea_draft::usable_draft(&idea).cloned().map(|draft| {
                view! { <DraftEditor id=idea.id.0.clone() draft=draft edits=state.edits disabled=busy /> }
            });
            view! {
                {drafting}
                {draft_failure}
                {editor}
                <PromoteForm idea=idea.clone() resume=resume busy=busy choices=choices state=state page=page.clone() />
            }
            .into_any()
        }
        NextStep::PutInColumn(request) => {
            let id = idea.id.clone();
            view! {
                <p class="hint">"Issue はできています。Idea 列への追加が残っています。"</p>
                <div class="actions">
                    <button
                        type="button"
                        class="primary"
                        disabled=move || busy.get()
                        on:click=click_fn(move |_| state.promote(id.clone(), request.clone()))
                    >
                        {move || if busy.get() { "追加中…" } else { "Idea 列に追加し直す" }}
                    </button>
                </div>
            }
            .into_any()
        }
        NextStep::Nothing => ().into_any(),
    };
    let rewriting = memo({
        let id = idea.id.0.clone();
        move |_| state.rewrites.with(|all| all.contains_key(&id))
    });
    let confirming = RwSignal::new(false);
    let (idea_id, idea_state) = (idea.id.clone(), idea.state);
    view! {
        <li class="card post" data-idea=idea.id.0.clone()>
            <div class="idea-head">
                <p class="meta">
                    <span class="chip" class:chip-ok=done class:chip-attention=half_done>{label}</span>
                    " "
                    {local_time(idea.created_at)}
                </p>
                <div class="idea-tools">
                    <IdeaChat idea=idea.clone() choices=choices state=state page=page />
                    <IdeaEditButtons idea=idea.clone() state=state busy=busy rewriting=rewriting confirming=confirming />
                </div>
            </div>
            {
                let (id, text) = (idea.id.clone(), idea.text.clone());
                move || if rewriting.get() {
                    view! { <IdeaRewrite id=id.clone() current=text.clone() state=state busy=busy /> }.into_any()
                } else {
                    view! { <IdeaBody text=text.clone() /> }.into_any()
                }
            }
            {move || confirming.get().then(|| {
                let id = idea_id.clone();
                view! {
                    <div class="idea-delete-confirm" role="group" aria-label="Idea を消す">
                        <p class="hint">{ideas::delete_note(idea_state)}</p>
                        <div class="actions">
                            <button
                                type="button"
                                disabled=move || busy.get()
                                on:click=click_fn(move |_| {
                                    confirming.set(false);
                                    state.delete(id.clone());
                                })
                            >
                                "消す"
                            </button>
                            <button type="button" on:click=click_fn(move |_| confirming.set(false))>"やめる"</button>
                        </div>
                    </div>
                }
            })}
            {issue}
            <MeasurementPanel target=MeasurementTarget::Idea(idea.id.clone()) />
            // 本文を直している間は、前の本文で Issue にしないように、Issue にする欄を隠す。
            <div class="idea-action" hidden=move || rewriting.get()>{action}</div>
            {move || failure().map(|message| view! { <Notice kind=NoticeKind::Error>{format!("失敗しました：{message}")}</Notice> })}
        </li>
    }
}

/// Idea の本文。Markdown として描き（#288）、長いものは先頭だけを出して「全文を見る」で広げる。
#[component]
fn IdeaBody(text: String) -> impl IntoView {
    let long = ideas::long_text(&text);
    let open = RwSignal::new(false);
    view! {
        <div class="body idea-body" class:idea-body-folded=move || long && !open.get()>
            {markdown_view(&text)}
        </div>
        {long.then(|| view! {
            <button
                type="button"
                class="idea-body-toggle"
                aria-expanded=move || open.get().to_string()
                on:click=click_fn(move |_| open.update(|o| *o = !*o))
            >
                {move || if open.get() { "たたむ" } else { "全文を見る" }}
            </button>
        })}
    }
}

/// 本文を直すボタンと、消すボタン（#348）。消すのは、カードの中の確かめを通してから。
#[component]
fn IdeaEditButtons(
    idea: Idea,
    state: IdeasState,
    busy: Memo<bool>,
    rewriting: Memo<bool>,
    confirming: RwSignal<bool>,
) -> impl IntoView {
    let edit = ideas::can_edit(idea.state).then(|| {
        let (id, text) = (idea.id.0.clone(), idea.text.clone());
        view! {
            <button
                type="button"
                class="idea-edit"
                title="一言を書き直します。保存すると、下書きは作り直しになります"
                disabled=move || busy.get() || rewriting.get()
                on:click=click_fn(move |_| {
                    confirming.set(false);
                    state.rewrites.update(|all| {
                        all.insert(id.clone(), text.clone());
                    });
                })
            >
                "直す"
            </button>
        }
    });
    let delete = ideas::can_delete(idea.state).then(|| {
        view! {
            <button
                type="button"
                class="idea-delete"
                title="この Idea を一覧から消します。押すと確かめます"
                disabled=move || busy.get() || confirming.get()
                on:click=click_fn(move |_| confirming.set(true))
            >
                "消す"
            </button>
        }
    });
    view! { {edit} {delete} }
}

/// 本文を書き直す欄。書きかけの本文は [`IdeasState::rewrites`] に置き、一覧を取り直しても残す。
#[component]
fn IdeaRewrite(id: IdeaId, current: String, state: IdeasState, busy: Memo<bool>) -> impl IntoView {
    let key = StoredValue::new(id.0.clone());
    let error = RwSignal::new(None::<String>);
    let text = move || {
        key.with_value(|key| {
            state
                .rewrites
                .with(|all| all.get(key).cloned().unwrap_or_default())
        })
    };
    let close = move || {
        key.with_value(|key| {
            state.rewrites.update(|all| {
                all.remove(key);
            });
        });
    };
    let save = {
        let id = id.clone();
        move |_| {
            let raw = text();
            match ideas::edited_text(&raw, &current) {
                Ok(Some(new_text)) => {
                    error.set(None);
                    state.rewrite(id.clone(), new_text);
                }
                Ok(None) => close(),
                Err(reason) => error.set(Some(reason)),
            }
        }
    };
    view! {
        <div class="idea-rewrite">
            <textarea
                class="draft-text"
                aria-label="Idea の一言"
                prop:value=text
                on:input=change_fn(move |ev| {
                    let value = event_target_value(&ev);
                    key.with_value(|key| {
                        state.rewrites.update(|all| {
                            all.insert(key.clone(), value);
                        });
                    });
                })
            ></textarea>
            <p class="hint">"保存すると、AI が下書きを作り直します。自動で Issue にする企画でも、作り直した下書きは自動では Issue にしません。"</p>
            {move || error.get().map(|reason| view! { <p class="notice notice-error">{reason}</p> })}
            <div class="actions">
                <button type="button" class="primary" disabled=move || busy.get() on:click=click_fn(save)>
                    {move || if busy.get() { "保存中…" } else { "直した一言を保存" }}
                </button>
                <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| close())>"やめる"</button>
            </div>
        </div>
    }
}

/// 作成先を選んで Issue にする欄。下書きがあれば、下書きか一言のままかを選ぶ。
#[component]
fn PromoteForm(
    idea: Idea,
    resume: bool,
    busy: Memo<bool>,
    choices: Memo<Vec<ProjectChoice>>,
    state: IdeasState,
    page: Option<ProjectId>,
) -> impl IntoView {
    let id = idea.id.clone();
    let idea_value = StoredValue::new(idea.clone());
    let selected = memo({
        let id = id.0.clone();
        move |_| {
            state
                .selected
                .with(|all| all.get(&id).cloned())
                .unwrap_or_else(|| {
                    idea_value.with_value(|idea| {
                        choices.with(|c| ideas::promote_default(idea, c, page.as_ref()))
                    })
                })
        }
    });
    let request = memo(move |_| {
        let (project, repo) = selected.get();
        choices.with(|choices| ideas::promote_request(choices, &project, &repo))
    });
    let blocked = move || busy.get() || request.with(Option::is_none);
    // 押せない理由は、ホバーしなくても読めるようにボタンの下に出す（#349）。
    let reason = memo(move |_| {
        let (project, repo) = selected.get();
        choices.with(|choices| ideas::blocked_reason(choices, &project, &repo))
    });
    let select = {
        let id = id.0.clone();
        Callback::new(move |value| {
            state.selected.update(|all| {
                all.insert(id.clone(), value);
            });
        })
    };
    let with_draft = idea_draft::usable_draft(&idea).cloned().map(|draft| {
        let id = id.clone();
        view! {
            <button
                type="button"
                class="primary"
                disabled=blocked
                on:click=click_fn(move |_| {
                    if let Some(mut request) = request.get_untracked() {
                        request.content = Some(
                            state.edits.with_untracked(|all| idea_draft::shown_text(&draft, all.get(&id.0))),
                        );
                        state.promote(id.clone(), request);
                    }
                })
            >
                {move || if busy.get() { "送信中…" } else { "下書きで Issue にする" }}
            </button>
        }
    });
    // 下書きがあるときと、作成中か失敗したときは、一言のまま作ることが分かる名前にする。
    let as_is_label = match idea.draft {
        Some(_) => "一言のまま Issue にする",
        None => "Issue にする",
    };
    let as_is_class = match with_draft {
        Some(_) => "",
        None => "primary",
    };
    let promote_id = id.clone();
    let draft_button = idea_draft::can_draft(&idea).then(|| {
        let id = id.clone();
        let label = match idea.draft {
            Some(_) => "下書きを作り直す",
            None => "下書きを作る",
        };
        view! {
            <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| state.draft(id.clone()))>
                {label}
            </button>
        }
    });
    view! {
        {resume.then(|| view! {
            <p class="hint">"前の作成の結果が分かっていません。もう一度押すと、作成済みの Issue があれば引き継ぎます。"</p>
        })}
        <div class="actions">
            <DestinationSelect choices=choices selected=selected empty="企画を選ぶ" disabled=busy select=select />
            {with_draft}
            <button
                type="button"
                class=as_is_class
                disabled=blocked
                on:click=click_fn(move |_| {
                    if let Some(request) = request.get_untracked() {
                        state.promote(promote_id.clone(), request);
                    }
                })
            >
                {move || if busy.get() { "送信中…" } else { as_is_label }}
            </button>
            {draft_button}
        </div>
        {move || reason.get().map(|reason| view! { <p class="hint idea-blocked">{reason}</p> })}
    }
}

/// Idea について相談する会話（会話用のセッション）を開くボタン。押すと会話の画面に移る。
#[component]
fn IdeaChat(
    idea: Idea,
    choices: Memo<Vec<ProjectChoice>>,
    state: IdeasState,
    page: Option<ProjectId>,
) -> impl IntoView {
    let idea = StoredValue::new(idea);
    // Issue にする欄で選んでいる企画（選び直していなければ、その欄の既定）。
    let project = memo(move |_| {
        let selected = idea.with_value(|idea| {
            state
                .selected
                .with(|all| all.get(&idea.id.0).map(|(project, _)| project.clone()))
                .unwrap_or_else(|| {
                    choices.with(|c| ideas::promote_default(idea, c, page.as_ref()).0)
                })
        });
        idea.with_value(|idea| ideas::chat_project(idea, Some(&selected)))
    });
    let opening = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let open = move |_| {
        let Some(project) = project.get_untracked() else {
            return;
        };
        if opening.get_untracked() {
            return;
        }
        let request = idea.with_value(|idea| ideas::chat_request(idea, &project));
        opening.set(true);
        error.set(None);
        spawn_local(async move {
            match client::start_session(&request).await {
                Ok(response) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window
                            .location()
                            .set_hash(&route::session_href(&response.session.id));
                    }
                }
                Err(failure) => {
                    error.try_set(Some(format!("相談を始められません：{failure}")));
                }
            }
            opening.try_set(false);
        });
    };
    let title = move || {
        if project.with(Option::is_none) {
            "企画を選ぶと相談できます"
        } else {
            "会話の画面に移り、この Idea について AI と相談します。リポジトリは書き換えません"
        }
    };
    view! {
        <button
            type="button"
            class="idea-chat"
            title=title
            disabled=move || opening.get() || project.with(Option::is_none)
            on:click=click_fn(open)
        >
            // 押すと何が起きるか分かる名前にする（#318）。会話の画面に移る。
            {move || if opening.get() { "会話を開いています…" } else { "AI と会話で相談" }}
        </button>
        {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
    }
}
