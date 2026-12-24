//! 企画の設定の「予定」（#843）。決めた時刻や出来事で Idea の Track を作る予定を、足して直して消し、確かめの
//! コマンドを試す。書けるのは Deck の画面を開いている人だけで、サービスが書けないと答えたら
//! （[`ScheduleList::read_only`]）、わけを出して押すものを出さない。

use deck_api::schedule_paths::{ACCEPT, REMOVE, SCHEDULES, STOP};
use deck_api::{
    ProjectId, RepoRef, Schedule, ScheduleCheck, ScheduleList, ScheduleQuery, ScheduleRef,
    ScheduleTest, StopSchedulesRequest, TrackId, UnknownSchedule,
};
use leptos::ev::MouseEvent;
use leptos::prelude::*;
use serde::Serialize;
use wasm_bindgen::JsCast as _;

use crate::base::ClientError;
use crate::client;
use crate::idea_consult::consult_thread;
use crate::route;
use crate::schedules::{self as rules, DAYS, Every, ScheduleForm};
use crate::sync::Shared;
use crate::view::parts::{Chip, Notice, NoticeKind};
use crate::view::poll::{Polled, poll};
use crate::view::small::{For, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::local_time;

/// 次の回や結果を取り直す間隔。
const EVERY_SECS: u32 = 30;

/// 「コマンドを試す」の1回。
#[derive(Clone)]
struct Trial {
    id: String,
    /// 試したもの。今の予定と違えば、前のコマンドの結果なので出さない。
    of: Tried,
    /// 試した結果か、試せなかったわけ。動いている間は `None`。
    result: Option<Result<ScheduleTest, String>>,
}

type Tried = (Option<ScheduleCheck>, Option<RepoRef>);

/// 欄の全体の状態。どの部品も同じものを持つ。
#[derive(Clone, Copy)]
struct Panel {
    project: StoredValue<ProjectId>,
    polled: Polled<ScheduleList>,
    form: RwSignal<Option<ScheduleForm>>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    done: RwSignal<Option<&'static str>>,
    /// もう一度押すのを待っているもの（消す予定の ID か [`ACCEPT`]）。
    confirm: RwSignal<Option<String>>,
    /// 最後に試したもの。
    trial: RwSignal<Option<Trial>>,
}

impl Panel {
    /// 始められれば、前の知らせを消して真を返す。
    fn begin(self) -> bool {
        if self.busy.get_untracked() {
            return false;
        }
        self.busy.set(true);
        self.error.set(None);
        self.done.set(None);
        self.confirm.set(None);
        true
    }

    fn fail(self, what: &str, failure: &ClientError) {
        self.error.try_set(Some(format!("{what}：{failure}")));
    }

    /// 予定に書き、返ってきた一覧を出す。`saved` は、欄を閉じるか（作る・直す）。
    fn write(self, path: &'static str, body: &impl Serialize, saved: bool) {
        self.send(path, client::json_text(body), saved);
    }

    /// [`Panel::write`] の、本文の型によらない所（型ごとに作り直すと WASM が増える）。
    fn send(self, path: &'static str, body: Result<String, ClientError>, saved: bool) {
        if !self.begin() {
            return;
        }
        spawn_local(async move {
            let written = match body {
                Ok(body) => client::write_schedules(path, body).await,
                Err(failure) => Err(failure),
            };
            match written {
                Ok(list) => {
                    self.polled.loaded.data.try_set(Some(list));
                    if saved {
                        self.close();
                    }
                    self.done.try_set(Some("保存しました"));
                }
                Err(failure) => {
                    self.fail("保存できませんでした", &failure);
                    // 押せなくしていた間に外れた焦点を戻す。わけは「保存」のすぐ上に出る。
                    if saved && self.editing() {
                        focus(".schedule-form .primary");
                    }
                }
            }
            // 書く前に始めた取り直しが後から届いても、古い一覧に戻らないように、もう一度取る。失敗したときも、
            // ほかの画面が先に変えていたか、応答だけが届かなかったかもしれないので取る。
            self.polled.again.try_update(|n| *n += 1);
            self.busy.try_set(false);
        });
    }

    /// 欄を開いているか。書きかけを失わないように、その間は、欄の外で直す・消す・移ることをさせない。
    fn editing(self) -> bool {
        self.form.try_with(Option::is_some) == Some(true)
    }

    /// 確かめのコマンドを試している途中か。最長で5分かかるので、ほかの操作は止めない。
    fn testing(self) -> bool {
        self.trial
            .with(|trial| trial.as_ref().is_some_and(|trial| trial.result.is_none()))
    }

    fn open(self, form: ScheduleForm) {
        self.error.set(None);
        self.done.set(None);
        self.form.set(Some(form));
        // 欄は一覧の下に出るので、見える所まで動かす。
        focus(".schedule-form");
    }

    fn close(self) {
        self.error.try_set(None);
        if self.form.try_with_untracked(Option::is_some) == Some(true) {
            self.form.try_set(None);
            focus("[data-ui=schedule-add]");
        }
    }

    fn save(self, form: &ScheduleForm) {
        match self.project.with_value(|project| form.request(project)) {
            Ok(request) => self.write(SCHEDULES, &request, true),
            Err(why) => self.error.set(Some(why)),
        }
    }

    fn target(self, id: &str) -> ScheduleRef {
        ScheduleRef {
            project: self.project.get_value(),
            id: id.to_owned(),
        }
    }

    /// 1度目は確かめ、2度目で真を返す。ダブルクリックの2つ目は、確かめの文を読んでいないので数えない。
    fn confirmed(self, what: &str, ev: &MouseEvent) -> bool {
        let again = self.asking(what);
        if ev.detail() > 1 {
            return false;
        }
        if !again {
            self.confirm.set(Some(what.to_owned()));
        }
        again
    }

    fn asking(self, what: &str) -> bool {
        self.confirm.with(|c| c.as_deref() == Some(what))
    }

    fn try_command(self, id: String, of: Tried) {
        let target = self.target(&id);
        let result = None;
        self.trial.set(Some(Trial { id, of, result }));
        spawn_local(async move {
            let result = client::check_schedule(&target).await;
            let result = result.map_err(|failure| format!("試せませんでした：{failure}"));
            self.trial.try_update(|trial| {
                if let Some(trial) = trial {
                    trial.result = Some(result);
                }
            });
        });
    }

    /// 作った Track のスレッドへ移る。スレッドが見つからなければ、企画の看板へ移る。
    fn open_track(self, track: TrackId) {
        if !self.begin() {
            return;
        }
        spawn_local(async move {
            let project = self.project.get_value();
            match client::fetch_threads(&project).await {
                Ok(page) => {
                    let href = consult_thread(&page.threads, &track).map_or_else(
                        || route::works_href(&project),
                        |thread| route::thread_href(&thread.id),
                    );
                    // 待っている間に別の画面へ移っていたら、引き戻さない。
                    if self.busy.try_set(false).is_none() {
                        let _ = web_sys::window().map(|w| w.location().set_hash(&href));
                    }
                }
                Err(failure) => {
                    self.fail("Track を開けません", &failure);
                    self.busy.try_set(false);
                }
            }
        });
    }
}

/// 描き直したあとで、焦点を移す（押したボタンは、欄の開け閉めで消えるか、押せなくなる）。
fn focus(selector: &'static str) {
    request_animation_frame(move || {
        let found = document().query_selector(selector).ok().flatten();
        if let Some(element) = found.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = element.focus();
        }
    });
}

#[component]
pub fn SchedulesPanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    let repos = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.repos.clone())
                    .unwrap_or_default()
            })
        }
    });
    let panel = Panel {
        polled: poll(EVERY_SECS, saver, {
            let project = project.clone();
            move || client::fetch_schedules(project.clone())
        }),
        project: StoredValue::new(project),
        form: RwSignal::new(None),
        busy: RwSignal::new(false),
        error: RwSignal::new(None),
        done: RwSignal::new(None),
        confirm: RwSignal::new(None),
        trial: RwSignal::new(None),
    };
    let data = panel.polled.loaded.data;
    // 今の時刻は取り直すたびに変わるので、変わらない所と分けて読む。
    let of = move |read: fn(&ScheduleList) -> bool| {
        memo(move |_| data.with(|list| list.as_ref().is_some_and(read)))
    };
    let writable = of(|list| list.read_only.is_none());
    let stopped = of(|list| list.stopped);
    let moved = of(|list| list.moved);
    let problem = memo(move |_| {
        let failed = panel.polled.loaded.error.get();
        let why = data
            .with(|list| (list.as_ref()).map(|list| (list.read_only.clone(), list.error.clone())));
        let (read_only, broken) = why.unwrap_or_default();
        (read_only, broken.or(failed))
    });
    let ids = move || {
        data.with(|list| {
            (list.iter().flat_map(|list| &list.schedules))
                .map(|schedule| schedule.id.clone())
                .collect::<Vec<_>>()
        })
    };
    let unknown = memo(move |_| {
        data.with(|list| list.as_ref().map(|l| l.unknown.clone()).unwrap_or_default())
    });
    let busy = move || panel.busy.get();
    let editing = memo(move |_| panel.form.with(Option::is_some));
    // 書き直したら、前の保存の失敗のわけは消す。
    effect(move |_| {
        if panel.form.with(Option::is_some) {
            panel.error.set(None);
        }
    });
    // 開いている間に書けなくなったら、欄は出なくなるので、開いた扱いも終える。
    effect(move |_| {
        if data.with(Option::is_some) && !writable.get() && editing.get() {
            panel.form.set(None);
        }
    });

    view! {
        <details class="fold schedules" open=true data-ui="schedules-panel">
            <summary>"予定"</summary>
            <div class="schedule-body">
            <p class="hint">
                "決めた時刻か、リポジトリの出来事（PR が開いた・CI が赤くなった）で、Idea の Track を1つ作ります。確かめのコマンドを書くと、何か出たときだけ作ります。AI が動くのは、作ったあとに bot に下調べを頼むときだけです。Todo に上げるのは、今までどおりあなただけです。"
            </p>
            {move || {
                let (read_only, broken) = problem.get();
                view! {
                    {read_only.map(|why| view! { <Notice kind=NoticeKind::Warn>{why}</Notice> })}
                    {broken.map(|why| view! { <Notice kind=NoticeKind::Error>{why}</Notice> })}
                }
            }}
            {move || moved.get().then(|| view! {
                <p class="notice notice-amber" role="status">
                    "別の場所の Deck から写した予定なので、全部の企画で止めてあります。元の Deck も動いていると、同じ Track が両方にできます。"
                </p>
                {move || writable.get().then(|| view! {
                    <button
                        type="button"
                        disabled=busy
                        on:click=click_fn(move |ev| if panel.confirmed(ACCEPT, &ev) {
                            let project = panel.project.get_value();
                            panel.write(ACCEPT, &ScheduleQuery { project }, false);
                        })
                    >
                        {move || if panel.asking(ACCEPT) { "もう一度押すと、全部の企画の予定が動きます" } else { "この Deck で動かす" }}
                    </button>
                })}
            })}
            <ul class="schedule-list">
                <For
                    each=ids
                    key=|id: &String| id.clone()
                    children=move |id| row(panel, writable, id)
                />
                {move || unknown.get().into_iter().map(|item| unknown_row(panel, writable, item)).collect_view()}
            </ul>
            {move || (!editing.get()).then(|| error_view(panel))}
            {move || panel.done.get().map(|text| view! { <p class="hint" role="status">{text}</p> })}
            {move || {
                if !writable.get() {
                    ().into_any()
                } else if editing.get() {
                    form_view(panel, repos.get_untracked()).into_any()
                } else {
                    view! {
                        <div class="actions">
                            <button
                                type="button"
                                disabled=busy
                                data-ui="schedule-add"
                                on:click=click_fn(move |_| {
                                    let mut form = ScheduleForm::default();
                                    let known = data.with_untracked(|list| list.as_ref()?.branch.clone());
                                    form.branch = known.unwrap_or(form.branch);
                                    panel.open(form);
                                })
                            >
                                "予定を足す"
                            </button>
                            <button
                                type="button"
                                disabled=busy
                                on:click=click_fn(move |_| {
                                    let project = panel.project.get_value();
                                    let stopped = !stopped.get_untracked();
                                    panel.write(STOP, &StopSchedulesRequest { project, stopped }, false);
                                })
                            >
                                {move || if stopped.get() { "止めた予定を戻す" } else { "この企画の予定を全部止める" }}
                            </button>
                        </div>
                    }
                    .into_any()
                }
            }}
            </div>
        </details>
    }
}

/// 一覧の1行。取り直しても行を作り直さないので、開いた記録と焦点が残る。
fn row(panel: Panel, writable: Memo<bool>, id: String) -> impl IntoView {
    let id = StoredValue::new(id);
    let now = memo(move |_| {
        panel.polled.loaded.data.with(|list| {
            (list.iter().flat_map(|list| &list.schedules))
                .find(|schedule| id.with_value(|id| *id == schedule.id))
                .cloned()
        })
    });
    move || {
        now.get()
            .map(|schedule| schedule_view(panel, writable, schedule))
    }
}

fn schedule_view(panel: Panel, writable: Memo<bool>, schedule: Schedule) -> impl IntoView {
    let state = match (schedule.enabled, schedule.running) {
        (_, true) => "動いています",
        (true, false) => "有効",
        (false, false) => "無効",
    };
    let next = match (&schedule.waiting, &schedule.next) {
        (Some(why), _) => Some(why.clone()),
        (None, Some(slot)) => Some(format!("次は {}", rules::slot_text(slot))),
        (None, None) => None,
    };
    let closed = move || panel.busy.get() || panel.editing();
    let repo = schedule.repo.as_ref().map(repo_name);
    // 覚えのない変更に気づけるように、コマンドを変えた時刻も出す。
    let changed = (schedule.check_changed_at).filter(|_| schedule.has_check);
    let command = match &schedule.check {
        Some(check) => {
            Some(view! { <code class="schedule-command">{check.command.clone()}</code> }.into_any())
        }
        None if schedule.has_check => {
            Some(view! { <p class="hint">"確かめのコマンドがあります。"</p> }.into_any())
        }
        None => None,
    };
    let mut runs = schedule.runs.iter().map(|run| {
        let text = rules::run_text(run, || local_time(run.at));
        let note = run.note.clone();
        view! {
            {text}
            {note.map(|note| view! { <pre class="schedule-output">{note}</pre> })}
        }
        .into_any()
    });
    let last = runs.next();
    let older: Vec<_> = runs.map(|run| view! { <li>{run}</li> }).collect();
    let track = schedule.last_track.clone().map(|track| {
        view! {
            <button type="button" disabled=closed on:click=click_fn(move |_| panel.open_track(track.clone()))>
                "作った Track を開く"
            </button>
        }
    });
    let form = ScheduleForm::edit(&schedule);
    let has_check = schedule.has_check;
    let tried = StoredValue::new((schedule.check.clone(), schedule.repo.clone()));
    let enabled = schedule.enabled;
    let id = StoredValue::new(schedule.id.clone());
    let actions = move || {
        let (form, mut flipped) = (form.clone(), form.clone());
        flipped.enabled = !enabled;
        writable.get().then(move || view! {
            <button type="button" disabled=closed on:click=click_fn(move |_| panel.open(form.clone()))>
                "直す"
            </button>
            <button type="button" disabled=closed on:click=click_fn(move |_| panel.save(&flipped))>
                {if enabled { "無効にする" } else { "有効にする" }}
            </button>
            {has_check.then(|| view! {
                <button type="button" disabled=move || panel.testing() on:click=click_fn(move |_| panel.try_command(id.get_value(), tried.get_value()))>
                    "コマンドを試す"
                </button>
            })}
            {remove_button(panel, id)}
        })
    };
    view! {
        <li class="schedule">
            <div class="schedule-head">
                <strong>{schedule.name}</strong>
                <span>{rules::when_text(&schedule.trigger)}</span>
                {schedule.wake_bot.then(|| view! { <Chip>"bot に頼む"</Chip> })}
                <Chip>{state}</Chip>
            </div>
            {next.map(|text| view! { <p class="hint">{text}</p> })}
            <p class="schedule-title">"作る Track："{schedule.title}{repo.map(|repo| format!("（{repo}）"))}</p>
            {command}
            {changed.map(|at| view! { <p class="hint">{format!("コマンドを変えた時刻：{}", local_time(at))}</p> })}
            {last.map(|run| view! { <div class="hint">"最後の回 "{run}</div> })}
            {(!older.is_empty()).then(|| view! {
                <details class="fold">
                    <summary>"前の記録"</summary>
                    <ul class="schedule-runs">{older}</ul>
                </details>
            })}
            <div class="actions">{track}{actions}</div>
            {move || {
                let shown = |trial: &Trial| tried.with_value(|tried| trial.of == *tried);
                let trial = panel.trial.get().filter(|trial| id.with_value(|id| trial.id == *id))?;
                if shown(&trial) {
                    Some(test_view(trial.result))
                } else {
                    // 直す前のコマンドが終わるまで、次は試せない。
                    let running = trial.result.is_none();
                    running.then(|| view! {
                        <p class="hint" role="status">"直す前のコマンドがまだ動いています。終わると、また試せます。"</p>
                    }.into_any())
                }
            }}
        </li>
    }
}

/// この版では動かせない予定。消すことだけできる。
fn unknown_row(panel: Panel, writable: Memo<bool>, item: UnknownSchedule) -> impl IntoView {
    let name = item.name.unwrap_or_else(|| "名前のない予定".into());
    let id = item.id.map(StoredValue::new);
    view! {
        <li class="schedule">
            <strong>{name}</strong>
            <p class="hint">"この版の Deck では動かせない予定です。新しい版に戻すと、また動きます。"</p>
            <div class="actions">
                {move || id.filter(|_| writable.get()).map(|id| remove_button(panel, id))}
            </div>
        </li>
    }
}

fn remove_button(panel: Panel, id: StoredValue<String>) -> impl IntoView {
    let asking = move || id.with_value(|id| panel.asking(id));
    let closed = move || panel.busy.get() || panel.editing();
    view! {
        <button
            type="button"
            class:danger=asking
            disabled=closed
            on:click=click_fn(move |ev| id.with_value(|id| if panel.confirmed(id, &ev) {
                panel.write(REMOVE, &panel.target(id), false);
            }))
        >
            {move || if asking() { "もう一度押すと消します（作った Track は残ります）" } else { "消す" }}
        </button>
    }
}

/// 「試す」の結果。
fn test_view(test: Option<Result<ScheduleTest, String>>) -> AnyView {
    let test = match test {
        None => {
            return view! { <p class="hint" role="status">"確かめのコマンドを動かしています…"</p> }
                .into_any();
        }
        Some(Err(why)) => {
            return view! { <Notice kind=NoticeKind::Error>{why}</Notice> }.into_any();
        }
        Some(Ok(test)) => test,
    };
    let output = |name: &'static str, text: &str| {
        (!text.trim().is_empty()).then(|| {
            view! {
                <p class="hint">{name}</p>
                <pre class="schedule-output">{text.to_owned()}</pre>
            }
        })
    };
    view! {
        <p class="hint" role="status">{rules::test_text(&test)}</p>
        {output("出力", &test.stdout)}
        {output("エラーの出力", &test.stderr)}
    }
    .into_any()
}

/// 直近の失敗。欄を開いている間は「保存」のすぐ上、ほかは一覧の下に出す。
fn error_view(panel: Panel) -> impl IntoView {
    move || {
        let message = panel.error.get();
        message.map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })
    }
}

fn repo_name(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name)
}

/// 作る・直す欄。
fn form_view(panel: Panel, repos: Vec<RepoRef>) -> impl IntoView {
    let form = panel.form;
    let busy = move || panel.busy.get();
    let first = form.get_untracked().unwrap_or_default();
    let title = match first.original {
        Some(_) => format!("「{}」を直す", first.name),
        None => "予定を足す".to_owned(),
    };
    let label = title.clone();
    let edit = move |change: &dyn Fn(&mut ScheduleForm)| {
        form.update(|f| {
            if let Some(f) = f {
                change(f);
            }
        });
    };
    let every = memo(move |_| form.with(|f| f.as_ref().map_or(Every::Week, |f| f.every)));
    let no_command =
        memo(move |_| form.with(|f| f.as_ref().is_none_or(|f| f.command.trim().is_empty())));
    let clock = move || {
        panel.polled.loaded.data.with(|list| {
            list.as_ref().map(|list| {
                format!(
                    "サービスの PC の時刻です（いま {}、時間帯は {}）。",
                    rules::slot_text(&list.now),
                    list.zone
                )
            })
        })
    };
    let days = DAYS
        .into_iter()
        .map(|(day, name)| {
            let on = first.days.contains(&day);
            view! {
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=on
                        on:change=change_fn(move |_| edit(&|f| f.toggle_day(day)))
                    />
                    {name}
                </label>
            }
        })
        .collect_view();
    let picked = first.repo.as_ref().map(repo_name).unwrap_or_default();
    // 設定から外れたリポジトリの予定を直すときも、今の選択を見せる（保存はサービスが断る）。
    let mut choices = repos;
    choices.extend(first.repo.clone().filter(|repo| !choices.contains(repo)));
    let options = choices
        .iter()
        .map(|repo| {
            let name = repo_name(repo);
            let on = name == picked;
            view! { <option value=name.clone() prop:selected=on>{name.clone()}</option> }
        })
        .collect_view();
    let choices = StoredValue::new(choices);

    view! {
        // 送っている間に書いた分は、応答で欄を閉じると消えるので、その間は書かせない。
        <fieldset class="schedule-form" tabindex="-1" aria-label=label disabled=busy>
            <h3>{title}</h3>
            {text_field(form, "名前", "企画の中で重ならない名前。作った Track のタグにも付きます。", "text", |f| f.name.clone(), |f, v| f.name = v)}
            <label class="field">
                <span>"いつ"</span>
                <select aria-label="いつ" on:change=change_fn(move |ev| {
                    let every = Every::parse(&event_target_value(&ev));
                    edit(&|f| f.every = every);
                })>
                    {Every::ALL.map(|(every, value, name)| view! {
                        <option value=value prop:selected=every == first.every>{name}</option>
                    }).collect_view()}
                </select>
            </label>
            <div class="actions" role="group" aria-label="曜日" hidden=move || every.get() != Every::Week>{days}</div>
            <div hidden=move || every.get() != Every::Month>
                {text_field(form, "毎月の日", "1〜31。その月にない日は、月の終わりの日にします。", "number", |f| f.day.clone(), |f, v| f.day = v)}
            </div>
            <div hidden=move || every.get().is_event()>
                {text_field(form, "時刻", "", "time", |f| f.time.clone(), |f, v| f.time = v)}
                <p class="hint">{clock}</p>
            </div>
            <p class="hint" hidden=move || every.get() != Every::Pr>
                "Issue につないだ PR だけを見ます。fork から出た PR では動きません。いま開いている PR は見たことにします。"
            </p>
            <div hidden=move || every.get() != Every::Red>
                {text_field(form, "CI を見るブランチ", "GitHub Actions を5分ごとに読み、ワークフローが緑から赤に変わったら動きます。いま赤いものは、一度緑に戻るまで動きません。", "text", |f| f.branch.clone(), |f, v| f.branch = v)}
                {text_field(form, "赤と数えない job", "落ちても気にしない job の名前を、1行に1つ書きます。", "lines", |f| f.ignore.clone(), |f, v| f.ignore = v)}
            </div>
            <p class="hint" hidden=move || !every.get().is_event()>
                "続けて起きたものは、前の回の Track が終わってから1つの Track にまとめます。"
            </p>
            {text_field(form, "作る Track の題", "日付を後ろに足します。", "text", |f| f.title.clone(), |f, v| f.title = v)}
            {text_field(form, "頼みの文", "Track のスレッドに書きます。", "lines", |f| f.body.clone(), |f, v| f.body = v)}
            <label class="field">
                <span>"リポジトリ"</span>
                <select aria-label="リポジトリ" on:change=change_fn(move |ev| {
                    let name = event_target_value(&ev);
                    let repo = choices.with_value(|all| all.iter().find(|r| repo_name(r) == name).cloned());
                    edit(&|f| f.repo.clone_from(&repo));
                })>
                    <option value="" prop:selected=picked.is_empty()>"選ばない"</option>
                    {options}
                </select>
                <span class="hint">"出来事で動く予定では、ここで選んだリポジトリを見ます。選ぶと、コマンドの環境変数 DECK_REPO に入り、gh はその持ち主のアカウントで動きます。"</span>
            </label>
            {text_field(form, "確かめのコマンド", "サービスの PC で、あなたと同じ権限で、空のフォルダの中で動きます。何も出さなければ、Track を作りません。空にすると、いつも作ります。見つからないと 1 で終わる grep には、終わりに || true を付けます。保存したあと「コマンドを試す」で確かめられます。", "code", |f| f.command.clone(), |f, v| f.command = v)}
            <div hidden=move || no_command.get()>
                {text_field(form, "コマンドの上限の時間（秒）", "5〜300。過ぎると止めて「失敗」にします。", "number", |f| f.timeout.clone(), |f, v| f.timeout = v)}
            </div>
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=first.wake_bot
                    on:change=change_fn(move |_| edit(&|f| f.wake_bot = !f.wake_bot))
                />
                "作ったあと、bot に下調べを頼む"
            </label>
            <p class="hint">"bot が Track を読んで調べ、結果を会話に書きます。作業は始めません。AI の利用枠を使うので、残りが少なそうなときは、枠が変わるまで待ってから動きます。"</p>
            {error_view(panel)}
            <div class="actions">
                <button type="button" class="primary" on:click=click_fn(move |_| {
                    if let Some(form) = form.get_untracked() {
                        panel.save(&form);
                    }
                })>
                    "保存"
                </button>
                <button type="button" on:click=click_fn(move |_| panel.close())>
                    "やめる"
                </button>
            </div>
        </fieldset>
    }
}

/// 書く欄の1つ。`kind` が `lines`・`code` なら複数行、ほかは `<input>` の `type`。
fn text_field(
    form: RwSignal<Option<ScheduleForm>>,
    label: &'static str,
    hint: &'static str,
    kind: &'static str,
    get: fn(&ScheduleForm) -> String,
    put: fn(&mut ScheduleForm, String),
) -> AnyView {
    let value = move || form.with(|f| f.as_ref().map(get).unwrap_or_default());
    let input = change_fn(move |ev| {
        let text = event_target_value(&ev);
        form.update(|f| {
            if let Some(f) = f {
                put(f, text);
            }
        });
    });
    let control = match kind {
        "lines" => view! {
            <textarea class="draft-text" rows="3" aria-label=label prop:value=value on:input=input></textarea>
        }
        .into_any(),
        "code" => view! {
            <textarea
                class="draft-text schedule-code"
                rows="3"
                spellcheck="false"
                autocapitalize="off"
                aria-label=label
                prop:value=value
                on:input=input
            ></textarea>
        }
        .into_any(),
        _ => view! { <input type=kind class="draft-text" aria-label=label prop:value=value on:input=input /> }
            .into_any(),
    };
    view! {
        <label class="field">
            <span>{label}</span>
            {control}
            {(!hint.is_empty()).then(|| view! { <span class="hint">{hint}</span> })}
        </label>
    }
    .into_any()
}
