//! Idea の列のカードの、保留と見送りの欄（#163）。採用は今までどおり Todo に移す。
//!
//! どちらもサービスがつないだ Issue にコメントを書く（決まりは docs/github.md「Idea の精査・保留・見送り」）。
//! 書けるとカードは出来事で作り直される（見送りならしまわれて列から消える）ので、この欄の信号は
//! `try_set` で触る。

use deck_api::{TrackId, TriageDecision, TriageDecline, TriageHold};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::cards;
use crate::client;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::time::{now, utc_offset_secs};

/// 理由の長さの上限（サービスと同じ）。
const REASON_MAX_CHARS: u32 = 2000;
/// 保留の期限の初めの値（今日から何日後か）。
const DEFAULT_HOLD_DAYS: i64 = 14;

/// 保留と見送りの欄。開くまでは1行に畳んでおく。
#[component]
pub fn IdeaTriagePanel(track: String) -> impl IntoView {
    let offset = utc_offset_secs();
    let today = now();
    let tomorrow = cards::local_day(
        deck_api::Timestamp::from_unix_secs(today.unix_secs() + 86_400).unwrap_or(today),
        offset,
    );
    let first = cards::local_day(
        deck_api::Timestamp::from_unix_secs(today.unix_secs() + DEFAULT_HOLD_DAYS * 86_400)
            .unwrap_or(today),
        offset,
    );
    let date = RwSignal::new(first);
    let reason = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    // 見送りは取り消しにくいので、1回目の押下で確かめる。
    let confirming = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));

    let send = move |decision: TriageDecision| {
        let track = track.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            if let Err(failed) = client::triage_track(&track, decision).await {
                error.try_set(Some(format!("書けません：{failed}")));
            }
            busy.try_set(false);
            confirming.try_set(false);
        });
    };
    let reason_value = move || {
        let text = reason.get_untracked().trim().to_owned();
        (!text.is_empty()).then_some(text)
    };
    let hold = move |_| {
        let Some(until) = cards::day_start(&date.get_untracked(), utc_offset_secs()) else {
            error.set(Some("保留の期限の日付を選んでください".into()));
            return;
        };
        if until <= now() {
            error.set(Some("保留の期限は明日以降の日付にしてください".into()));
            return;
        }
        send(TriageDecision::Hold(TriageHold {
            until,
            reason: reason_value(),
        }));
    };
    let decline = move |_| {
        if !confirming.get_untracked() {
            confirming.set(true);
            return;
        }
        send(TriageDecision::Decline(TriageDecline {
            reason: reason_value(),
        }));
    };

    view! {
        <details class="fold idea-triage" data-ui="idea-triage" data-ui-key=key>
            <summary>"保留・見送り"</summary>
            <p class="hint">
                "つないだ Issue にコメントを書く。保留は期限の日か、Deck の名義で Issue にふつうのコメントを書くと戻る（AI の精査では戻らない）。見送りは Issue を閉じずに「見送り」ラベルを付け、カードをしまう"
            </p>
            <textarea
                class="draft-text"
                rows="2"
                maxlength=REASON_MAX_CHARS
                placeholder="理由（任意。Issue のコメントに書く）"
                aria-label="保留か見送りの理由"
                data-ui="idea-triage-reason"
                prop:value=move || reason.get()
                on:input=move |ev| reason.set(event_target_value(&ev))
                disabled=move || busy.get()
            ></textarea>
            <div class="actions">
                <input
                    type="date"
                    min=tomorrow
                    aria-label="保留の期限（この日まで寝かせる）"
                    data-ui="idea-triage-date"
                    prop:value=move || date.get()
                    on:input=move |ev| date.set(event_target_value(&ev))
                    disabled=move || busy.get()
                />
                <button
                    type="button"
                    data-ui="idea-hold"
                    disabled=move || busy.get()
                    on:click=hold
                >
                    "この日まで保留"
                </button>
            </div>
            <div class="actions">
                <button
                    type="button"
                    class:idea-decline-confirm=move || confirming.get()
                    data-ui="idea-decline"
                    disabled=move || busy.get()
                    on:click=decline
                >
                    {move || if confirming.get() { "本当に見送る" } else { "見送る" }}
                </button>
                <Show when=move || confirming.get()>
                    <button
                        type="button"
                        data-ui="idea-decline-cancel"
                        disabled=move || busy.get()
                        on:click=move |_| confirming.set(false)
                    >
                        "やめる"
                    </button>
                </Show>
            </div>
            {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
        </details>
    }
}
