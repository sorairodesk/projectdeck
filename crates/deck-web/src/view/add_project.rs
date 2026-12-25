//! 画面から企画を足す・外す（#419）。足す画面（`#/new-project`）、企画の画面の上の帯、企画の設定の外すところ。

use deck_api::{ProjectCheck, ProjectId, ProjectRegistry};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::add_project::{self as rules, AddForm, Removal};
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{
    BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle,
};
use crate::view::small::{Show, change_fn, click_fn, memo, spawn_local};

/// 足した企画が画面のスナップショットに届くのを待つ、1回の長さと回数。届かなくても移る。
const ARRIVE_STEP_MS: i32 = 200;
const ARRIVE_STEPS: u32 = 25;
/// 「足しました」を見せて、読み上げが読み始めるまで待つ長さ。
const SAY_MS: i32 = 1_500;

/// 送っているもの。終わるまで次を送らない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doing {
    Checking,
    Adding,
}

#[derive(Clone, Copy)]
struct Adding {
    form: RwSignal<AddForm>,
    doing: RwSignal<Option<Doing>>,
    /// 読み上げに出す、済んだこと。
    said: RwSignal<String>,
    check_error: RwSignal<Option<String>>,
    add_error: RwSignal<Option<String>>,
}

impl Adding {
    fn begin(self, doing: Doing) -> bool {
        if self.doing.get_untracked().is_some() {
            return false;
        }
        self.doing.set(Some(doing));
        self.said.set(String::new());
        self.check_error.set(None);
        self.add_error.set(None);
        true
    }

    fn check(self) {
        let asked = self.form.with_untracked(|f| f.repo.trim().to_owned());
        if asked.is_empty() || !self.begin(Doing::Checking) {
            return;
        }
        spawn_local(async move {
            let result = client::check_project(asked.clone()).await;
            // 待っている間に画面を離れたら終わる。
            if self.doing.try_set(None).is_some() {
                return;
            }
            match result {
                Ok(result) => {
                    let said = rules::check_said(&result);
                    self.form.update(|f| f.put_check(asked, result));
                    // 待っている間にリポジトリを書き換えていたら、出す結果がない。
                    if self.form.with_untracked(|f| f.current().is_some()) {
                        self.said.set(said);
                    }
                }
                Err(failure) => {
                    (self.check_error).set(Some(format!("確かめられませんでした：{failure}")));
                }
            }
        });
    }

    fn add(self, shared: Shared) {
        let Ok(request) = self.form.with_untracked(AddForm::request) else {
            return;
        };
        if !self.begin(Doing::Adding) {
            return;
        }
        spawn_local(async move {
            if let Err(failure) = client::add_project(&request).await {
                (self.add_error).try_set(Some(rules::failed(&failure)));
                self.doing.try_set(None);
                return;
            }
            self.said
                .try_set("足しました。企画の画面へ移ります。".into());
            client::sleep(SAY_MS).await;
            // 足した企画は出来事で届く。先に移ると「この企画は見つかりません」が一瞬出る。
            for _ in 0..ARRIVE_STEPS {
                let arrived = shared.snapshot.try_with_untracked(|s| {
                    (s.iter().flat_map(|s| &s.projects)).any(|p| p.id == request.id && p.active)
                });
                if arrived != Some(false) {
                    break;
                }
                client::sleep(ARRIVE_STEP_MS).await;
            }
            // 待っている間に別の画面へ移っていたら、引き戻さない。
            if self.doing.try_set(None).is_none() {
                go(&route::works_href(&request.id));
            }
        });
    }
}

fn go(href: &str) {
    let _ = web_sys::window().map(|w| w.location().set_hash(href));
}

/// 企画を足す画面。
#[component]
pub fn AddProjectPage(shared: Shared) -> impl IntoView {
    let again = RwSignal::new(0_u32);
    let registry = load(move || {
        again.track();
        client::fetch_project_registry()
    });
    let adding = Adding {
        form: RwSignal::new(AddForm::default()),
        doing: RwSignal::new(None),
        said: RwSignal::new(String::new()),
        check_error: RwSignal::new(None),
        add_error: RwSignal::new(None),
    };
    let form = adding.form;
    let ready = memo(move |_| registry.data.with(Option::is_some));
    let closed = memo(move |_| registry.data.with(|r| r.as_ref().and_then(rules::closed)));
    let usable = memo(move |_| ready.get() && closed.with(Option::is_none));
    let no_repo = memo(move |_| form.with(|f| f.repo.trim().is_empty()));
    let blocked = memo(move |_| form.with(|f| f.request().err()));
    let current = memo(move |_| form.with(|f| f.current().cloned()));
    let addable = memo(move |_| {
        current.with(|c| {
            c.as_ref()
                .is_some_and(|c| c.refusals.is_empty() && c.suggested.is_some())
        })
    });
    let locked = memo(move |_| form.with(AddForm::id_locked));
    let doing = adding.doing;
    view! {
        <PageHead>
            <BackLink href=route::HOME_HREF.to_owned() label="Deck".to_owned() />
            <PageTitle>"企画を足す"</PageTitle>
        </PageHead>
        <p class="hint">
            "GitHub のリポジトリ1つを、Deck の企画にします。設定のファイルは書き換えません。"
        </p>
        {move || registry.error.get().filter(|_| !ready.get()).map(|why| view! {
            <Notice kind=NoticeKind::Error>{format!("いま企画を足せるか分かりません：{why}")}</Notice>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| again.update(|n| *n += 1))>"取り直す"</button>
            </div>
        })}
        {move || closed.get().map(|why| view! {
            <Notice kind=NoticeKind::Warn>{format!("いまは企画を足せません：{why}")}</Notice>
        })}
        <form
            class="card add-project"
            aria-label="リポジトリを確かめる"
            data-ui="add-project-check"
            on:submit=move |ev| {
                ev.prevent_default();
                if usable.get_untracked() {
                    adding.check();
                }
            }
        >
            <SectionTitle>"1. リポジトリ"</SectionTitle>
            <label class="add-project-field">
                <span>"リポジトリ（owner/name か GitHub の URL）"</span>
                <input
                    type="text"
                    class="draft-text"
                    autocomplete="off"
                    autocapitalize="none"
                    spellcheck="false"
                    placeholder="owner/name"
                    prop:value=move || form.with(|f| f.repo.clone())
                    on:input=change_fn(move |ev| {
                        let value = event_target_value(&ev);
                        form.update(|f| f.repo = value);
                        // 前の文の「足せます」を、違うリポジトリの横に残さない。
                        adding.said.set(String::new());
                    })
                />
            </label>
            <div class="actions">
                <button type="submit" disabled=move || !usable.get() || no_repo.get()>
                    {move || match doing.get() {
                        Some(Doing::Checking) => "確かめています…",
                        _ => "確かめる",
                    }}
                </button>
            </div>
            {move || adding.check_error.get().map(|why| view! {
                <Notice kind=NoticeKind::Error>{why}</Notice>
            })}
        </form>
        // 確かめ終わったことと、足せたことの読み上げ。中身が変わっても消えない場所に置く。
        <p class="hint add-project-said" role="status" data-ui="add-project-said">{move || adding.said.get()}</p>
        {move || current.get().map(|check| check_view(&check))}
        <form
            class="card add-project"
            aria-label="企画を足す"
            data-ui="add-project-form"
            on:submit=move |ev| {
                ev.prevent_default();
                if usable.get_untracked() {
                    adding.add(shared);
                }
            }
        >
            <SectionTitle>"3. 足す"</SectionTitle>
            <Show when=move || addable.get()>
                <label class="add-project-field">
                    <span>"企画の名前"</span>
                    <input
                        type="text"
                        class="draft-text"
                        autocomplete="off"
                        prop:value=move || form.with(|f| f.name.clone())
                        on:input=change_fn(move |ev| {
                            let value = event_target_value(&ev);
                            form.update(|f| f.name = value);
                        })
                    />
                </label>
                <label class="add-project-field">
                    <span>"ID（後から変えられません）"</span>
                    <input
                        type="text"
                        class="draft-text"
                        autocomplete="off"
                        autocapitalize="none"
                        spellcheck="false"
                        readonly=move || locked.get()
                        prop:value=move || form.with(|f| f.id.clone())
                        on:input=change_fn(move |ev| {
                            let value = event_target_value(&ev);
                            form.update(|f| f.id = value);
                        })
                    />
                    <span class="hint">
                        {move || if locked.get() {
                            "前にあった企画の続きになるので、ID は変えられません。Track も書類も前のまま使えます。"
                        } else {
                            "英小文字・数字・- で書きます。画面の URL と記録に使います。"
                        }}
                    </span>
                </label>
            </Show>
            <p class="notice">
                "このリポジトリの中身を、作業の会話が動かします。中身を信頼できるリポジトリだけを足してください。"
            </p>
            <p class="hint">"手元の clone がないうちは、看板・Idea・会話だけを使えます。"</p>
            {move || adding.add_error.get().map(|why| view! {
                <Notice kind=NoticeKind::Error>{why}</Notice>
            })}
            <div class="actions">
                <button
                    type="submit"
                    class="primary"
                    disabled=move || !usable.get() || blocked.with(Option::is_some)
                    aria-describedby="add-project-blocked"
                >
                    {move || match doing.get() {
                        Some(Doing::Adding) => "足しています…",
                        _ => "企画を足す",
                    }}
                </button>
            </div>
            <p id="add-project-blocked" class="hint">{move || blocked.get()}</p>
        </form>
    }
}

/// 確かめた結果。
fn check_view(check: &ProjectCheck) -> AnyView {
    let row = |name: &'static str, value: String| {
        view! { <div><dt>{name}</dt><dd>{value}</dd></div> }
    };
    let found = check.found.as_ref().map(|found| {
        view! {
            {row("リポジトリ", format!("{}/{}", found.repo.owner, found.repo.name))}
            {row("公開か", rules::visibility(found).into())}
            {found.default_branch.clone().map(|branch| row("既定の枝", branch))}
            {found.size_kib.map(|kib| row("大きさ", rules::size_text(kib)))}
        }
    });
    let refusals = check.refusals.clone();
    // サービスはわけを添えるが、おすすめがないだけの返事でも、行き止まりにしない。
    let unknown = (refusals.is_empty() && check.suggested.is_none())
        .then_some("足す ID を決められませんでした。もう一度確かめてください。");
    let warnings = check.warnings.clone();
    view! {
        <section class="card add-project" aria-label="確かめた結果" data-ui="add-project-result">
            <SectionTitle>"2. 確かめた結果"</SectionTitle>
            <dl class="add-project-facts">
                {row("読む名義", check.login.clone())}
                {found}
            </dl>
            {(!refusals.is_empty() || unknown.is_some()).then(|| view! {
                <div class="notice notice-error" data-ui="add-project-refusals">
                    <p>"このリポジトリは足せません"</p>
                    <ul>
                        {refusals.into_iter().map(|why| view! { <li>{why}</li> }).collect_view()}
                        {unknown.map(|why| view! { <li>{why}</li> })}
                    </ul>
                </div>
            })}
            {(!warnings.is_empty()).then(|| view! {
                <div class="notice notice-amber" data-ui="add-project-warnings">
                    <p>"足す前に読んでください"</p>
                    <ul>{warnings.into_iter().map(|why| view! { <li>{why}</li> }).collect_view()}</ul>
                </div>
            })}
        </section>
    }
    .into_any()
}

/// 企画の画面の上に出す帯：足したばかりの読み込み中と、作業を始められない企画の説明。
#[component]
pub fn AddedProjectBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let registry = load(client::fetch_project_registry);
    let minute = minute::current(shared.clock_skew);
    let band = memo(move |_| {
        let now = minute.get();
        registry.data.with(|registry| {
            shared.snapshot.with(|snapshot| {
                rules::added_band(registry.as_ref()?, snapshot.as_ref()?, &project, now)
            })
        })
    });
    let loading = memo(move |_| band.with(|b| b.is_some_and(|b| b.loading)));
    let board_only = memo(move |_| band.with(|b| b.is_some_and(|b| b.board_only)));
    view! {
        <Show when=move || loading.get()>
            <p class="notice" role="status" data-ui="project-loading-issues">
                "Issue を読み込んでいます（長くて約3分）"
            </p>
        </Show>
        <Show when=move || board_only.get()>
            <p class="notice" data-ui="project-board-only">{rules::BOARD_ONLY}</p>
        </Show>
    }
}

/// 描き直したあとで、「この企画を外す」の中の焦点を移す。返事を待つ間にほかの欄へ移っていたら、奪わない。
fn focus(selector: &'static str) {
    request_animation_frame(move || {
        let away = document().active_element().is_some_and(|at| {
            let inside = at.closest("body, [data-ui=remove-project-panel]");
            inside
                .ok()
                .flatten()
                .is_none_or(|own| own.tag_name() == "BODY" && at.tag_name() != "BODY")
        });
        if away {
            return;
        }
        let found = document().query_selector(selector).ok().flatten();
        if let Some(element) = found.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = element.focus();
        }
    });
}

/// 企画の設定の一番下の「この企画を外す」。
#[component]
pub fn RemoveProjectPanel(project: ProjectId) -> impl IntoView {
    let registry = load(client::fetch_project_registry);
    let project = StoredValue::new(project);
    let confirming = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let done = RwSignal::new(false);
    // 押したボタンは消えるので、次に押すものへ焦点を移す。
    let ask = move |asking: bool| {
        confirming.set(asking);
        focus(if asking {
            "[data-ui=remove-project-confirm]"
        } else {
            "[data-ui=remove-project]"
        });
    };
    let removal = memo(move |_| {
        let of = |r: &ProjectRegistry| project.with_value(|id| rules::removal(r, id));
        registry.data.with(|r| r.as_ref().map(of))
    });
    let remove = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = client::remove_project(project.get_value()).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(list) => {
                    done.set(true);
                    confirming.set(false);
                    registry.data.set(Some(list));
                    focus("[data-ui=remove-project-panel] > summary");
                }
                Err(failure) => {
                    error.set(Some(rules::failed(&failure)));
                    ask(false);
                }
            }
        });
    };
    let body = move || {
        match removal.get() {
        None => match registry.error.get() {
            Some(why) => {
                view! { <p class="hint">{format!("この企画を外せるか分かりません：{why}")}</p> }
                    .into_any()
            }
            None => view! { <Loading /> }.into_any(),
        },
        Some(Removal::Config { also_added }) => view! {
            <p class="hint">
                "この企画は、サービスの設定のファイル（config.json）に書いてあります。外すには、設定のファイルから消して、サービスを起動し直します。"
                {also_added.then_some("画面から足した記録もあるので、起動し直しても企画が残っていたら、ここでもう一度外します。")}
            </p>
        }
        .into_any(),
        Some(Removal::Neither) => view! {
            <p class="hint">"この企画は、画面から足したものではないので、ここでは外せません。"</p>
        }
        .into_any(),
        Some(Removal::Removed) => view! {
            <p class="hint">
                "この企画は外してあります。同じリポジトリを"
                <a href=route::NEW_PROJECT_HREF>"企画を足す画面"</a>
                "で足し直すと、続きになります。設定のファイルの企画が同じリポジトリを使っている間は、足し直せません。"
            </p>
        }
        .into_any(),
        Some(Removal::Closed(why)) => view! {
            <Notice kind=NoticeKind::Warn>{format!("いまは外せません：{why}")}</Notice>
            <div class="actions"><button type="button" disabled=true>"この企画を外す"</button></div>
        }
        .into_any(),
        Some(open @ (Removal::Open | Removal::Unused(_))) => view! {
            {match open {
                Removal::Unused(why) => Some(view! { <p class="hint">{format!("画面から足した企画ですが、いまは使っていません：{why}")}</p> }),
                _ => None,
            }}
            <ul class="hint add-project-notes">
                <li>"止まるもの：Issue と PR の取得、bot と会話への知らせ、新しい作業の開始。順番待ちの開始は取り下げます。"</li>
                <li>"残るもの：Track、書類、会話、手元の clone、GitHub のリポジトリ。"</li>
                <li>"同じリポジトリを足し直すと、続きになります。"</li>
            </ul>
            <div class="actions">
                <Show
                    when=move || confirming.get()
                    fallback=move || view! {
                        <button type="button" data-ui="remove-project" on:click=click_fn(move |_| {
                            error.set(None);
                            ask(true);
                        })>
                            "この企画を外す"
                        </button>
                    }
                >
                    <button
                        type="button"
                        class="danger"
                        data-ui="remove-project-confirm"
                        // ダブルクリックの2つ目と、Enter の押し続けは、確かめを読んでいないので数えない。
                        on:keydown=move |ev| if ev.repeat() { ev.prevent_default() }
                        on:click=click_fn(move |ev| if ev.detail() <= 1 { remove() })
                    >
                        {move || if busy.get() { "外しています…" } else { "もう一度押すと外します" }}
                    </button>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| ask(false))>"やめる"</button>
                </Show>
            </div>
        }
        .into_any(),
    }
    };
    view! {
        <details class="fold remove-project" data-ui="remove-project-panel">
            <summary>"この企画を外す"</summary>
            <div class="add-project">
                <p class="add-project-said" role="status">{move || done.get().then_some("外しました。")}</p>
                {body}
                {move || error.get().map(|why| view! { <Notice kind=NoticeKind::Error>{why}</Notice> })}
            </div>
        </details>
    }
}

/// 企画の設定に出す、企画の増やし方（#345・#419）。
#[component]
pub fn AddProjectHint() -> impl IntoView {
    view! {
        <p class="weak" data-ui="add-project">
            "ほかのリポジトリも企画にするときは、"
            <a href=route::NEW_PROJECT_HREF>"企画を足す画面"</a>
            "を開きます。"
        </p>
        <details class="fold">
            <summary>"設定のファイルで企画を足す書き方"</summary>
            <p class="hint">
                "2つ以上のリポジトリや GitHub Project の看板を使う企画と、手元の clone の場所を決める企画は、サービスの設定のファイル（config.json）の projects に1件足して、サービスを起動し直します。"
            </p>
            <pre class="add-project-sample"><code>{ADD_PROJECT_SAMPLE}</code></pre>
            <p class="hint">
                "id は英数字と - _ . で書きます。GitHub Project の看板を使う企画は、board（owner と number）も足します。ほかの項目は、リポジトリ直下の config.example.json が見本です。"
            </p>
        </details>
    }
}

/// [`AddProjectHint`] に出す、projects に足す1件の見本。
const ADD_PROJECT_SAMPLE: &str = r#"{
  "id": "my-project",
  "name": "企画の名前",
  "column": "todo",
  "repos": [{ "owner": "リポジトリの持ち主", "name": "リポジトリの名前" }]
}"#;
