//! 計測の契約（#205 の③）。作業の詳細と Idea の詳細で、付いている契約を見る・付ける・付け直す・
//! 外す欄と、看板のカードの「付いている」の札。文と入力欄の読み方は [`crate::measurement`]。
//!
//! 契約の一覧は画面（看板か Idea の一覧）を開いたときに1回だけ読み、[`MeasurementIndex`] として配る。
//! 付ける・外すが通ったら、その一覧を書き換えて、札と欄を合わせる。
//!
//! 候補ごとの結果は、欄を開いたときに読む（看板を開くたびには読まない）。結果の契約の写しを今の契約と
//! 比べるので、契約の一覧も一緒に読み直す。

use deck_api::{
    AttachedMeasurement, AttentionStatus, MeasurementResult, MeasurementResultList,
    MeasurementTarget,
};
use leptos::prelude::*;

use crate::client;
use crate::measurement::{self as m, ContractForm};
use crate::route;
use crate::view::small::{Memo, change_fn, click_fn, memo, spawn_local};
use crate::view::time::local_time;

/// 付いている契約の一覧。読み終わるまでは `None`。読めなかったときは理由。
#[derive(Clone, Copy)]
pub struct MeasurementIndex {
    items: RwSignal<Option<Vec<AttachedMeasurement>>>,
    error: RwSignal<Option<String>>,
    /// この画面で付けた・外した回数。読み直しの間に変わったら、古い応答を捨てる。
    edits: RwSignal<u32>,
}

impl MeasurementIndex {
    /// 一覧を読み始めて、下の画面に配る。
    pub fn provide() -> Self {
        let index = MeasurementIndex {
            items: RwSignal::new(None),
            error: RwSignal::new(None),
            edits: RwSignal::new(0),
        };
        spawn_local(index.load());
        provide_context(index);
        index
    }

    async fn load(self) {
        let edits = self.edits.try_get_untracked();
        let read = client::fetch_measurement_contracts().await;
        if self.edits.try_get_untracked() != edits {
            return;
        }
        match read {
            Ok(list) => {
                self.items.try_set(Some(list.items));
                self.error.try_set(None);
            }
            Err(failed) => {
                self.error
                    .try_set(Some(format!("計測の契約を取得できません：{failed}")));
            }
        }
    }

    fn get(self, target: &MeasurementTarget) -> Option<AttachedMeasurement> {
        self.items
            .with(|items| m::attached_to(items.as_deref()?, target).cloned())
    }

    /// 付ける・外すが通った。サービスに届いたので、前の読み直しの失敗は消す。
    fn edited(self) {
        self.edits.update(|n| *n += 1);
        self.error.set(None);
    }

    fn put(self, attached: AttachedMeasurement) {
        self.edited();
        self.items.update(|items| {
            let items = items.get_or_insert_with(Vec::new);
            items.retain(|item| item.target != attached.target);
            items.push(attached);
        });
    }

    fn drop_target(self, target: &MeasurementTarget) {
        self.edited();
        self.items.update(|items| {
            if let Some(items) = items {
                items.retain(|item| &item.target != target);
            }
        });
    }
}

/// 看板のカードの札。契約が付いているときだけ出す。
#[component]
pub fn MeasurementChip(target: MeasurementTarget) -> impl IntoView {
    let index = use_context::<MeasurementIndex>();
    move || {
        let attached = index.and_then(|index| index.get(&target))?;
        let title = m::summary_lines(&attached.contract).join("\n");
        Some(
            view! { <span class="chip" data-ui="measurement-chip" data-detail="more" title=title>"計測の契約"</span> },
        )
    }
}

/// 作業の詳細と Idea の詳細の「計測の契約」の欄。
#[component]
pub fn MeasurementPanel(target: MeasurementTarget) -> impl IntoView {
    let index = use_context::<MeasurementIndex>().unwrap_or_else(MeasurementIndex::provide);
    let target = StoredValue::new(target);
    let attached = memo(move |_| target.with_value(|t| index.get(t)));
    // 読み直すたびに欄を作り直すと、書いている途中の入力欄から焦点が外れる。読めたかどうかだけを見る。
    let loaded = memo(move |_| index.items.with(Option::is_some));
    let editing = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let problems = RwSignal::new(Vec::<String>::new());
    let results = RwSignal::new(None::<MeasurementResultList>);
    let results_error = RwSignal::new(None::<String>);
    let reading = RwSignal::new(false);

    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        if !details.has_attribute("open") || reading.get_untracked() {
            return;
        }
        reading.set(true);
        spawn_local(async move {
            index.load().await;
            let Some(target) = target.try_get_value() else {
                return;
            };
            match client::fetch_measurement_results(&target).await {
                Ok(mut list) => {
                    list.items = m::newest_first(list.items);
                    results.try_set(Some(list));
                    results_error.try_set(None);
                }
                Err(failed) => {
                    results_error.try_set(Some(m::results_failed(&failed.to_string())));
                }
            }
            reading.try_set(false);
        });
    };

    let form = ContractForm::blank();
    let metric = RwSignal::new(form.metric);
    let higher = RwSignal::new(form.higher);
    let baseline = RwSignal::new(form.baseline);
    let goal = RwSignal::new(form.target);
    let noise = RwSignal::new(form.noise);
    let seeds = RwSignal::new(form.seeds);
    let held_out = RwSignal::new(form.held_out);
    let forbidden = RwSignal::new(form.forbidden);
    let rule = RwSignal::new(form.rule);

    let start = move |_| {
        let form = attached
            .get_untracked()
            .map_or_else(ContractForm::blank, |a| {
                ContractForm::from_contract(&a.contract)
            });
        metric.set(form.metric);
        higher.set(form.higher);
        baseline.set(form.baseline);
        goal.set(form.target);
        noise.set(form.noise);
        seeds.set(form.seeds);
        held_out.set(form.held_out);
        forbidden.set(form.forbidden);
        rule.set(form.rule);
        problems.set(Vec::new());
        confirming.set(false);
        editing.set(true);
    };
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let form = ContractForm {
            metric: metric.get_untracked(),
            higher: higher.get_untracked(),
            baseline: baseline.get_untracked(),
            target: goal.get_untracked(),
            noise: noise.get_untracked(),
            seeds: seeds.get_untracked(),
            held_out: held_out.get_untracked(),
            forbidden: forbidden.get_untracked(),
            rule: rule.get_untracked(),
        };
        let contract = match form.contract() {
            Ok(contract) => contract,
            Err(found) => {
                problems.set(found);
                return;
            }
        };
        busy.set(true);
        problems.set(Vec::new());
        let target = target.get_value();
        spawn_local(async move {
            match client::set_measurement_contract(target, contract).await {
                Ok(saved) => {
                    index.put(saved);
                    editing.try_set(false);
                }
                Err(failed) => {
                    problems.try_set(vec![format!("付けられません：{failed}")]);
                }
            }
            busy.try_set(false);
        });
    };
    let remove = move |_| {
        busy.set(true);
        problems.set(Vec::new());
        let target = target.get_value();
        spawn_local(async move {
            match client::remove_measurement_contract(target.clone()).await {
                Ok(()) => {
                    index.drop_target(&target);
                    confirming.try_set(false);
                }
                Err(failed) => {
                    problems.try_set(vec![format!("外せません：{failed}")]);
                }
            }
            busy.try_set(false);
        });
    };

    let summary = move || match attached.get() {
        Some(_) => "計測の契約（付いている）",
        None => "計測の契約",
    };
    let shown = move || {
        if editing.get() {
            return None;
        }
        Some(match attached.get() {
            None => view! {
                <p class="weak">"付いていません。候補を試す前に、何を測り、どこまで良くなれば採るかを決めて付けます。"</p>
                <div class="actions">
                    <button type="button" on:click=click_fn(start) data-ui="measurement-attach">"付ける"</button>
                </div>
            }
            .into_any(),
            Some(attached) => {
                let lines = m::summary_lines(&attached.contract);
                let fixed = format!("決めた時刻：{}", local_time(attached.fixed_at));
                view! {
                    <ul class="measurement-lines">
                        {lines.into_iter().map(|line| view! { <li>{line}</li> }).collect_view()}
                    </ul>
                    <p class="meta">{fixed}</p>
                    <div class="actions">
                        <button type="button" disabled=move || busy.get() on:click=click_fn(start) data-ui="measurement-edit">
                            "付け直す"
                        </button>
                        <button
                            type="button"
                            disabled=move || busy.get()
                            on:click=click_fn(move |_| confirming.set(true))
                            data-ui="measurement-remove"
                        >
                            "外す"
                        </button>
                    </div>
                    {move || confirming.get().then(|| view! {
                        <div class="measurement-confirm" role="group" aria-label="計測の契約を外す">
                            <p class="hint">"外すと、この契約で測った候補を判定する基準がなくなります。"</p>
                            <div class="actions">
                                <button type="button" disabled=move || busy.get() on:click=click_fn(remove)>"外す"</button>
                                <button type="button" on:click=click_fn(move |_| confirming.set(false))>"やめる"</button>
                            </div>
                        </div>
                    })}
                }
                .into_any()
            }
        })
    };
    let edit = move || {
        editing.get().then(|| view! {
            <form class="measurement-form" data-ui="measurement-form" on:submit=save>
                <p class="hint">
                    "付け直すと決めた時刻が新しくなり、候補の結果はそれより後に測ったものだけを数えます。"
                </p>
                <TextField label="測るもの（単位も）" value=metric placeholder="p95 の応答時間（ms）" />
                <label class="measurement-field">
                    "良くなる向き"
                    <select on:change=change_fn(move |ev| higher.set(event_target_value(&ev) == "higher"))>
                        <option value="higher" selected=move || higher.get()>"大きいほど良い"</option>
                        <option value="lower" selected=move || !higher.get()>"小さいほど良い"</option>
                    </select>
                </label>
                <TextField label="基準（今の値）" value=baseline placeholder="" />
                <TextField label="目標" value=goal placeholder="" />
                <TextField label="誤差とみなす幅" value=noise placeholder="" />
                <TextField label="seed を変えて測る回数" value=seeds placeholder="" />
                <TextField label="取り置きのデータ" value=held_out placeholder="候補を作るときに見せない、確かめだけに使うデータ" />
                <label class="measurement-field">
                    "してはいけないこと"
                    <textarea
                        rows="3"
                        prop:value=move || forbidden.get()
                        on:input=change_fn(move |ev| forbidden.set(event_target_value(&ev)))
                    ></textarea>
                    <span class="hint">{m::forbidden_hint()}</span>
                </label>
                <label class="measurement-field">
                    "採る条件"
                    <select on:change=change_fn(move |ev| rule.set(m::rule_of(&event_target_value(&ev))))>
                        {m::RULES.into_iter().map(|(r, value, label)| view! {
                            <option value=value selected=move || rule.get() == r>{label}</option>
                        }).collect_view()}
                    </select>
                </label>
                <div class="actions">
                    <button type="submit" class="primary" disabled=move || busy.get()>
                        {move || if attached.with(Option::is_some) { "付け直す" } else { "付ける" }}
                    </button>
                    <button type="button" on:click=click_fn(move |_| editing.set(false))>"やめる"</button>
                </div>
            </form>
        })
    };
    let key = target.with_value(|t| match t {
        MeasurementTarget::Idea(id) => format!("idea-{}", id.0),
        MeasurementTarget::Track(id) => format!("track-{}", id.0),
    });
    view! {
        <details class="fold" data-ui="measurement" data-ui-key=key on:toggle=open>
            <summary>{summary}</summary>
            {move || index.error.get().map(|e| view! { <p class="notice notice-error">{e}</p> })}
            {move || {
                let done = loaded.get() || index.error.with(Option::is_some);
                (!done).then(|| view! { <p class="weak">"読み込み中…"</p> })
            }}
            {move || loaded.get().then(|| view! { {shown} {edit} })}
            {move || {
                let found = problems.get();
                (!found.is_empty()).then(|| view! {
                    <ul class="notice notice-error measurement-problems" role="alert">
                        {found.into_iter().map(|p| view! { <li>{p}</li> }).collect_view()}
                    </ul>
                })
            }}
            <MeasurementResults index=index attached=attached results=results error=results_error />
        </details>
    }
}

/// 契約の下に出す、候補ごとの結果の一覧。
#[component]
fn MeasurementResults(
    index: MeasurementIndex,
    attached: Memo<Option<AttachedMeasurement>>,
    results: RwSignal<Option<MeasurementResultList>>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let all = RwSignal::new(false);
    // ボタンは一覧の外に置く。一覧と一緒に作り直すと、押したときに焦点が外れる。
    let more = memo(move |_| {
        let len = results.with(|r| r.as_ref().map_or(0, |list| list.items.len()));
        len.saturating_sub(m::RESULTS_SHOWN)
    });
    let list = move || {
        results.with(|results| {
            let list = results.as_ref()?;
            let shown = match all.get() {
                true => list.items.len(),
                false => m::RESULTS_SHOWN,
            };
            // 契約の一覧を読めないときは、今の契約が分からないので比べない。
            let known = index.error.with(Option::is_none);
            let rows = attached.with(|now| {
                let row = |result: &MeasurementResult| {
                    let note = known.then(|| m::contract_note(result, now.as_ref()));
                    result_row(result, note.flatten())
                };
                list.items.iter().take(shown).map(row).collect_view()
            });
            Some(view! {
                <p class="measurement-results-heading">{m::results_heading(list)}</p>
                {m::unreadable_note(list).map(|note| view! { <p class="notice notice-amber">{note}</p> })}
                {(!list.items.is_empty()).then(|| view! { <ul class="measurement-results-list">{rows}</ul> })}
            })
        })
    };
    view! {
        <div class="measurement-results" role="group" aria-label="計測の結果" data-ui="measurement-results">
            {move || error.get().map(|e| view! { <p class="notice notice-error" role="alert">{e}</p> })}
            {move || {
                let waiting = results.with(Option::is_none) && error.with(Option::is_none);
                waiting.then(|| view! { <p class="weak">"計測の結果を読み込み中…"</p> })
            }}
            {list}
            {move || (more.get() > 0).then(|| view! {
                <button
                    type="button"
                    aria-expanded=move || all.get().to_string()
                    on:click=click_fn(move |_| all.update(|all| *all = !*all))
                    data-ui="measurement-results-all"
                >
                    {move || match all.get() {
                        true => format!("計測の結果を新しい {} 件だけにする", m::RESULTS_SHOWN),
                        false => format!("計測の結果をすべて出す（ほかに {} 件）", more.get()),
                    }}
                </button>
            })}
        </div>
    }
}

/// 結果の1件。「人が決める」は、印と枠と太字でほかの判定と見分けられるようにする。
fn result_row(result: &MeasurementResult, note: Option<String>) -> impl IntoView + use<> {
    let (mark, name) = m::verdict_label(result.verdict);
    let line = m::result_line(result, &local_time(result.measured_at));
    let ask = result.ask.as_ref();
    let answered = ask.and_then(|ask| ask.resolved_at).map(local_time);
    let answer = m::answer_line(result, &answered.unwrap_or_default());
    let waiting = ask.filter(|ask| ask.status == AttentionStatus::Open);
    let href = waiting.map(|ask| route::attention_href(&ask.attention));
    view! {
        <li class=m::result_class(result) data-ui="measurement-result">
            <p class="measurement-result-head">
                <span class="chip"><span aria-hidden="true">{mark}</span>{format!(" {name}")}</span>
                <span class="measurement-candidate">{result.candidate.clone()}</span>
            </p>
            <p class="meta">{line}</p>
            {m::reasons_line(result).map(|line| view! { <p class="meta">{line}</p> })}
            {note.map(|note| view! { <p class="meta">{note}</p> })}
            {answer.map(|line| view! { <p class="meta">{line}</p> })}
            {href.map(|href| view! { <p class="meta"><a href=href data-ui="measurement-ask">"判断待ちで答える"</a></p> })}
        </li>
    }
}

#[component]
fn TextField(
    label: &'static str,
    value: RwSignal<String>,
    placeholder: &'static str,
) -> impl IntoView {
    view! {
        <label class="measurement-field">
            {label}
            <input
                type="text"
                placeholder=placeholder
                prop:value=move || value.get()
                on:input=change_fn(move |ev| value.set(event_target_value(&ev)))
            />
        </label>
    }
}
