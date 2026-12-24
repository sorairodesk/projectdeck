//! bot の一時停止の、分けた WASM に置く分：状態を聞く所と、欄と帯の中身。いつ押せるか、食い違ったときに
//! どうするかは `crate::bot_control`。
//!
//! 状態は全体の状態（`StateSnapshot`）にも出来事にも入らないので、間をおいてサービスへ聞く。画面が隠れて
//! いる間は聞かない。

use deck_api::{
    BotConfirm, BotControlStatus, BotOperation, BotPhase, BotUnresolvedView, Timestamp,
};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use super::{BotControl, Part, pause_icon};
use crate::base::Connection;
use crate::bot_control::{Band, Control, Message, Step};
use crate::browser;
use crate::client;
use crate::view::palette::focus_when_shown;
use crate::view::small::{Show, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::local_time;

/// 欄に続けて並べる項目の数。残りは畳む。
const SHOWN_ITEMS: usize = 5;

/// 二度押しとみなす間（ミリ秒）。
const TWICE_MS: f64 = 700.0;

/// 分けた WASM の入口。読み込みの表は入口ごとに要るので、1つにまとめる。
#[cfg_attr(feature = "split", lazy)]
pub(super) async fn load(state: BotControl, part: Part) -> AnyView {
    match part {
        Part::Watch(owner) => {
            owner.with(|| watch(state));
            ().into_any()
        }
        Part::Panel => view! { <Panel state=state /> }.into_any(),
        Part::Band => view! { <BandBody state=state /> }.into_any(),
    }
}

fn watch(state: BotControl) {
    let connection = state.shared.connection;
    let offline = memo(move |_| matches!(connection.get(), Connection::Offline(_)));
    effect(move |before: Option<bool>| {
        let offline = offline.get();
        state.control.update(|c| c.offline = offline);
        // 最初と、つながり直したとき。
        if before.is_none() || (before == Some(true) && !offline) {
            state.refresh();
        }
        offline
    });
    // 欄を開いたら聞き直し、閉じたら確かめの文と読み終えた知らせを片付ける。
    effect(move |before: Option<bool>| {
        let open = state.open.get();
        match (before, open) {
            (_, true) => state.refresh(),
            (Some(true), false) => state.control.update(Control::decline),
            _ => {}
        }
        open
    });
    let shown = memo(move |_| {
        state.control.with(|c| {
            let title = match (&c.status, c.confirmed()) {
                (Some(status), true) => format!("bot の一時停止（{}）", status.headline()),
                _ => "bot の一時停止".to_owned(),
            };
            (title, c.band().is_some())
        })
    });
    effect(move |_| {
        let (title, band) = shown.get();
        state.title.set(title);
        state.band.set(band);
    });
    browser::watch_wake(move |_| state.refresh());
}

impl BotControl {
    /// すぐ聞く。
    fn refresh(self) {
        spawn_local(async move { self.read().await });
    }

    /// 聞いて、次に聞く予定を入れる。
    async fn read(self) {
        // 画面を捨てたあとは、何もしない。
        let Some(mark) = self.control.try_with_untracked(Control::mark) else {
            return;
        };
        let result = client::fetch_bot_control().await;
        let now = browser::now_ms();
        self.control.try_update(|c| c.read(mark, result, now));
        let Some(turn) = self.turn.try_update(|n| {
            *n = n.wrapping_add(1);
            *n
        }) else {
            return;
        };
        spawn_local(async move {
            let saver = self
                .shared
                .mode
                .try_with_untracked(|mode| mode.mode.is_saver());
            let wait = self
                .control
                .try_with_untracked(|c| c.wait_ms(saver.unwrap_or(true), now));
            let Some(wait) = wait else { return };
            client::sleep(wait).await;
            // 隠れている間は止める。戻ったときに `watch_wake` が聞き直す。
            if self.turn.try_get_untracked() == Some(turn) && browser::is_visible() {
                self.refresh();
            }
        });
    }

    /// 確かめの文で、送るボタンを押した。
    fn press(self, note: String) {
        let new_id = || client::new_key().0;
        let Some(Some(mut command)) = self.control.try_update(|c| c.start(&note, new_id)) else {
            return;
        };
        self.pressed_at.set(browser::now_ms());
        spawn_local(async move {
            let mut resent = false;
            loop {
                let answer = client::send_bot_control(&command).await;
                let fenced = match &answer {
                    Ok(_) => false,
                    Err(error) => {
                        let failed = self.control.try_update(|c| c.failed(&command, error));
                        failed == Some(true)
                    }
                };
                // 応答の状態は使わない。同じ要求の送り直しには、最初の結果が返るため。
                self.read().await;
                if !fenced {
                    break;
                }
                let again = self
                    .control
                    .try_update(|c| c.again(&command, resent, new_id));
                match again.flatten() {
                    Some(next) => command = next,
                    None => break,
                }
                resent = true;
            }
            self.control.try_update(Control::finish);
            // 待つ間に欄を閉じていても、行われなかったことに気づけるように開く。
            if self.control.try_with_untracked(Control::needs_a_look) == Some(true) {
                self.open.try_set(true);
            }
        });
    }

    /// 送るボタンを押した直後か。二度押しの2回目が、描き直したあとの別のボタンに当たっても、何もしないために見る。
    fn just_pressed(self) -> bool {
        browser::now_ms() - self.pressed_at.get_untracked() < TWICE_MS
    }

    /// 欄を閉じて、開いたボタンへ焦点を戻す。
    fn close(self) {
        self.open.set(false);
        let band = self.from_band.get_untracked();
        if !(band && focus("[data-ui=\"bot-control-band-open\"]")) {
            focus("[data-ui=\"bot-control-button\"]");
        }
    }
}

/// `selector` の要素へ焦点を移す。なければ偽。
fn focus(selector: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(selector).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|e| e.focus().is_ok())
}

/// 欄や帯の中で押したキーか、焦点がどこにもないときに押したキーか。
fn is_ours(event: &web_sys::KeyboardEvent) -> bool {
    let element: Option<web_sys::Element> = event.target().and_then(|t| t.dyn_into().ok());
    element.is_none_or(|e| {
        matches!(&*e.tag_name().to_ascii_lowercase(), "body" | "html")
            || matches!(
                e.closest(".bot-control-host, .bot-control-band"),
                Ok(Some(_))
            )
    })
}

/// 画面のどこかに焦点があるか（焦点のあった要素が消えると、`body` に戻る）。
fn has_focus() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .is_some_and(|e| !e.tag_name().eq_ignore_ascii_case("body"))
}

/// 今の状態と、止める・再開する・取り消すの欄。
#[component]
fn Panel(state: BotControl) -> impl IntoView {
    let control = state.control;
    let heading = NodeRef::<html::H2>::new();
    // 段が変わるたびに、描き直しで消えた焦点を見出しへ移す。確かめの文を出したときは、その見出しへ。
    // Esc で閉じる。中の描き直しで焦点が消えたあとも閉じられるように window で受け、ほかの部品で押した分は除く。
    let esc = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Escape" && !ev.is_composing() && is_ours(&ev) {
            ev.prevent_default();
            state.close();
        }
    });
    on_cleanup(move || esc.remove());
    let stage = memo(move |_| {
        control.with(|c| match c.step {
            Step::Idle => 0_u8,
            Step::Asking(..) => 1,
            Step::Sending(..) => 2,
        })
    });
    let headline = memo(move |_| {
        control.with(|c| match (&c.status, &c.lost) {
            (Some(status), _) if c.confirmed() => status.headline(),
            (Some(status), _) => format!(
                "bot の状態は未確認です。最後に確かめたのは {} で、そのときは「{}」でした。",
                local_time(status.checked_at),
                status.headline()
            ),
            (None, Some(why)) => format!("bot の状態を読めません：{why}"),
            (None, None) => "読み込み中…".to_owned(),
        })
    });
    let message = memo(move |_| control.with(|c| c.message.clone()));
    let asking = memo(move |_| {
        control.with(|c| match &c.step {
            Step::Asking(op, seen) | Step::Sending(op, seen) => {
                seen.confirm(*op).map(|text| (*op, text))
            }
            Step::Idle => None,
        })
    });
    // 段が変わったときと、確かめの文が描き直されて焦点が消えたときに、焦点を見出しへ移す。
    effect(move |before: Option<u8>| {
        let now = stage.get();
        asking.track();
        let heading = heading.get();
        if before != Some(now) || (now == 1 && !has_focus()) {
            let title = "[data-ui=\"bot-control-confirm-title\"]";
            if !(now == 1 && focus(title))
                && let Some(heading) = heading
            {
                focus_when_shown(heading.into());
            }
        }
        now
    });
    let press = memo(move |_| control.with(|c| c.can_press()));
    let refused =
        memo(move |_| control.with(|c| c.status.as_ref().and_then(|s| s.read_only.clone())));
    // 確かめの文を出している間は、文に集中できるように中身を畳む。
    let details = memo(move |_| {
        control.with(|c| match &c.step {
            Step::Idle => c.status.clone().map(quiet),
            _ => None,
        })
    });
    view! {
        // 欄の外を押したら閉じる。押したところの下にあるものは動かさない。
        <div
            class="bot-control-backdrop"
            on:click=click_fn(move |_| {
                if !state.just_pressed() {
                    state.close();
                }
            })
        ></div>
        <section
            id="bot-control-panel"
            class="bot-control-panel"
            role="dialog"
            aria-label="bot の一時停止"
            data-ui="bot-control-panel"
        >
            <h2 class="bot-control-title" tabindex="-1" node_ref=heading>"bot の一時停止"</h2>
            <p class="bot-control-headline" role="status" data-ui="bot-control-headline">
                {move || headline.get()}
            </p>
            {move || message.get().map(|message| {
                let (class, role, text) = match message {
                    Message::Info(text) => ("notice", "status", text),
                    Message::Warn(text) => ("notice notice-amber", "alert", text),
                    Message::Error(text) => ("notice notice-error", "alert", text),
                };
                view! { <p class=class role=role data-ui="bot-control-message">{text}</p> }
            })}
            {move || refused.get().map(|why| view! {
                <p class="notice notice-amber" data-ui="bot-control-read-only">{why}</p>
            })}
            {move || asking.get().map(|(op, confirm)| view! {
                <Confirm state=state op=op confirm=confirm />
            })}
            {move || details.get().map(details_view)}
            <Show when=move || asking.with(Option::is_none)>
                <div class="actions">
                    {move || press.get().map(|op| {
                        let (name, class) = match op {
                            BotOperation::Resume => ("再開する…", "primary"),
                            BotOperation::CancelPause => ("停止を取り消す…", ""),
                            _ => ("bot を止める…", ""),
                        };
                        view! {
                            <button
                                type="button"
                                class=class
                                on:click=click_fn(move |_| {
                                    if !state.just_pressed() {
                                        control.update(Control::ask);
                                    }
                                })
                                data-ui="bot-control-ask"
                            >
                                {name}
                            </button>
                        }
                    })}
                    <button type="button" on:click=click_fn(move |_| {
                        if !state.just_pressed() {
                            state.close();
                        }
                    })>
                        "閉じる"
                    </button>
                </div>
            </Show>
        </section>
    }
}

/// 時刻と版だけが変わった読み直しで、中身を描き直さない（開いた一覧と焦点が消えないように）。
fn quiet(mut status: BotControlStatus) -> BotControlStatus {
    if let Some(still) = Timestamp::from_unix_secs(0) {
        status.checked_at = still;
    }
    status.revision = 0;
    status
}

/// 送る前の確かめの文。
#[component]
fn Confirm(state: BotControl, op: BotOperation, confirm: BotConfirm) -> impl IntoView {
    let note = RwSignal::new(String::new());
    let control = state.control;
    let sending = memo(move |_| control.with(|c| matches!(c.step, Step::Sending(..))));
    let parts = confirm
        .parts
        .into_iter()
        .map(|part| {
            let lines = part.lines.into_iter().map(|line| view! { <li>{line}</li> });
            view! {
                {part.title.map(|title| view! { <h4 class="bot-control-part">{title}</h4> })}
                <ul class="bot-control-lines">{lines.collect_view()}</ul>
            }
        })
        .collect_view();
    view! {
        <div class="bot-control-confirm" role="group" aria-labelledby="bot-control-confirm-title">
            <h3
                id="bot-control-confirm-title"
                tabindex="-1"
                data-ui="bot-control-confirm-title"
            >
                {confirm.title}
            </h3>
            {parts}
            {(op == BotOperation::Pause).then(|| view! {
                <label class="bot-control-note">
                    <span>"メモ（書かなくてもよい）"</span>
                    <input
                        type="text"
                        maxlength="200"
                        prop:value=move || note.get()
                        on:input=change_fn(move |ev| note.set(event_target_value(&ev)))
                        data-ui="bot-control-note"
                    />
                </label>
            })}
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || control.with(|c| c.can_press().is_none())
                    on:click=click_fn(move |_| state.press(note.get_untracked()))
                    data-ui="bot-control-send"
                >
                    {confirm.button}
                </button>
                <button
                    type="button"
                    disabled=move || sending.get()
                    on:click=click_fn(move |_| control.update(Control::decline))
                    data-ui="bot-control-decline"
                >
                    "やめる"
                </button>
                {move || sending.get().then(|| view! {
                    <span class="weak" role="status">"送っています…"</span>
                })}
            </div>
        </div>
    }
}

/// だれがいつ止めたか、妨げているもの、残っている保護、外した PR。
fn details_view(status: BotControlStatus) -> impl IntoView {
    let pausing = status.phase == BotPhase::Pausing;
    let stopped = status.phase != BotPhase::Running;
    let who = status.stopped_by().map(|who| match status.since {
        Some(at) => format!("{} に、{who} から止めました。", local_time(at)),
        None => format!("{who} から止めました。"),
    });
    let note = status.note.clone().filter(|_| stopped);
    let blocking: Vec<_> = status.blocking().cloned().collect();
    let remaining: Vec<_> = status.remaining().cloned().collect();
    let checking = pausing && blocking.is_empty();
    let handoffs = status.open_handoffs();
    let handoffs = (stopped && !handoffs.is_empty()).then(|| {
        let names: Vec<String> = handoffs.iter().map(|s| s.label()).collect();
        format!(
            "{} を外に引き渡しています。解放するまで再開できません（解放は API から）。",
            names.join("、")
        )
    });
    let mut texts = status.condition_texts();
    texts.extend(handoffs);
    texts.extend(status.unknown_boots_text());
    if status.overlong {
        texts.insert(0, "24時間を超えて止まっています。".into());
    }
    let prs = |title: &'static str, rows: Vec<(String, u32, String)>| {
        (!rows.is_empty()).then(|| {
            let rows = rows.into_iter().map(|(repo, pr, detail)| {
                view! {
                    <li>
                        <a href=format!("https://github.com/{repo}/pull/{pr}") target="_blank" rel="noopener noreferrer">
                            {format!("{repo}#{pr}")}
                        </a>
                        <span class="weak">{detail}</span>
                    </li>
                }
            });
            view! {
                <h3 class="bot-control-part">{title}</h3>
                <ul class="bot-control-items">{rows.collect_view()}</ul>
            }
        })
    };
    let withdrawn = status.withdrawn.iter();
    let withdrawn = withdrawn.map(|w| (w.repo.clone(), w.pr, w.detail.clone()));
    let late = status.late_auto_merge.iter();
    let late = late.map(|l| (l.repo.clone(), l.pr, l.detail.clone()));
    view! {
        <div class="bot-control-details" data-ui="bot-control-details">
            {who.map(|who| view! { <p class="weak">{who}</p> })}
            {note.map(|note| view! { <p class="bot-control-memo">{format!("メモ：{note}")}</p> })}
            {checking.then(|| view! { <p class="weak">"動いているものが残っていないか、確かめています…"</p> })}
            {pausing.then(|| view! {
                <p class="weak">"停止済みになるのを待ってから再開すると、新しい保護が残りません。"</p>
            })}
            {items_view("停止済みになるのを妨げているもの", blocking, false)}
            {items_view("残っている保護", remaining, true)}
            {prs("停止中に外した PR", withdrawn.collect())}
            {prs("遅れて自動マージが入り得る PR", late.collect())}
            {texts.into_iter().map(|text| view! { <p class="bot-control-text">{text}</p> }).collect_view()}
        </div>
    }
}

fn items_view(
    title: &'static str,
    items: Vec<BotUnresolvedView>,
    with_remedy: bool,
) -> Option<impl IntoView> {
    if items.is_empty() {
        return None;
    }
    let count = items.len();
    let row = move |item: BotUnresolvedView| {
        let name = format!("{}（{}）", item.title(), item.scope.label());
        let remedy = item.remedy().filter(|_| with_remedy);
        view! {
            <li>
                <span>{name}</span>
                <span class="weak">{item.detail}</span>
                {remedy.map(|text| view! { <span class="weak">{text}</span> })}
            </li>
        }
    };
    let mut items = items.into_iter();
    let first = items.by_ref().take(SHOWN_ITEMS).map(row).collect_view();
    let rest: Vec<_> = items.map(row).collect();
    let rest = (!rest.is_empty()).then(|| {
        view! {
            <details>
                <summary>{format!("残りの {} 件も見る", rest.len())}</summary>
                <ul class="bot-control-items">{rest}</ul>
            </details>
        }
    });
    Some(view! {
        <h3 class="bot-control-part">{format!("{title}（{count} 件）")}</h3>
        <ul class="bot-control-items">{first}</ul>
        {rest}
    })
}

/// 帯の中身。
#[component]
fn BandBody(state: BotControl) -> impl IntoView {
    // 読み上げるのは状態の文だけにする。時刻は外に置き、聞き直すたびに読み上げない。
    let words = memo(move |_| match state.control.with(Control::band) {
        Some(Band::Now {
            text,
            since,
            overlong,
        }) => {
            let long = if overlong { "、24時間超え" } else { "" };
            let more = since.map(|at| format!("（{} から{long}）", local_time(at)));
            (text, more.unwrap_or_default())
        }
        Some(Band::Unconfirmed { at, then }) => (
            "bot の状態は未確認です".to_owned(),
            format!("（最後に確かめたのは {} で、「{then}」）", local_time(at)),
        ),
        Some(Band::Unsure(text)) => (text, String::new()),
        None => (String::new(), String::new()),
    });
    view! {
            <div class="notice notice-amber bot-control-band" data-ui="bot-control-band">
                <span class="bot-control-band-icon" aria-hidden="true">{pause_icon()}</span>
                <span>
                    <span role="status">{move || words.with(|w| w.0.clone())}</span>
                    <span>{move || words.with(|w| w.1.clone())}</span>
                </span>
                <button
                    type="button"
                    class="notice-action"
                    aria-label="bot の一時停止の欄を開く"
                    on:click=click_fn(move |_| {
                        state.from_band.set(true);
                        state.open.set(true);
                    })
                    data-ui="bot-control-band-open"
                >
                    "開く"
                </button>
            </div>
    }
}
