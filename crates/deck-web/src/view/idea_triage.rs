//! Idea の列のカードの、保留と見送りの欄（#163）。採用は今までどおり Todo に移す。
//!
//! どちらもサービスがつないだ Issue にコメントを書く（決まりは docs/github.md「Idea の精査・保留・見送り」）。
//! 書けるとカードは出来事で作り直される（見送りならしまわれて列から消える）ので、この欄の信号は
//! `try_set` で触る。

use deck_api::{
    TRIAGE_REASON_MAX_CHARS, Timestamp, TrackId, TriageDecision, TriageDecline, TriageHold,
};
use js_sys::Date;
use leptos::prelude::*;

use crate::base::RetryKey;
use crate::cards;
use crate::client;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{Show, change_fn, click_fn, spawn_local};
use crate::view::time::{local_date, now};

/// 保留の期限の初めの値（今日から何日後か）。
const DEFAULT_HOLD_DAYS: i64 = 14;
/// 選べる期限の先（今日から何日後まで）。
const MAX_HOLD_DAYS: i64 = 2 * 366;

/// 今から `days` 日後の、ブラウザの時間帯での日付の入力の値。
pub(crate) fn day_after(days: i64) -> String {
    let today = now();
    let at = Timestamp::from_unix_secs(today.unix_secs() + days * 86_400).unwrap_or(today);
    let day = local_date(at);
    cards::day_value(day.year, day.month, day.day)
}

/// 日付の入力の値を、ブラウザの時間帯でのその日の 0 時にする。夏時間のある時間帯でも、その日の時差で
/// 決まる。読めなければ `None`。
pub(crate) fn day_start(value: &str) -> Option<Timestamp> {
    let (y, m, d) = cards::parse_day(value)?;
    let midnight = Date::new_with_year_month_day(y, m as i32 - 1, d as i32);
    Timestamp::from_unix_secs((midnight.get_time() / 1000.0).floor() as i64)
}

/// 保留と見送りの欄。開くまでは1行に畳んでおく。
#[component]
pub fn IdeaTriagePanel(
    track: String,
    /// 続いている保留の期限。あれば、日付の初めの値をその日にする。
    held_until: Option<Timestamp>,
    /// 理由の欄に初めから入れておく文（一括の判定の理由）。
    #[prop(optional)]
    first_reason: String,
) -> impl IntoView {
    let first_day = move || match held_until {
        Some(until) => {
            let day = local_date(until);
            cards::day_value(day.year, day.month, day.day)
        }
        None => day_after(DEFAULT_HOLD_DAYS),
    };
    let date = RwSignal::new(first_day());
    // 選べる日付の範囲。開くたびに今日から作り直す（看板は開いたまま日をまたぐ）。
    let min = RwSignal::new(day_after(1));
    let max = RwSignal::new(day_after(MAX_HOLD_DAYS));
    let reason = RwSignal::new(first_reason);
    let busy = RwSignal::new(false);
    // 見送りは取り消しにくいので、別のボタンで確かめる。確かめのボタンは「見送る…」と同じ場所に
    // 置かないので、2回押しでは送らない。
    let confirming = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let written = RwSignal::new(None::<&'static str>);
    let retry = StoredValue::new(RetryKey::<TriageDecision>::default());
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));

    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        if !details.has_attribute("open") {
            return;
        }
        min.set(day_after(1));
        max.set(day_after(MAX_HOLD_DAYS));
        // 日付の値は同じ形（YYYY-MM-DD）なので、文字の順がそのまま日付の順。
        if date.with_untracked(|d| d.as_str() < min.with_untracked(|m| m.clone()).as_str()) {
            date.set(day_after(DEFAULT_HOLD_DAYS));
        }
    };
    let send = move |decision: TriageDecision, done: &'static str| {
        if busy.get_untracked() {
            return;
        }
        let track = track.get_value();
        let mut key = None;
        retry.update_value(|r| key = Some(r.key_for(&decision, client::new_key)));
        let Some(key) = key else { return };
        busy.set(true);
        error.set(None);
        written.set(None);
        spawn_local(async move {
            match client::triage_track(&track, decision, key).await {
                Ok(_) => {
                    retry.try_update_value(RetryKey::clear);
                    reason.try_set(String::new());
                    written.try_set(Some(done));
                }
                Err(failed) => {
                    error.try_set(Some(format!("書けません：{failed}")));
                }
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
        let Some(until) = day_start(&date.get_untracked()) else {
            error.set(Some("戻す日付を選んでください".into()));
            return;
        };
        if until <= now() {
            error.set(Some("戻す日付は明日以降にしてください".into()));
            return;
        }
        send(
            TriageDecision::Hold(TriageHold {
                until,
                reason: reason_value(),
            }),
            "保留を Issue に書いた",
        );
    };
    let decline = move |_| {
        send(
            TriageDecision::Decline(TriageDecline {
                reason: reason_value(),
            }),
            "見送りを Issue に書いた",
        );
    };

    view! {
        <details class="fold idea-triage" data-ui="idea-triage" data-ui-key=key on:toggle=open>
            <summary>"保留・見送り"</summary>
            <p class="hint">
                "つないだ Issue にコメントを書く。保留したカードは、選んだ日になるか、Deck の名義で Issue にふつうのコメントを書くと戻る（AI の精査では戻らない）。見送りは Issue を閉じずに「見送り」ラベルを付け、カードをしまう"
            </p>
            <textarea
                class="draft-text"
                rows="2"
                maxlength=TRIAGE_REASON_MAX_CHARS
                placeholder="理由（任意。Issue のコメントに書く）"
                aria-label="保留か見送りの理由"
                data-ui="idea-triage-reason"
                prop:value=move || reason.get()
                on:input=change_fn(move |ev| reason.set(event_target_value(&ev)))
                disabled=move || busy.get()
            ></textarea>
            <div class="actions">
                <input
                    type="date"
                    min=move || min.get()
                    max=move || max.get()
                    aria-label="Idea に戻す日"
                    data-ui="idea-triage-date"
                    prop:value=move || date.get()
                    on:input=change_fn(move |ev| date.set(event_target_value(&ev)))
                    disabled=move || busy.get()
                />
                <button
                    type="button"
                    data-ui="idea-hold"
                    disabled=move || busy.get()
                    on:click=click_fn(hold)
                >
                    "この日まで保留"
                </button>
            </div>
            <div class="actions" aria-live="polite">
                <Show
                    when=move || confirming.get()
                    fallback=move || view! {
                        <button
                            type="button"
                            data-ui="idea-decline"
                            disabled=move || busy.get()
                            on:click=click_fn(move |_| confirming.set(true))
                        >
                            "見送る…"
                        </button>
                    }
                >
                    <button
                        type="button"
                        data-ui="idea-decline-cancel"
                        disabled=move || busy.get()
                        on:click=click_fn(move |_| confirming.set(false))
                    >
                        "やめる"
                    </button>
                    <button
                        type="button"
                        class="idea-decline-confirm"
                        data-ui="idea-decline-confirm"
                        disabled=move || busy.get()
                        on:click=click_fn(decline)
                    >
                        "見送る"
                    </button>
                    <span class="weak">"Issue にコメントとラベルを書き、カードをしまう"</span>
                </Show>
            </div>
            {move || written.get().map(|text| view! { <p class="hint" data-ui="idea-triage-done">{text}</p> })}
            {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
        </details>
    }
}
