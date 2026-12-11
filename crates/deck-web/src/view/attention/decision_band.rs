//! Deck の一番上に出す判断待ちの帯。スマホで開いてすぐ、スクロールせずに許可・選択を押せるようにする。
//! 一覧は `snapshot.attention` をそのまま読むので、出来事が届けば、全体の取り直しを待たずに出る。
//! 一覧の画面（判断待ち）と同じ並び（急ぐもの、新しいものの順）と回答の欄（`AnswerPanel`）を使う。
//! スヌーズ中のものは出さず、数えない。

use deck_api::{AttentionId, AttentionItem, AttentionKind};
use leptos::prelude::*;

use crate::cards;
use crate::route;
use crate::sync::Shared;
use crate::view::answer::{AnswerPanel, HeldNotices};
use crate::view::snooze::{self as snoozing, SnoozeControl};
use crate::view::time::now;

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

#[component]
fn DecisionRow(row: Row) -> impl IntoView {
    let Row { item, origin } = row;
    let shown = display(&item);
    let meta = format!(
        "{}{origin}・{}",
        shown.kind_label,
        cards::ago(item.created_at, now())
    );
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
                {super::ask_view(item.kind, shown.title, "attention-ask decision-ask")}
                <AnswerPanel item=item.clone() />
                <SnoozeControl item=item />
            </article>
        </li>
    }
}
