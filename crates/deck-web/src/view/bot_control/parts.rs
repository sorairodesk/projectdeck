//! bot の一時停止の、分けた WASM に置く分：状態を聞く所と、欄と帯の中身。いつ押せるか、食い違ったときに
//! どうするかは `crate::bot_control`。
//!
//! 状態は全体の状態（`StateSnapshot`）にも出来事にも入らないので、間をおいてサービスへ聞く。画面が隠れて
//! いる間は聞かない。

use deck_api::{BotConfirm, BotControlCommand, BotOperation};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use super::{BotControl, Part, pause_icon};
use crate::base::Connection;
use crate::bot_control::{self, Ask, Band, Control, Message, Row, Section, Step};
use crate::browser;
use crate::client;
use crate::view::lazy_part::split_fn;
use crate::view::palette::focus_when_shown;
use crate::view::small::{Show, change_fn, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

/// 欄に続けて並べる項目の数。残りは畳む。
const SHOWN_ITEMS: usize = 5;

/// 二度押しとみなす間（ミリ秒）。
const TWICE_MS: f64 = 700.0;

split_fn! {
    /// 分けた WASM の入口。読み込みの表は入口ごとに要るので、1つにまとめる。
    pub(super) fn load(state: BotControl, part: Part) -> AnyView {
        // 起動のときに読めなかったら、欄を開いたときに始める。
        if !state.watching.get_untracked() {
            state.watching.set(true);
            state.root.with_value(|root| root.with(|| watch(state)));
        }
        match part {
            Part::Watch => ().into_any(),
            Part::Panel => view! { <Panel state=state /> }.into_any(),
            Part::Band => view! { <BandBody state=state /> }.into_any(),
        }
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
        if !self.just_pressed() {
            self.send(self.control.try_update(|c| c.start(&note, new_id)));
        }
    }

    /// 項目の下のボタンを押した。見るだけのものは、確かめの文を出さずに送る。
    fn act(self, ask: Ask) {
        if self.just_pressed() {
            return;
        }
        match ask {
            Ask::Look(target) => self.send(self.control.try_update(|c| c.look(target, new_id))),
            ask => {
                self.pressed_at.set(browser::now_ms());
                self.control.update(|c| c.ask_for(ask));
            }
        }
    }

    fn send(self, command: Option<Option<BotControlCommand>>) {
        let Some(Some(mut command)) = command else {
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
                if answer.is_ok() {
                    self.control.try_update(Control::landed);
                }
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

    /// 確かめの文を出すボタンか、送るボタンを押した直後か。二度押しの2回目が、描き直したあとの別のボタンに当たっても、
    /// 何もしないために見る。
    fn just_pressed(self) -> bool {
        // 端末の時計が戻ったら、直後とみなさない。
        (0.0..TWICE_MS).contains(&(browser::now_ms() - self.pressed_at.get_untracked()))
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
    // 開いた「残りの N 件も見る」の題。描き直しても開いたままにする。
    let unfolded = RwSignal::new(Vec::<String>::new());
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
    let asking = memo(move |_| control.with(Control::asking));
    // 段が変わったときと、確かめの文が描き直されて焦点が消えたときに、焦点を見出しへ移す。
    effect(move |before: Option<u8>| {
        let now = stage.get();
        follow(asking);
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
    // 確かめの文を出している間は、文に集中できるように中身を畳む。中身が変わったときだけ描き直す（読み直すたびに、
    // 開いた一覧と焦点が消えないように）。
    let details = memo(move |_| {
        control.with(|c| match (&c.step, &c.status) {
            // 見ている間は、一覧を出したままにする。
            (Step::Idle | Step::Sending(Ask::Look(_), _), Some(status)) => {
                bot_control::sections(status, local_time)
            }
            _ => Vec::new(),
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
            {move || asking.get().map(|(ask, confirm)| view! {
                <Confirm state=state ask=ask confirm=confirm />
            })}
            <div class="bot-control-details" data-ui="bot-control-details">
                {move || {
                    let sections = details.get().into_iter();
                    sections.map(|s| section_view(state, s, unfolded)).collect::<Vec<_>>()
                }}
            </div>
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
                                        state.pressed_at.set(browser::now_ms());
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

/// 送る前の確かめの文。
#[component]
fn Confirm(state: BotControl, ask: Ask, confirm: BotConfirm) -> impl IntoView {
    let note = RwSignal::new(String::new());
    let control = state.control;
    let sending = memo(move |_| control.with(|c| matches!(c.step, Step::Sending(..))));
    let evidence = ask.needs_evidence();
    let label = match &ask {
        Ask::Op(BotOperation::Pause) => Some("メモ（書かなくてもよい）"),
        _ if evidence => Some("何を確かめたか（記録に残ります）"),
        _ => None,
    };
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
            {label.map(|label| view! {
                <label class="bot-control-note">
                    <span>{label}</span>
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
                    disabled=move || {
                        !control.with(Control::can_send)
                            || (evidence && note.with(|n| n.trim().is_empty()))
                    }
                    on:click=click_fn(move |_| state.press(note.get_untracked()))
                    data-ui="bot-control-send"
                >
                    {confirm.button}
                </button>
                <button
                    type="button"
                    disabled=move || sending.get()
                    on:click=click_fn(move |_| {
                        if !state.just_pressed() {
                            control.update(Control::decline);
                        }
                    })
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

fn new_id() -> String {
    client::new_key().0
}

/// 欄の中身の1まとまり。
fn section_view(state: BotControl, section: Section, unfolded: RwSignal<Vec<String>>) -> AnyView {
    let Section { title, rows } = section;
    let Some(title) = title else {
        let lines = rows.into_iter().map(|row| view! { <p>{row.text}</p> });
        return lines.collect_view().into_any();
    };
    let more = rows.len().saturating_sub(SHOWN_ITEMS);
    let mut rows: Vec<AnyView> = rows.into_iter().map(|row| row_view(state, row)).collect();
    let rest = rows.split_off(rows.len() - more);
    // 件数は変わるので、題の頭だけで見分ける。
    let name = title.split('（').next().unwrap_or_default().to_owned();
    let open = unfolded.with_untracked(|all| all.contains(&name));
    view! {
        <h3 class="bot-control-part">{title}</h3>
        <ul class="bot-control-items">{rows}</ul>
        {(more > 0).then(|| view! {
            <details open=open>
                <summary on:click=click_fn(move |_| unfolded.update(|all| {
                    match all.iter().position(|n| *n == name) {
                        Some(at) => drop(all.remove(at)),
                        None => all.push(name.clone()),
                    }
                }))>{format!("残りの {more} 件も見る")}</summary>
                <ul class="bot-control-items">{rest}</ul>
            </details>
        })}
    }
    .into_any()
}

fn row_view(state: BotControl, row: Row) -> AnyView {
    let text = match row.href {
        Some(href) => {
            view! { <a href=href target="_blank" rel="noopener noreferrer">{row.text}</a> }
                .into_any()
        }
        None => view! { <span>{row.text}</span> }.into_any(),
    };
    let notes = row.notes.into_iter();
    let notes: Vec<AnyView> = notes
        .map(|note| view! { <span class="weak">{note}</span> }.into_any())
        .collect();
    let sessions: Vec<AnyView> = row
        .sessions
        .into_iter()
        .map(|(name, href)| {
            view! {
                <a href=href on:click=click_fn(move |_| state.open.set(false)) data-ui="bot-control-session">
                    {name}
                </a>
            }
            .into_any()
        })
        .collect();
    let acts = row.acts.into_iter();
    let acts: Vec<AnyView> = acts
        .map(|(name, ask)| {
            view! {
                <button
                    type="button"
                    disabled=move || !state.control.with(Control::can_send)
                    on:click=click_fn(move |_| state.act(ask.clone()))
                    data-ui="bot-control-act"
                >
                    {name}
                </button>
            }
            .into_any()
        })
        .collect();
    let acts = (!acts.is_empty()).then(|| view! { <div class="actions">{acts}</div> });
    view! { <li>{text}{notes}{sessions}{acts}</li> }.into_any()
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
