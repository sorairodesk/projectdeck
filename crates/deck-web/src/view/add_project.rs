//! 画面から企画を足す・外す（#419）。足す画面（`#/new-project`）、企画の画面の上の帯、企画の設定の
//! 起点の枝と clone の場所と、外すところ。

use deck_api::{ProjectCheck, ProjectId, ProjectRegistry};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::add_project::{self as rules, AddForm, CloneBand, Removal};
use crate::route;
use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{
    BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle,
};
use crate::view::small::{Show, change_fn, click_fn, memo, spawn_local};
use crate::{browser, client};

/// 足した企画が画面のスナップショットに届くのを待つ、1回の長さと回数。届かなくても移る。
const ARRIVE_STEP_MS: i32 = 200;
const ARRIVE_STEPS: u32 = 25;
/// 「足しました」を見せて、読み上げが読み始めるまで待つ長さ。
const SAY_MS: i32 = 1_500;

/// 手元の clone を用意している間に、様子を取り直す間隔。後ろは「通信量を抑える」のとき。
const CLONE_POLL_MS: (i32, i32) = (10_000, 60_000);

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
        let (asked, base) =
            (self.form).with_untracked(|f| (f.repo.trim().to_owned(), f.base.trim().to_owned()));
        if asked.is_empty() || !self.begin(Doing::Checking) {
            return;
        }
        spawn_local(async move {
            let result = client::check_project(asked.clone(), typed(&base)).await;
            // 待っている間に画面を離れたら終わる。
            if self.doing.try_set(None).is_some() {
                return;
            }
            match result {
                Ok(result) => {
                    let said = rules::check_said(&result);
                    self.form.update(|f| f.put_check(asked, base, result));
                    // 待っている間にリポジトリか枝を書き換えていたら、出す結果がない。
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
            // 使っていない印は出来事では消えない。
            let id = request.id.clone();
            shared.snapshot.try_update(|s| {
                if let Some(s) = s {
                    s.idle_projects.retain(|idle| idle.project != id);
                }
            });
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

/// 利用者が入れた枝。空なら送らない。
fn typed(base: &str) -> Option<String> {
    let base = base.trim();
    (!base.is_empty()).then(|| base.to_owned())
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
    // 枝を書き換えている間も、確かめたリポジトリの既定の枝を見せておく。
    let default_branch = memo(move |_| {
        form.with(|f| {
            let checked = f.checked.as_ref().filter(|c| c.asked == f.repo.trim());
            checked.and_then(|c| c.result.found.as_ref()?.default_branch.clone())
        })
    });
    let size = memo(move |_| current.with(|c| c.as_ref().and_then(|c| c.found.as_ref()?.size_kib)));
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
            {base_field(
                move || form.with(|f| f.base.clone()),
                move |value| {
                    form.update(|f| f.base = value);
                    adding.said.set(String::new());
                },
                move || default_branch.get(),
            )}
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
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || form.with(|f| f.clone)
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            form.update(|f| f.clone = on);
                        })
                    />
                    "作業もできるようにする（サービスの PC に手元の clone を用意する）"
                </label>
                <p class="hint">
                    {move || if form.with(|f| f.clone) {
                        let size = size.get().map(|kib| format!("大きさの目安は{} です。", rules::size_text(kib)));
                        format!("{}用意が終わると、作業を始められます。", size.unwrap_or_default())
                    } else {
                        "看板・Idea・会話だけの企画になります。手元の clone は、あとから企画の画面で用意できます。".into()
                    }}
                </p>
            </Show>
            <p class="notice">
                "このリポジトリの中身を、作業の会話が動かします。中身を信頼できるリポジトリだけを足してください。"
            </p>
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

/// 折りたたみの「起点の枝を変える」。
fn base_field(
    value: impl Fn() -> String + Send + Sync + 'static,
    put: impl Fn(String) + 'static,
    default_branch: impl Fn() -> Option<String> + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <details class="fold add-project-base" data-ui="add-project-base">
            <summary>"起点の枝を変える"</summary>
            <label class="add-project-field">
                <span>"起点の枝（空なら GitHub の既定の枝）"</span>
                <input
                    type="text"
                    class="draft-text"
                    autocomplete="off"
                    autocapitalize="none"
                    spellcheck="false"
                    placeholder=default_branch
                    prop:value=value
                    on:input=change_fn(move |ev| put(event_target_value(&ev)))
                />
                <span class="hint">
                    "作業をこの枝から始め、PR もこの枝に向けます。決めたあとに変えるには、企画を外して足し直します。"
                    {rules::OFF_DEFAULT}
                </span>
            </label>
        </details>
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
                {check.base.clone().map(|base| row("起点の枝", base))}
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

/// 企画の画面の上に出す帯：足したばかりの読み込み中と、手元の clone の様子。
#[component]
pub fn AddedProjectBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let again = RwSignal::new(0_u32);
    // 前の取得が終わるまで、次の取り直しを始めない（遅い回線で、答えがいつも捨てられないように）。
    let reading = StoredValue::new(false);
    let registry = load(move || {
        again.track();
        reading.set_value(true);
        async move {
            let result = client::fetch_project_registry().await;
            reading.try_set_value(false);
            result
        }
    });
    let minute = minute::current(shared.clock_skew);
    let project = StoredValue::new(project);
    let band = memo(move |_| {
        let now = minute.get();
        registry.data.with(|registry| {
            shared.snapshot.with(|snapshot| {
                project.with_value(|id| {
                    rules::added_band(registry.as_ref()?, snapshot.as_ref()?, id, now)
                })
            })
        })
    });
    let loading = memo(move |_| band.with(|b| b.as_ref().is_some_and(|b| b.loading)));
    let startable = memo(move |_| {
        let of = |r: &ProjectRegistry| project.with_value(|id| rules::startable(r, id));
        registry.data.with(|r| r.as_ref().is_some_and(of))
    });
    let asked = StoredValue::new(false);
    let clone = memo(move |before: Option<&Option<CloneBand>>| {
        let now = band.with(|b| b.as_ref().and_then(|b| b.clone.clone()));
        let before = before.and_then(Option::as_ref);
        CloneBand::follow(now, startable.get(), before, asked.get_value())
    });
    let stuck =
        memo(move |_| band.with(|b| b.as_ref().map(|b| b.stuck.clone()).unwrap_or_default()));
    let closed = memo(move |_| registry.data.with(|r| r.as_ref().and_then(rules::closed)));
    // 用意の様子は出来事で届かないので、終わるまで取り直す。画面が隠れている間は取らない。
    spawn_local(async move {
        loop {
            let saver = (shared.mode).with_untracked(|mode| mode.mode.is_saver());
            client::sleep(if saver {
                CLONE_POLL_MS.1
            } else {
                CLONE_POLL_MS.0
            })
            .await;
            let Some(now) = clone.try_get_untracked() else {
                return;
            };
            let idle = reading.try_get_value() == Some(false);
            if now == Some(CloneBand::Preparing) && idle && browser::is_visible() {
                again.try_update(|n| *n = n.wrapping_add(1));
            }
        }
    });
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let base = RwSignal::new(String::new());
    let prepare = move |base: Option<String>| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = client::prepare_project_clone(project.get_value(), base).await;
            // 待っている間に画面を離れたら終わる。
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(list) => {
                    asked.set_value(true);
                    registry.data.set(Some(list));
                    // 押す前に始まっていた取得が、あとから古い様子で上書きしないようにする。
                    again.update(|n| *n = n.wrapping_add(1));
                    focus("project-clone", "[data-ui=project-clone-state]");
                }
                Err(failure) => error.set(Some(rules::failed(&failure))),
            }
        });
    };
    let button = move |name: &'static str, asked: Option<RwSignal<String>>| {
        view! {
            <div class="actions">
                <button
                    type="button"
                    disabled=move || closed.with(Option::is_some)
                    on:click=click_fn(move |_| prepare(asked.and_then(|base| typed(&base.get_untracked()))))
                >
                    {move || if busy.get() { "頼んでいます…" } else { name }}
                </button>
            </div>
        }
    };
    view! {
        <Show when=move || loading.get()>
            <p class="notice" role="status" data-ui="project-loading-issues">
                "Issue を読み込んでいます（長くて約3分）"
            </p>
        </Show>
        <Show when=move || clone.with(Option::is_some)>
            <section class="notice add-project" aria-label="手元の clone" data-ui="project-clone">
                <p role="status" tabindex="-1" data-ui="project-clone-state">
                    {move || clone.with(|c| c.as_ref().map(CloneBand::text))}
                </p>
                {move || match clone.get()? {
                    CloneBand::Preparing | CloneBand::Made => None,
                    CloneBand::Failed(_) => Some(button("やり直す", None).into_any()),
                    CloneBand::BoardOnly { base: Some(now) } => Some(view! {
                        <p class="hint">{format!("起点の枝は {now} に決めてあります。{}", rules::OFF_DEFAULT)}</p>
                        {button("作業もできるようにする", None)}
                    }.into_any()),
                    CloneBand::BoardOnly { base: None } => Some(view! {
                        {base_field(move || base.get(), move |value| base.set(value), || None)}
                        {button("作業もできるようにする", Some(base))}
                    }.into_any()),
                }}
                {move || closed.get().filter(|_| clone.with(|c| !matches!(c, Some(CloneBand::Preparing | CloneBand::Made)))).map(|why| view! { <p class="hint">{format!("いまは用意を頼めません：{why}")}</p> })}
                {move || error.get().map(|why| view! { <Notice kind=NoticeKind::Error>{why}</Notice> })}
            </section>
        </Show>
        <Show when=move || stuck.with(|s| !s.is_empty())>
            <p class="notice notice-amber" data-ui="project-stuck-issues">{move || stuck.with(|s| rules::stuck_text(s))}</p>
        </Show>
    }
}

/// 描き直したあとで、欄 `panel`（`data-ui`）の中の焦点を移す。返事を待つ間にほかの欄へ移っていたら、奪わない。
fn focus(panel: &'static str, selector: &'static str) {
    request_animation_frame(move || {
        let away = document().active_element().is_some_and(|at| {
            let inside = at.closest(&format!("body, [data-ui={panel}]"));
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

const REMOVE_PANEL: &str = "remove-project-panel";

/// 企画の設定の一番下の、画面から足した企画の起点の枝と clone の場所と、「この企画を外す」。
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
        let next = match asking {
            true => "[data-ui=remove-project-confirm]",
            false => "[data-ui=remove-project]",
        };
        focus(REMOVE_PANEL, next);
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
                    focus(REMOVE_PANEL, "[data-ui=remove-project-panel] > summary");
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
            <p class="hint">"この企画は、設定のファイルにも、画面から足した企画にも見つからないので、ここで外すものはありません。"</p>
        }
        .into_any(),
        Some(Removal::Removed) => view! {
            <p class="hint">
                "この企画は外してあります。同じリポジトリを"
                <a href=route::NEW_PROJECT_HREF>"企画を足す画面"</a>
                "で足し直すと、続きになります。ほかの企画が同じリポジトリを使っている間は、足し直せません。"
            </p>
        }
        .into_any(),
        Some(Removal::Closed(why)) => view! {
            <Notice kind=NoticeKind::Warn>{format!("いまは外せません：{why}")}</Notice>
            <div class="actions"><button type="button" disabled=true>"この企画を外す"</button></div>
        }
        .into_any(),
        Some(open @ (Removal::Open | Removal::Unused(_))) => { let unused = matches!(open, Removal::Unused(_)); view! {
            {match open {
                Removal::Unused(why) => Some(view! { <p class="hint">{format!("画面から足した企画ですが、いまは使っていません：{why}")}</p> }),
                _ => None,
            }}
            <ul class="hint add-project-notes">
                <li>"止まるもの：Issue と PR の取得、bot と会話への知らせ、新しい作業の開始。順番待ちの開始は取り下げます。"</li>
                <li>"残るもの：Track、書類、会話、手元の clone、GitHub のリポジトリ。"</li>
                <li>
                    "同じリポジトリを足し直すと、続きになります。"
                    {unused.then_some("ほかの企画が同じリポジトリを使っている間は、足し直せません。")}
                </li>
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
                        on:keydown=move |ev| if ev.repeat() && ev.key() == "Enter" { ev.prevent_default() }
                        on:click=click_fn(move |ev| if ev.detail() <= 1 { remove() })
                    >
                        {move || if busy.get() { "外しています…" } else { "もう一度押すと外します" }}
                    </button>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| ask(false))>"やめる"</button>
                </Show>
            </div>
        }
        .into_any() }
    }
    };
    let place = memo(move |_| {
        let of = |r: &ProjectRegistry| project.with_value(|id| rules::place(r, id));
        registry.data.with(|r| r.as_ref().and_then(of))
    });
    view! {
        {move || place.get().map(|place| { let (off_default, fixed) = (place.base.is_some(), place.path.is_some()); view! {
            <section class="add-project" aria-label="作業の起点" data-ui="project-place">
                <dl class="add-project-facts">
                    {place.base.map(|base| view! { <div><dt>"起点の枝"</dt><dd>{base}</dd></div> })}
                    {place.path.map(|path| view! { <div><dt>"手元の clone"</dt><dd>{path}</dd></div> })}
                </dl>
                <p class="hint">
                    "起点の枝を変えるには、この企画を外して足し直します。"
                    {off_default.then_some(rules::OFF_DEFAULT)}
                    {fixed.then_some("clone の場所は変えられません。")}
                </p>
            </section>
        }})}
        <details class="fold remove-project" data-ui=REMOVE_PANEL>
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
