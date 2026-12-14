//! Deck の一番上に出す判断待ちの帯。スマホで開いてすぐ、スクロールせずに許可・選択を押せるようにする。
//! 一覧は `snapshot.attention` をそのまま読むので、出来事が届けば、全体の取り直しを待たずに出る。
//! 一覧の画面（判断待ち）と同じ並び（急ぐもの、新しいものの順）と回答の欄（`AnswerPanel`）を使う。
//! スヌーズ中のものは出さず、数えない。
//!
//! 看板の上の注意の予算（#272）の1行（[`AttentionBudgetLine`]）もここに置く。こちらはスヌーズ中も含めて
//! 開いている数を数える（溜まっている量を見るため）。判断待ちが上限に届いて新しい作業の始まりを止めて
//! いる企画があれば、その企画と戻る条件も続けて出す。

use deck_api::{AttentionId, AttentionItem, AttentionKind, HeldProject};
use leptos::prelude::*;

use crate::answer::{budget_line, held_line};
use crate::cards;
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::view::answer::{AnswerPanel, HeldNotices};
use crate::view::snooze::{self as snoozing, SnoozeControl};
use crate::view::time::{now, utc_offset_secs};
use wasm_bindgen_futures::spawn_local;

use super::display;

/// 帯に並べる件数の上限。残りは判断待ちの画面で見る。
const SHOWN: usize = 3;

#[derive(Clone, PartialEq)]
struct Row {
    item: AttentionItem,
    origin: String,
}

#[component]
pub fn DecisionBand(shared: Shared) -> impl IntoView {
    let rows = Memo::new(move |_| {
        shared.snapshot.with(|s| {
            let Some(s) = s else {
                return Vec::new();
            };
            snoozing::shown(s)
                .into_iter()
                .map(|item| Row {
                    origin: cards::attention_origin(s, item),
                    item: item.clone(),
                })
                .collect::<Vec<_>>()
        })
    });
    let total = Memo::new(move |_| rows.with(Vec::len));
    let shown =
        Memo::new(move |_| rows.with(|rows| rows.iter().take(SHOWN).cloned().collect::<Vec<_>>()));
    view! {
        // 帯が消えても（最後の判断待ちが閉じても）、送らなかった答えの知らせは出す。
        <HeldNotices snapshot=shared.snapshot />
        <Show when=move || total.get() != 0>
            <section class="decision-band" aria-label="判断待ち" data-ui="decision-band">
                <h2 class="decision-head">
                    <span class="decision-title">"判断待ち"</span>
                    <span class="chip chip-warn">{move || total.get()}</span>
                </h2>
                <ul class="decision-items">
                    <For
                        each=move || shown.get()
                        key=|row| row.item.id.clone()
                        children=move |row| view! { <DecisionRow row=row /> }
                    />
                </ul>
                <Show when=move || { total.get() > SHOWN }>
                    <a class="decision-more" href=route::ATTENTION_HREF>
                        {move || format!("ほか {} 件を見る", total.get() - SHOWN)}
                    </a>
                </Show>
            </section>
        </Show>
    }
}

/// 注意の予算の1行：いま開いている判断待ちの数、いちばん古い待ち、今日答えた数。開いている数と古さは
/// スナップショットから（出来事が届けばすぐ変わる）、今日答えた数はサービスの集計から読む。集計は
/// 開いている判断待ちの顔ぶれが変わるたびに取り直す（答えれば閉じて、顔ぶれが変わる）。集計が読めない
/// ときは、今日答えた数だけ省く。
#[component]
pub fn AttentionBudgetLine(shared: Shared) -> impl IntoView {
    let open = Memo::new(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map(|s| {
                let mut ids: Vec<AttentionId> = s.attention.iter().map(|a| a.id.clone()).collect();
                ids.sort();
                let oldest = s.attention.iter().map(|a| a.created_at).min();
                (ids, oldest)
            })
        })
    });
    let answered = RwSignal::new(None::<u32>);
    // 判断待ちが多いので新しい作業の始まりを止めている企画（#272）。読めなければ出さない。
    let held = RwSignal::new(Vec::<HeldProject>::new());
    Effect::new(move |_| {
        // 顔ぶれが変わったときだけ取り直す（`open` は値が同じなら知らせない）。
        if open.with(Option::is_none) {
            return;
        }
        open.track();
        spawn_local(async move {
            if let Ok(stats) = client::fetch_attention_stats(utc_offset_secs()).await {
                answered.set(stats.budget.map(|budget| budget.answered_today));
            }
            if let Ok(limits) = client::fetch_attention_limits().await {
                held.set(limits.held);
            }
        });
    });
    let held_lines = move || {
        let names = shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.projects
                        .iter()
                        .map(|p| (p.id.clone(), p.name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        held.get()
            .into_iter()
            .map(|h| {
                let name = names
                    .iter()
                    .find(|(id, _)| *id == h.project)
                    .map_or_else(|| h.project.0.clone(), |(_, name)| name.clone());
                let href = route::settings_href(&h.project);
                view! {
                    <a class="weak attention-held" data-ui="attention-held" href=href>
                        {held_line(&name, h.open, h.limit)}
                    </a>
                }
            })
            .collect_view()
    };
    let line = move || {
        open.with(|open| {
            open.as_ref().map(|(ids, oldest)| {
                let oldest = oldest.map(|at| cards::ago(at, now()));
                budget_line(ids.len(), oldest.as_deref(), answered.get())
            })
        })
    };
    view! {
        <Show when=move || open.with(Option::is_some)>
            <span class="weak attention-budget" data-ui="attention-budget" aria-label="注意の予算">
                {line}
            </span>
            {held_lines}
        </Show>
    }
}

#[component]
fn DecisionRow(row: Row) -> impl IntoView {
    let Row { item, origin } = row;
    let shown = display(&item);
    let meta = format!(
        "{}{origin}・{}",
        shown.kind_label,
        cards::ago(item.created_at, now())
    );
    let missing = super::missing_chip(&shown);
    let id: AttentionId = item.id.clone();
    let class = if item.kind == AttentionKind::Permission {
        "card attention-card attention-permission decision-card"
    } else {
        "card attention-card decision-card"
    };
    view! {
        <li>
            <article class=class data-ui="decision-card" data-ui-key=id.0>
                <span class="weak">{meta}</span>
                {missing}
                {super::ask_view(item.kind, shown.title, "attention-ask decision-ask")}
                <AnswerPanel item=item.clone() />
                <SnoozeControl item=item />
            </article>
        </li>
    }
}
