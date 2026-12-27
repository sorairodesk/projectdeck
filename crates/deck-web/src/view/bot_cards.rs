//! bot の返答の下に出す、Deck への書き込みのカード。決め方は [`crate::bot_cards`]。

use std::sync::Arc;

use deck_api::{ConversationMessage, SessionId};
use leptos::prelude::*;

use crate::bot_cards::{self, BotCard, Link, Results};
use crate::chat;
use crate::sync::Shared;
use crate::view::session::RowItem;
use crate::view::small::{Memo, memo};

/// 1つの発言の中の書き込みごとにカードを出す。なければ何も出さない。
#[component]
pub fn BotCards(
    shared: Shared,
    message: Arc<ConversationMessage>,
    results: Memo<Results>,
) -> impl IntoView {
    let message = StoredValue::new(message);
    view! {
        <CardList shared=shared messages=Signal::derive(move || vec![message.get_value()]) results=results />
    }
}

/// ツールだけの発言をたたんだ行（[`chat::Row::Quiet`]）の書き込みのカード。bot の書き込みは
/// ツールだけの発言に入ることが多く、たたんだ中に埋もれないよう、たたんだ行の下に出す。
/// 行は後から伸びるので、`first`（行の最初の発言）で今の行を引き直す。
#[component]
pub fn QuietBotCards(
    shared: Shared,
    first: (SessionId, u32),
    rows: Memo<Vec<chat::Row<RowItem>>>,
    results: Memo<Results>,
) -> impl IntoView {
    let messages = Signal::derive(move || {
        rows.with(|rows| {
            rows.iter()
                .find_map(|row| match row {
                    chat::Row::Quiet(list) if list[0].0 == first.0 && list[0].1.seq == first.1 => {
                        Some(list.iter().map(|(_, m)| m.clone()).collect::<Vec<_>>())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        })
    });
    view! { <CardList shared=shared messages=messages results=results /> }
}

/// 発言の並びの中の書き込みごとにカードを出す。状態は描くたびにスナップショットから引き直す。
#[component]
fn CardList(
    shared: Shared,
    messages: Signal<Vec<Arc<ConversationMessage>>>,
    results: Memo<Results>,
) -> impl IntoView {
    let written = memo(move |_| {
        let list = messages.get();
        results.with(|r| {
            list.iter()
                .flat_map(|m| bot_cards::written(m, r))
                .collect::<Vec<_>>()
        })
    });
    move || {
        let list = written.get();
        (!list.is_empty()).then(|| {
            view! {
                <li class="bot-cards" aria-label="bot の書き込み">
                    {list
                        .into_iter()
                        .map(|w| {
                            let card = memo(move |_| {
                                shared.snapshot.with(|s| {
                                    s.as_ref().map(|s| bot_cards::card(&w, s))
                                })
                            });
                            move || card.get().map(|card| view! { <CardView card=card /> })
                        })
                        .collect_view()}
                </li>
            }
        })
    }
}

#[component]
fn CardView(card: BotCard) -> impl IntoView {
    let BotCard {
        kind,
        title,
        status,
        tone,
        pending,
        link,
    } = card;
    let class = if pending {
        format!("bot-card bot-card-pending {tone}")
    } else {
        format!("bot-card {tone}")
    };
    view! {
        <div class=class data-ui="bot-card">
            <span class="chip">{kind}</span>
            <span class="bot-card-title">{title}</span>
            <span class="badge">{status}</span>
            {link.map(|Link { href, label, external }| {
                if external {
                    view! { <a href=href target="_blank" rel="noopener noreferrer">{label}</a> }.into_any()
                } else {
                    view! { <a href=href>{label}</a> }.into_any()
                }
            })}
        </div>
    }
}
