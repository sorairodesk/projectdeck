//! 計測の契約（#205 の③）。作業の詳細と Idea の詳細で、付いている契約を見る・付ける・付け直す・
//! 外す欄と、看板のカードの「付いている」の札。文と入力欄の読み方は [`crate::measurement`]。
//!
//! 契約の一覧は画面（看板か Idea の一覧）を開いたときに1回だけ読み、[`MeasurementIndex`] として配る。
//! 付ける・外すが通ったら、その一覧を書き換えて、札と欄を合わせる。

use deck_api::{AttachedMeasurement, MeasurementTarget};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::measurement::{self as m, ContractForm};
use crate::view::time::local_time;

/// 付いている契約の一覧。読み終わるまでは `None`。読めなかったときは理由。
#[derive(Clone, Copy)]
pub struct MeasurementIndex {
    items: RwSignal<Option<Vec<AttachedMeasurement>>>,
    error: RwSignal<Option<String>>,
}

impl MeasurementIndex {
    /// 一覧を読み始めて、下の画面に配る。
    pub fn provide() -> Self {
        let index = MeasurementIndex {
            items: RwSignal::new(None),
            error: RwSignal::new(None),
        };
        spawn_local(async move {
            match client::fetch_measurement_contracts().await {
                Ok(list) => {
                    index.items.try_set(Some(list.items));
                }
                Err(failed) => {
                    index
                        .error
                        .try_set(Some(format!("計測の契約を取得できません：{failed}")));
                }
            }
        });
        provide_context(index);
        index
    }

    fn get(self, target: &MeasurementTarget) -> Option<AttachedMeasurement> {
        self.items
            .with(|items| m::attached_to(items.as_deref()?, target).cloned())
    }

    fn put(self, attached: AttachedMeasurement) {
        self.items.update(|items| {
            let items = items.get_or_insert_with(Vec::new);
            items.retain(|item| item.target != attached.target);
            items.push(attached);
        });
    }

    fn drop_target(self, target: &MeasurementTarget) {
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
    let attached = Memo::new(move |_| target.with_value(|t| index.get(t)));
    let editing = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let problems = RwSignal::new(Vec::<String>::new());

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
                    <button type="button" on:click=start data-ui="measurement-attach">"付ける"</button>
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
                        <button type="button" disabled=move || busy.get() on:click=start data-ui="measurement-edit">
                            "付け直す"
                        </button>
                        <button
                            type="button"
                            disabled=move || busy.get()
                            on:click=move |_| confirming.set(true)
                            data-ui="measurement-remove"
                        >
                            "外す"
                        </button>
                    </div>
                    {move || confirming.get().then(|| view! {
                        <div class="measurement-confirm" role="group" aria-label="計測の契約を外す">
                            <p class="hint">"外すと、この契約で測った候補を判定する基準がなくなります。"</p>
                            <div class="actions">
                                <button type="button" disabled=move || busy.get() on:click=remove>"外す"</button>
                                <button type="button" on:click=move |_| confirming.set(false)>"やめる"</button>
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
                    <select on:change=move |ev| higher.set(event_target_value(&ev) == "higher")>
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
                        on:input=move |ev| forbidden.set(event_target_value(&ev))
                    ></textarea>
                    <span class="hint">{m::forbidden_hint()}</span>
                </label>
                <label class="measurement-field">
                    "採る条件"
                    <select on:change=move |ev| rule.set(m::rule_of(&event_target_value(&ev)))>
                        {m::RULES.into_iter().map(|(r, value, label)| view! {
                            <option value=value selected=move || rule.get() == r>{label}</option>
                        }).collect_view()}
                    </select>
                </label>
                <div class="actions">
                    <button type="submit" class="primary" disabled=move || busy.get()>
                        {move || if attached.with(Option::is_some) { "付け直す" } else { "付ける" }}
                    </button>
                    <button type="button" on:click=move |_| editing.set(false)>"やめる"</button>
                </div>
            </form>
        })
    };
    let key = target.with_value(|t| match t {
        MeasurementTarget::Idea(id) => format!("idea-{}", id.0),
        MeasurementTarget::Track(id) => format!("track-{}", id.0),
    });
    view! {
        <details class="fold" data-ui="measurement" data-ui-key=key>
            <summary>{summary}</summary>
            {move || index.error.get().map(|e| view! { <p class="notice notice-error">{e}</p> })}
            {move || {
                let loaded = index.items.with(Option::is_some) || index.error.with(Option::is_some);
                (!loaded).then(|| view! { <p class="weak">"読み込み中…"</p> })
            }}
            {move || index.items.with(Option::is_some).then(|| view! { {shown} {edit} })}
            {move || {
                let found = problems.get();
                (!found.is_empty()).then(|| view! {
                    <ul class="notice notice-error measurement-problems" role="alert">
                        {found.into_iter().map(|p| view! { <li>{p}</li> }).collect_view()}
                    </ul>
                })
            }}
        </details>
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
                on:input=move |ev| value.set(event_target_value(&ev))
            />
        </label>
    }
}
