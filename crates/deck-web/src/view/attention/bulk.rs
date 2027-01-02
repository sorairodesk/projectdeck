//! 判断待ちの画面の、Idea の提案をまとめて判断する欄（#203）。扱うのは `suggestion` の付いた問いだけで、
//! ほかの判断待ちと権限の確認は混ぜない。段と送り直しの決まりは [`crate::answer::suggestion`]。

use std::collections::HashSet;

use deck_api::{AttentionId, AttentionItem};
use leptos::prelude::*;

use crate::answer::suggestion::{self as logic, Batch, Stage, Target};
use crate::client;
use crate::sync::Shared;
use crate::view::lazy_part::{Part, split_fn};
use crate::view::small::{For, Memo, change_fn, click_fn, spawn_local};

/// 欄の状態。部品を読み直しても、選びかけと結果が消えないように、画面の側で持つ。
#[derive(Clone, Copy)]
pub(super) struct Bulk {
    /// 選んだ判断待ち。最初は何も選ばない。
    selected: RwSignal<HashSet<AttentionId>>,
    reason: RwSignal<String>,
    stage: RwSignal<Stage>,
}

impl Bulk {
    pub(super) fn new() -> Self {
        Self {
            selected: RwSignal::new(HashSet::new()),
            reason: RwSignal::new(String::new()),
            stage: RwSignal::new(Stage::default()),
        }
    }

    /// 提案がないときも、確かめや結果を出している間は欄を残す。
    pub(super) fn busy(self) -> bool {
        self.stage.with(|stage| !stage.is_pick())
    }

    /// 選んだ件で確かめを出す。1件も選んでいなければ何もしない。
    fn ask(self, shared: Shared, items: Memo<Vec<AttentionItem>>, index: u32) {
        let targets: Vec<Target> = self.selected.with_untracked(|selected| {
            items.with_untracked(|items| {
                items
                    .iter()
                    .filter(|item| selected.contains(&item.id))
                    .map(|item| Target {
                        title: title(shared, item),
                        item: item.clone(),
                        key: client::new_key(),
                        result: None,
                    })
                    .collect()
            })
        });
        if !targets.is_empty() {
            let reason = self.reason.get_untracked();
            self.stage.set(Stage::Confirm(Batch {
                index,
                reason,
                targets,
            }));
        }
    }

    /// 1件ずつ順に送る。
    fn send(self) {
        let Some(targets) = self.stage.try_update(Stage::start).flatten() else {
            return;
        };
        let Some(answer) = self.stage.with_untracked(|stage| match stage {
            Stage::Sending(batch) => Some(batch.answer()),
            _ => None,
        }) else {
            return;
        };
        spawn_local(async move {
            for target in targets {
                let id = target.item.id.clone();
                let result = match target.item.answer_request(answer.clone(), target.key) {
                    Ok(request) => client::answer_attention(&id, &request)
                        .await
                        .map(|_| ())
                        .map_err(|failure| failure.to_string()),
                    Err(why) => Err(why.to_owned()),
                };
                // 送っている間に画面を移っても、残りは送る。
                self.stage.try_update(|stage| stage.record(&id, result));
            }
        });
    }

    fn close(self) {
        self.selected.update(HashSet::clear);
        self.reason.set(String::new());
        self.stage.set(Stage::Pick);
    }
}

/// Track の題。状態にまだなければ、問いの文。
fn title(shared: Shared, item: &AttentionItem) -> String {
    let track = item.suggestion.as_ref().map(|s| &s.track);
    shared
        .snapshot
        .with_untracked(|s| {
            let card = s.as_ref()?.tracks.iter();
            card.map(|card| &card.track)
                .find(|t| Some(&t.id) == track)
                .map(|t| t.title.clone())
        })
        .unwrap_or_else(|| item.ask.clone())
}

#[component]
pub(super) fn SuggestionBulk(
    shared: Shared,
    items: Memo<Vec<AttentionItem>>,
    bulk: Bulk,
) -> impl IntoView {
    Part::new("まとめて判断する欄").show(move || bulk_panel(shared, items, bulk))
}

split_fn! {
    /// 提案があるときにだけ要るので、WASM を分けるビルドでは別の WASM から読む（#520）。
    fn bulk_panel(shared: Shared, items: Memo<Vec<AttentionItem>>, bulk: Bulk) -> AnyView {
        view! { <Panel shared=shared items=items bulk=bulk /> }.into_any()
    }
}

#[component]
fn Panel(shared: Shared, items: Memo<Vec<AttentionItem>>, bulk: Bulk) -> impl IntoView {
    view! {
        <section class="card suggestion-bulk" data-ui="suggestion-bulk" aria-label="Idea の提案をまとめて判断">
            <h3>"Idea の提案をまとめて判断"</h3>
            {move || match bulk.stage.get() {
                Stage::Pick => pick_view(shared, items, bulk),
                Stage::Confirm(batch) => confirm_view(bulk, batch),
                Stage::Sending(batch) => view! {
                    <p role="status">{format!("{} 件を順に送っています…", batch.targets.len())}</p>
                }
                .into_any(),
                Stage::Done(batch) => done_view(bulk, &batch),
            }}
        </section>
    }
}

fn pick_view(shared: Shared, items: Memo<Vec<AttentionItem>>, bulk: Bulk) -> AnyView {
    // 今出ている提案のうち、選んである件数。閉じた判断待ちは数えない。
    let count = move || {
        bulk.selected.with(|selected| {
            items.with(|items| items.iter().filter(|i| selected.contains(&i.id)).count())
        })
    };
    let choose = move |index: u32, label: &'static str| {
        view! {
            <button
                type="button"
                disabled=move || count() == 0
                on:click=click_fn(move |_| bulk.ask(shared, items, index))
            >
                {move || format!("選んだ {} 件を{label}", count())}
            </button>
        }
    };
    view! {
        <p class="weak">{logic::NOTE}</p>
        <ul class="suggestion-bulk-list">
            <For
                each=move || items.get()
                key=|item| item.id.0.clone()
                children=move |item| {
                    let label = item.suggestion.as_ref().map_or_else(String::new, |s| {
                        format!("確度 {}%・{}", s.confidence, logic::recommend_label(s.recommend))
                    });
                    let (id, checked) = (item.id.clone(), item.id.clone());
                    view! {
                        <li>
                            <label>
                                <input
                                    type="checkbox"
                                    prop:checked=move || bulk.selected.with(|s| s.contains(&checked))
                                    on:change=change_fn(move |ev| {
                                        let on = event_target_checked(&ev);
                                        bulk.selected.update(|s| {
                                            if on {
                                                s.insert(id.clone());
                                            } else {
                                                s.remove(&id);
                                            }
                                        });
                                    })
                                />
                                <span>{title(shared, &item)}</span>
                                <span class="chip">{label}</span>
                            </label>
                        </li>
                    }
                }
            />
        </ul>
        <textarea
            class="draft-text"
            rows="2"
            placeholder="選んだ理由（任意。選んだ件すべてに記録します）"
            aria-label="まとめて判断する理由"
            prop:value=move || bulk.reason.get()
            on:input=change_fn(move |ev| bulk.reason.set(event_target_value(&ev)))
        ></textarea>
        <div class="actions">
            {choose(logic::APPROVE, "精査済みにする")}
            {choose(logic::REJECT, "精査済みにしない")}
        </div>
    }
    .into_any()
}

fn decision_label(index: u32) -> &'static str {
    if index == logic::APPROVE {
        "精査済みにする"
    } else {
        "精査済みにしない"
    }
}

fn confirm_view(bulk: Bulk, batch: Batch) -> AnyView {
    let head = format!(
        "次の {} 件を「{}」で答えます。",
        batch.targets.len(),
        decision_label(batch.index)
    );
    let reason = batch.reason.trim();
    let reason = (!reason.is_empty()).then(|| format!("理由：{reason}"));
    view! {
        <div role="status">
            <p>{head}</p>
            <ul>
                {batch.targets.into_iter().map(|t| view! { <li>{t.title}</li> }).collect_view()}
            </ul>
            {reason.map(|text| view! { <p class="weak">{text}</p> })}
        </div>
        <div class="actions">
            <button type="button" class="primary" on:click=click_fn(move |_| bulk.send())>
                "この内容で答える"
            </button>
            <button type="button" on:click=click_fn(move |_| bulk.stage.set(Stage::Pick))>
                "選び直す"
            </button>
        </div>
    }
    .into_any()
}

fn done_view(bulk: Bulk, batch: &Batch) -> AnyView {
    let (done, failed) = batch.outcome();
    let label = decision_label(batch.index);
    let retry = !failed.is_empty();
    let done = (!done.is_empty()).then(|| {
        view! {
            <div role="status" data-ui="suggestion-bulk-done">
                <p>{format!("「{label}」で答えた：{} 件", done.len())}</p>
                <ul>{done.into_iter().map(|t| view! { <li>{t}</li> }).collect_view()}</ul>
            </div>
        }
    });
    let failed = retry.then(|| {
        view! {
            <div class="notice notice-error" role="alert" data-ui="suggestion-bulk-failed">
                <p>{format!("答えられなかった：{} 件", failed.len())}</p>
                <ul>
                    {failed
                        .into_iter()
                        .map(|(t, why)| view! { <li>{format!("{t}：{why}")}</li> })
                        .collect_view()}
                </ul>
            </div>
        }
    });
    view! {
        {done}
        {failed}
        <div class="actions">
            {retry.then(|| view! {
                <button type="button" class="primary" on:click=click_fn(move |_| bulk.send())>
                    "失敗した分をやり直す"
                </button>
            })}
            <button type="button" on:click=click_fn(move |_| bulk.close())>"閉じる"</button>
        </div>
    }
    .into_any()
}
