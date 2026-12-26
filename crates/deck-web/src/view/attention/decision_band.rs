//! Deck の一番上に出す判断待ちの帯。スマホで開いてすぐ、スクロールせずに許可・選択を押せるようにする。
//! 一覧は `snapshot.attention` をそのまま読むので、出来事が届けば、全体の取り直しを待たずに出る。
//! 一覧の画面（判断待ち）と同じ並び（急ぐもの、新しいものの順）と回答の欄（`AnswerPanel`）を使う。
//! スヌーズ中のものは出さず、数えない。
//!
//! 知らせ直しても答えのない判断待ち（#237）は、知らせ直しの履歴（`GET /v2/renotify-log`）を読んで、今の
//! 並びより前に固定し、「知らせ直し n 回・○時間待ち」を添える。送れずに諦めた回も数える。履歴は帯を
//! 開いたときと、判断待ちの顔ぶれが変わったとき（出来事が届いたとき）に読み直し、読めなければ今の
//! 並びのまま出す。答えれば帯から消えるので、固定も一緒に外れる。
//!
//! 看板の上の注意の予算（#272）の1行（[`AttentionBudgetLine`]）もここに置く。こちらはスヌーズ中も含めて
//! 開いている数を数える（溜まっている量を見るため）。判断待ちが上限に届いて新しい作業の始まりを止めて
//! いる企画があれば、その企画と戻る条件も続けて出す。

use std::collections::HashMap;

use deck_api::{AttentionId, AttentionItem, AttentionKind, HeldProject};
use leptos::prelude::*;

use crate::answer::renotified::{Renotified, pin_first, renotified, renotified_text};
use crate::answer::{band_fields, budget_line, held_line, row_key};
use crate::client;
use crate::route;
use crate::sort::SmallSort;
use crate::sync::Shared;
use crate::view::answer::{AnswerPanel, HeldNotices};
use crate::view::small::{For, Show, effect, follow, memo, spawn_local};
use crate::view::snooze::{self as snoozing, SnoozeControl};
use crate::view::time::{now, utc_offset_secs};
use crate::{attention_merge, cards};

use super::display;

/// 帯に並べる件数の上限。残りは判断待ちの画面で見る。
const SHOWN: usize = 3;

#[derive(Clone, PartialEq)]
struct Row {
    item: AttentionItem,
    origin: String,
    /// 知らせ直した回がある（先頭に寄せる）。添える文は行の中で履歴から読む（答えの書きかけを消さないように、
    /// 行を作り直さない）。
    pinned: bool,
}

#[component]
pub fn DecisionBand(shared: Shared) -> impl IntoView {
    // 知らせ直しの履歴のまとめ。読めないあいだは空（今の並びのまま）。
    let renotify = RwSignal::new(HashMap::<AttentionId, Renotified>::new());
    let rows = memo(move |_| {
        let rows = shared.snapshot.with(|s| {
            let Some(s) = s else {
                return Vec::new();
            };
            renotify.with(|seen| {
                snoozing::shown(s)
                    .into_iter()
                    .map(|item| Row {
                        origin: attention_merge::origin(s, item),
                        pinned: seen.contains_key(&item.id),
                        item: item.clone(),
                    })
                    .collect::<Vec<_>>()
            })
        });
        pin_first(rows, |row| row.pinned)
    });
    // 帯に出る判断待ちの顔ぶれ。変わったら（出来事が届いて開いた・閉じた）履歴を読み直す。
    let ids = memo(move |_| {
        let mut ids: Vec<AttentionId> =
            rows.with(|rows| rows.iter().map(|r| r.item.id.clone()).collect());
        ids.small_sort();
        ids
    });
    effect(move |_| {
        if ids.with(Vec::is_empty) {
            return;
        }
        spawn_local(async move {
            if let Ok(log) = client::fetch_renotify_log().await {
                renotify.set(renotified(&log));
            }
        });
    });
    let total = memo(move |_| rows.with(Vec::len));
    let shown =
        memo(move |_| rows.with(|rows| rows.iter().take(SHOWN).cloned().collect::<Vec<_>>()));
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
                        key=|row| row_key(&row.item)
                        children=move |row| view! { <DecisionRow row=row renotify=renotify /> }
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
    let open = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map(|s| {
                let mut ids: Vec<AttentionId> = s.attention.iter().map(|a| a.id.clone()).collect();
                ids.small_sort();
                let oldest = s.attention.iter().map(|a| a.created_at).min();
                (ids, oldest)
            })
        })
    });
    let answered = RwSignal::new(None::<u32>);
    // 判断待ちが多いので新しい作業の始まりを止めている企画（#272）。読めなければ出さない。
    let held = RwSignal::new(Vec::<HeldProject>::new());
    effect(move |_| {
        // 顔ぶれが変わったときだけ取り直す（`open` は値が同じなら知らせない）。
        if open.with(Option::is_none) {
            return;
        }
        follow(open);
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
fn DecisionRow(row: Row, renotify: RwSignal<HashMap<AttentionId, Renotified>>) -> impl IntoView {
    let Row { item, origin, .. } = row;
    let (key, created_at) = (item.id.clone(), item.created_at);
    let renotified = move || {
        renotify.with(|seen| seen.get(&key).copied()).map(|seen| {
            let text = renotified_text(seen, created_at.secs_until(now()));
            view! { <span class="chip chip-warn decision-renotified" data-ui="decision-renotified">{text}</span> }
        })
    };
    let shown = display(&item);
    let meta = format!(
        "{}{origin}・{}",
        shown.kind_label,
        cards::ago(item.created_at, now())
    );
    // 正式パックの対象（`display.explained`）では、すぐ下の回答の欄が見せた版の問いを描くので、ここには出さない。
    let fields = band_fields(&item);
    let missing = fields.missing.map(super::missing_chip_text);
    let kind = item.kind;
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
                {renotified}
                {missing}
                {fields.ask.map(|ask| super::ask_view(kind, ask, "attention-ask decision-ask"))}
                <AnswerPanel item=item.clone() />
                <SnoozeControl item=item />
            </article>
        </li>
    }
}
