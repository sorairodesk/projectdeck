//! bot の一時停止と再開（#773）の画面：上のバーのボタンと、押すと開く欄、止まっている間に本文の上へ出す帯。
//! いつ押せるか、食い違ったときにどうするかは `crate::bot_control`。
//!
//! 状態は全体の状態（`StateSnapshot`）にも出来事にも入らないので、間をおいてサービスへ聞く。画面が隠れて
//! いる間は聞かない。

use deck_api::{BotConfirm, BotControlStatus, BotOperation, BotPhase, BotUnresolvedView};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::base::Connection;
use crate::bot_control::{Band, Control, Message, Step};
use crate::browser;
use crate::client;
use crate::sync::Shared;
use crate::view::small::{Show, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::local_time;

/// 欄に続けて並べる項目の数。残りは「すべて見る」で開く。
const SHOWN_ITEMS: usize = 5;

/// 画面で1つだけ持つ状態。`Root` で作る。
#[derive(Clone, Copy)]
struct BotControl {
    control: RwSignal<Control>,
    shared: Shared,
    /// 欄を開いているか。
    open: RwSignal<bool>,
    /// 帯のボタンから開いたか（閉じたら帯へ焦点を戻す）。
    from_band: RwSignal<bool>,
    /// 次に聞く予定の番号。すぐ聞いたら進め、前の予定を捨てる。
    turn: RwSignal<u32>,
}

/// 状態を作り、聞き始める。画面ごとの Owner の外（`Root`）で一度だけ呼ぶ。
pub fn install(shared: Shared) {
    let state = BotControl {
        control: RwSignal::new(Control::default()),
        shared,
        open: RwSignal::new(false),
        from_band: RwSignal::new(false),
        turn: RwSignal::new(0),
    };
    provide_context(state);
    let offline = memo(move |_| matches!(shared.connection.get(), Connection::Offline(_)));
    effect(move |before: Option<bool>| {
        let offline = offline.get();
        state.control.update(|c| c.offline = offline);
        // 最初と、つながり直したとき。
        if before.is_none() || (before == Some(true) && !offline) {
            state.refresh();
        }
        offline
    });
    browser::watch_wake(move |_| state.refresh());
}

fn state() -> Option<BotControl> {
    use_context::<BotControl>()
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
        });
    }

    fn show(self, from_band: bool) {
        self.from_band.set(from_band);
        self.open.set(true);
        self.refresh();
    }

    /// 欄を閉じる。`refocus` なら、開いたボタンへ焦点を戻す。
    fn close(self, refocus: bool) {
        self.control.update(Control::decline);
        self.open.set(false);
        if refocus {
            let band = self.from_band.get_untracked();
            if !(band && focus("[data-ui=\"bot-control-band-open\"]")) {
                focus("[data-ui=\"bot-control-button\"]");
            }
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

/// 出来事の元の要素。
fn target_element(event: &web_sys::Event) -> Option<web_sys::Element> {
    event.target().and_then(|t| t.dyn_into().ok())
}

/// `element` が、ボタンか欄か帯の中か。
fn is_inside(element: &web_sys::Element) -> bool {
    matches!(
        element.closest(".bot-control-host, .bot-control-band"),
        Ok(Some(_))
    )
}

/// 上のバーの一時停止のボタンと、押すと開く欄。
#[component]
pub fn BotControlButton() -> impl IntoView {
    let Some(state) = state() else {
        return ().into_any();
    };
    let open = state.open;
    let band = memo(move |_| state.control.with(|c| c.band().is_some()));
    let title = memo(move |_| {
        state.control.with(|c| match (&c.status, c.confirmed()) {
            (Some(status), true) => format!("bot の一時停止（{}）", status.headline()),
            _ => "bot の一時停止".to_owned(),
        })
    });
    // Esc で閉じる。中の描き直しで焦点が消えたあとも閉じられるように window で受け、ほかの部品で押した分は除く。
    let esc = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        let ours = target_element(&ev).is_none_or(|e| {
            matches!(&*e.tag_name().to_ascii_lowercase(), "body" | "html") || is_inside(&e)
        });
        if open.get_untracked() && ev.key() == "Escape" && !ev.is_composing() && ours {
            ev.prevent_default();
            state.close(true);
        }
    });
    // 欄の外を押したら閉じる（隣の月の欄と重ならないように）。
    let outside = window_event_listener(leptos::ev::pointerdown, move |ev| {
        if open.get_untracked() && target_element(&ev).is_some_and(|e| !is_inside(&e)) {
            state.close(false);
        }
    });
    on_cleanup(move || {
        esc.remove();
        outside.remove();
    });
    view! {
        <div class="bot-control-host">
            <button
                type="button"
                class="icon-button bot-control-button"
                class:on=move || band.get()
                title=move || title.get()
                aria-label=move || title.get()
                aria-expanded=move || open.get().to_string()
                aria-controls="bot-control-panel"
                on:click=click_fn(move |_| {
                    if open.get_untracked() { state.close(true) } else { state.show(false) }
                })
                data-ui="bot-control-button"
            >
                {pause_icon()}
            </button>
            <Show when=move || open.get()>
                <Panel state=state />
            </Show>
        </div>
    }
    .into_any()
}

/// 今の状態と、止める・再開する・取り消すの欄。
#[component]
fn Panel(state: BotControl) -> impl IntoView {
    let control = state.control;
    let heading = NodeRef::<html::H2>::new();
    // 段が変わるたびに、描き直しで消えた焦点を見出しへ移す。確かめの文を出したときは、その見出しへ。
    let stage = memo(move |_| {
        control.with(|c| match c.step {
            Step::Idle => 0_u8,
            Step::Asking(..) => 1,
            Step::Sending(..) => 2,
        })
    });
    effect(move |before: Option<u8>| {
        let now = stage.get();
        let heading = heading.get();
        if before != Some(now)
            && !(now == 1 && focus("[data-ui=\"bot-control-confirm-title\"]"))
            && let Some(heading) = heading
        {
            let _ = heading.focus();
        }
        now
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
            Step::Asking(op, seen) => seen.confirm(*op).map(|text| (*op, text)),
            _ => None,
        })
    });
    let sending = move || stage.get() == 2;
    let press = memo(move |_| control.with(|c| c.can_press()));
    let refused =
        memo(move |_| control.with(|c| c.status.as_ref().and_then(|s| s.read_only.clone())));
    // 確かめの文を出している間は、文に集中できるように中身を畳む。
    let details = memo(move |_| {
        control.with(|c| match &c.step {
            Step::Asking(..) => None,
            _ => c.status.clone().map(quiet),
        })
    });
    view! {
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
                    <Show when=sending>
                        <span class="weak" role="status">"送っています…"</span>
                    </Show>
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
                                on:click=click_fn(move |_| control.update(Control::ask))
                                data-ui="bot-control-ask"
                            >
                                {name}
                            </button>
                        }
                    })}
                    <button type="button" on:click=click_fn(move |_| state.close(true))>
                        "閉じる"
                    </button>
                </div>
            </Show>
        </section>
    }
}

/// 時刻と版だけが変わった読み直しで、中身を描き直さない（開いた一覧と焦点が消えないように）。
fn quiet(mut status: BotControlStatus) -> BotControlStatus {
    if let Some(still) = deck_api::Timestamp::from_unix_secs(0) {
        status.checked_at = still;
    }
    status.revision = 0;
    status
}

/// 送る前の確かめの文。
#[component]
fn Confirm(state: BotControl, op: BotOperation, confirm: BotConfirm) -> impl IntoView {
    let note = RwSignal::new(String::new());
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
                    disabled=move || state.control.with(|c| c.can_press().is_none())
                    on:click=click_fn(move |_| state.press(note.get_untracked()))
                    data-ui="bot-control-send"
                >
                    {confirm.button}
                </button>
                <button
                    type="button"
                    on:click=click_fn(move |_| state.control.update(Control::decline))
                    data-ui="bot-control-decline"
                >
                    "やめる"
                </button>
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
                <p class="weak">"停止済みになるのを待ってから再開すると、保護が残りません。"</p>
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

/// 止まっている間と、確かめられない間に、どの画面でも本文の上に出す帯。
#[component]
pub fn BotControlBand() -> impl IntoView {
    let Some(state) = state() else {
        return ().into_any();
    };
    let band = memo(move |_| state.control.with(Control::band));
    // 読み上げるのは状態の文だけにする。時刻は外に置き、聞き直すたびに読み上げない。
    let text = memo(move |_| {
        band.with(|band| match band {
            Some(Band::Now { text, .. } | Band::Unsure(text)) => text.clone(),
            Some(Band::Unconfirmed { .. }) => "bot の状態は未確認です".to_owned(),
            None => String::new(),
        })
    });
    let more = memo(move |_| {
        band.with(|band| match band {
            Some(Band::Now {
                since: Some(at),
                overlong,
                ..
            }) => {
                let long = if *overlong { "、24時間超え" } else { "" };
                format!("（{} から{long}）", local_time(*at))
            }
            Some(Band::Unconfirmed { at, then }) => {
                format!("（最後に確かめたのは {} で、「{then}」）", local_time(*at))
            }
            _ => String::new(),
        })
    });
    let shown = memo(move |_| band.with(Option::is_some));
    view! {
        <Show when=move || shown.get()>
            <div class="notice notice-amber bot-control-band" data-ui="bot-control-band">
                <span class="bot-control-band-icon" aria-hidden="true">{pause_icon()}</span>
                <span>
                    <span role="status">{move || text.get()}</span>
                    <span>{move || more.get()}</span>
                </span>
                <button
                    type="button"
                    class="notice-action"
                    aria-label="bot の一時停止の欄を開く"
                    on:click=click_fn(move |_| state.show(true))
                    data-ui="bot-control-band-open"
                >
                    "開く"
                </button>
            </div>
        </Show>
    }
    .into_any()
}

/// 丸の中の2本の線（一時停止）。Feather の pause-circle と同じ線画。
fn pause_icon() -> impl IntoView {
    view! {
        <svg class="glyph" viewBox="0 0 24 24" aria-hidden="true">
            <circle cx="12" cy="12" r="10" />
            <path d="M10 15V9M14 15V9" />
        </svg>
    }
}
