//! 作業場所で開くターミナル（#170）。セッションの画面の「ターミナル」（[`LazyTerminalPanel`]）と、上のメニューの
//! スイッチと一覧（[`TerminalMenu`]）。
//!
//! 端末そのもの（表示・鍵の列・貼り付けの確かめ）は、開いたときにだけ読む JS（`terminal/`）が持つ。ここは
//! 開く・選ぶ・閉じると、様子の文を持つ。文は [`crate::terminal`]。

use std::sync::Arc;

use deck_api::{SessionId, TerminalOwner, TerminalSettings, TerminalSummary};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

use crate::client;
use crate::route;
use crate::terminal::{self, Link};
use crate::view::load::{Loaded, load};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Show, change_fn, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

#[wasm_bindgen(module = "/src/terminal/loader.js")]
extern "C" {
    type Mounted;

    #[wasm_bindgen(js_name = mountTerminal, catch)]
    async fn mount_terminal(
        host: &web_sys::HtmlElement,
        id: &str,
        label: &str,
        max_bytes: Option<u32>,
        notify: &JsValue,
        notice: &JsValue,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method)]
    fn connect(this: &Mounted);

    #[wasm_bindgen(method)]
    fn focus(this: &Mounted);

    #[wasm_bindgen(method)]
    fn dispose(this: &Mounted);
}

thread_local! {
    /// 一覧を取り直す合図。広い画面では、セッションの画面と上のメニューが一緒に出るので、1つを共有する。
    static AGAIN: ArcRwSignal<u32> = ArcRwSignal::new(0);
}

thread_local! {
    /// メニューの一覧で選んだセッション。その画面を開いたままでも、ターミナルに切り替えるため（行き先が同じ
    /// だと、ページは動かない）。
    static WANTED: ArcRwSignal<Option<SessionId>> = ArcRwSignal::new(None);
}

/// メニューから `session` のターミナルを求められたか。1度答えたら忘れる。
pub fn wanted(session: &SessionId) -> bool {
    WANTED.with(|wanted| {
        let mine = wanted.with(|wanted| wanted.as_ref() == Some(session));
        if mine {
            wanted.set(None);
        }
        mine
    })
}

/// 焦点がどこにもなければ、`place` に置く。
fn keep_focus(place: NodeRef<leptos::html::Section>) {
    let lost = document()
        .active_element()
        .is_none_or(|active| active.tag_name() == "BODY");
    if let Some(node) = place.try_get_untracked().flatten().filter(|_| lost) {
        let quiet = web_sys::FocusOptions::new();
        quiet.set_prevent_scroll(true);
        let _ = node.focus_with_options(&quiet);
    }
}

/// 一覧を取り直す。
fn look_again() {
    AGAIN.with(|again| again.try_update(|n| *n += 1));
}

/// 一覧と、押した操作の途中・失敗。
#[derive(Clone, Copy)]
struct Terminals {
    list: Loaded<deck_api::TerminalList>,
    working: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    /// 欄の全体。押したものが消えたときに、焦点を置く。
    place: NodeRef<leptos::html::Section>,
}

impl Terminals {
    /// `shown` が真になるたびに取り直す。
    fn new(shown: Signal<bool>) -> Self {
        let shown = memo(move |_| shown.get());
        effect(move |_| {
            if shown.get() {
                look_again();
            }
        });
        let list = load(move || {
            AGAIN.with(|again| again.track());
            client::fetch_terminals()
        });
        let working = RwSignal::new(false);
        let place = NodeRef::new();
        // 「使う」や「閉じる」は、押すと消えることがある。焦点がページの先頭に戻らないように、欄に置く。消える
        // のは、終わったあとに取り直した一覧が届いたとき。
        let acted = StoredValue::new(false);
        effect(move |_| {
            if working.get() {
                acted.set_value(true);
            }
        });
        effect(move |_| {
            list.data.track();
            if acted.get_value() && !working.get_untracked() {
                acted.set_value(false);
                request_animation_frame(move || keep_focus(place));
            }
        });
        Self {
            list,
            working,
            error: RwSignal::new(None),
            place,
        }
    }

    /// 操作を1つ走らせ、終わったら一覧を取り直す。同時には1つだけ。
    fn run<T>(
        self,
        what: &'static str,
        work: impl Future<Output = Result<T, crate::base::ClientError>> + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        if self.working.try_get_untracked() != Some(false) {
            return;
        }
        self.working.try_set(true);
        self.error.try_set(None);
        spawn_local(async move {
            match work.await {
                Ok(value) => done(value),
                Err(failure) => {
                    self.error.try_set(Some(format!("{what}：{failure}")));
                }
            }
            self.working.try_set(false);
            look_again();
        });
    }

    fn settings(self) -> Option<TerminalSettings> {
        self.list
            .data
            .with(|list| list.as_ref().and_then(|list| list.settings))
    }

    fn switch(self, settings: TerminalSettings) {
        self.run(
            "切り替えられません",
            client::set_terminal_settings(settings),
            |_| (),
        );
    }

    fn close(self, id: String) {
        self.run(
            "閉じられません",
            async move { client::close_terminal(&id).await },
            |()| (),
        );
    }

    fn errors(self) -> impl IntoView {
        move || {
            self.error
                .get()
                .or_else(|| {
                    let failure = self.list.error.get()?;
                    Some(format!("ターミナルの様子を取得できません：{failure}"))
                })
                .map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })
        }
    }
}

/// 「使う」と「エージェントにも使わせる」のスイッチ。
#[component]
fn Switches(terminals: Terminals) -> impl IntoView {
    let change = move |change: fn(&mut TerminalSettings, bool), ev: web_sys::Event| {
        let on = event_target_checked(&ev);
        // 印は、変えられてから動かす。変えられなかったときに、実際と違う印を残さない。
        event_target::<web_sys::HtmlInputElement>(&ev).set_checked(!on);
        if let Some(mut settings) = terminals.settings() {
            change(&mut settings, on);
            terminals.switch(settings);
        }
    };
    let settings = memo(move |_| terminals.settings());
    let enabled = move || settings.get().is_some_and(|s| s.enabled);
    view! {
        <Show when=move || settings.get().is_some()>
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=enabled
                    disabled=move || terminals.working.get()
                    on:change=change_fn(move |ev| change(|s, on| s.enabled = on, ev))
                />
                "作業場所のターミナルを使う"
            </label>
            <p class="hint">
                "作業のフォルダで、サービスの PC のシェルを開きます。打ったコマンドは、Claude の許可の確認を通りません。切ると、開いているターミナルは全部閉じます。"
            </p>
            <Show when=move || settings.get().is_some_and(|s| !s.enabled && s.agents)>
                <p class="hint">
                    "入れると、Deck のトークンを持つエージェントも使えるようになります。上のメニューの「その他」にある「ターミナル」で、エージェントの分だけ切れます。"
                </p>
            </Show>
            <Show when=enabled>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || settings.get().is_some_and(|s| s.agents)
                        disabled=move || terminals.working.get()
                        on:change=change_fn(move |ev| change(|s, on| s.agents = on, ev))
                    />
                    "エージェントにも使わせる"
                </label>
                <p class="hint">
                    "Deck のトークンを持つエージェントが、確認なしで開けます。開いたときは携帯に知らせます。画面から開いたターミナルは、エージェントには見えません。"
                </p>
            </Show>
        </Show>
    }
}

/// 端末1つの行の文。
fn row_text(terminal: &TerminalSummary) -> String {
    let connected = match terminal.connected {
        true => "・つながっている",
        false => "",
    };
    format!(
        "{} {}{connected}",
        local_time(terminal.opened_at),
        terminal::owner_text(terminal.owner)
    )
}

/// セッションの画面で、つないでいる端末。
type Current = RwSignal<Option<TerminalSummary>>;

/// 行の初めに出すもの。
type Lead = Arc<dyn Fn(TerminalSummary, String, Current) -> AnyView + Send + Sync>;

/// 開いている端末の一覧。行は `lead`（行き先か、つなぐボタン）と「閉じる」。
#[component]
fn Rows(
    terminals: Terminals,
    #[prop(into)] rows: Signal<Vec<TerminalSummary>>,
    label: &'static str,
    lead: Lead,
    current: Current,
) -> impl IntoView {
    view! {
        <ul class="terminal-list" aria-label=label>
            <For
                each=move || rows.get()
                key=|terminal| (terminal.id.clone(), terminal.connected)
                children=move |terminal| {
                    let id = terminal.id.clone();
                    let text = row_text(&terminal);
                    let close_label = format!("閉じる：{text}");
                    view! {
                        <li>
                            {lead(terminal, text, current)}
                            <button
                                type="button"
                                aria-label=close_label
                                disabled=move || terminals.working.get()
                                on:click=click_fn(move |_| terminals.close(id.clone()))
                            >
                                "閉じる"
                            </button>
                        </li>
                    }
                }
            />
        </ul>
    }
}

/// 上のメニューの欄。スイッチと、どの作業のものも含めた一覧。
#[component]
pub fn TerminalMenu(
    /// 行き先を選んだとき。
    on_pick: Callback<()>,
) -> impl IntoView {
    let terminals = Terminals::new(Signal::derive(|| true));
    let open = memo(move |_| {
        terminals
            .list
            .data
            .with(|list| list.as_ref().map_or(Vec::new(), |l| l.terminals.clone()))
    });
    let reason = move || {
        terminals.list.data.with(|list| {
            let list = list.as_ref()?;
            list.settings
                .is_none()
                .then(|| terminal::refusal(list))
                .flatten()
        })
    };
    view! {
        <section class="terminal-menu" aria-label="ターミナルの設定と一覧" data-ui="terminal-menu" tabindex="-1" node_ref=terminals.place>
            <h2>"ターミナル"</h2>
            <Switches terminals=terminals />
            {move || reason().map(|m| view! { <p class="hint">{m}</p> })}
            {terminals.errors()}
            <Show when=move || open.with(|open| !open.is_empty())>
                <Rows
                    terminals=terminals
                    rows=open
                    label="開いているターミナル"
                    lead=Arc::new(move |terminal, text, _| {
                        let session = terminal.session;
                        view! {
                            <a
                                href=route::session_terminal_href(&session)
                                on:click=click_fn(move |event| {
                                    // 新しいタブなどで開くときは、今の画面を動かさない。
                                    if event.ctrl_key() || event.meta_key() || event.shift_key() || event.alt_key() {
                                        return;
                                    }
                                    WANTED.with(|wanted| wanted.set(Some(session.clone())));
                                    on_pick.run(());
                                })
                            >
                                {text}
                            </a>
                        }
                        .into_any()
                    })
                    current=RwSignal::new(None)
                />
                <button
                    type="button"
                    disabled=move || terminals.working.get()
                    on:click=click_fn(move |_| terminals.run("閉じられません", client::close_all_terminals(), |()| ()))
                >
                    "全部閉じる"
                </button>
            </Show>
        </section>
    }
}

/// セッションの画面の行。つないでいない端末にだけ「つなぐ」を出す。
fn connect_row(terminal: TerminalSummary, text: String, current: Current) -> AnyView {
    let label = StoredValue::new(format!("つなぐ：{text}"));
    let terminal = StoredValue::new(terminal);
    let ours = move || {
        terminal
            .with_value(|t| current.with(|open| open.as_ref().is_some_and(|open| open.id == t.id)))
    };
    view! {
        <span>{text}</span>
        <Show when=move || !ours()>
            <button
                type="button"
                aria-label=label.get_value()
                on:click=click_fn(move |_| { current.try_set(Some(terminal.get_value())); })
            >
                "つなぐ"
            </button>
        </Show>
    }
    .into_any()
}

/// 「ターミナル」の中身を、WASM を分けるビルドでは別の WASM から読んで出す（#520）。
#[component]
pub fn LazyTerminalPanel(
    session: SessionId,
    shown: Signal<bool>,
    saver: Signal<bool>,
) -> impl IntoView {
    view! {
        <Suspense fallback=|| view! { <p class="weak">"読み込み中…"</p> }>
            {Suspend::new(terminal_panel(session, shown, saver))}
        </Suspense>
    }
}

#[cfg_attr(feature = "split", lazy)]
async fn terminal_panel(session: SessionId, shown: Signal<bool>, saver: Signal<bool>) -> AnyView {
    view! { <TerminalPanel session=session shown=shown saver=saver /> }.into_any()
}

/// セッションの画面の「ターミナル」。
#[component]
fn TerminalPanel(
    session: SessionId,
    /// 今見えているか。
    shown: Signal<bool>,
    /// 通信量を抑えるか。
    saver: Signal<bool>,
) -> impl IntoView {
    let session = StoredValue::new(session);
    let terminals = Terminals::new(shown);
    // ここでつないでいる端末。
    let current: Current = RwSignal::new(None);
    let open_id = memo(move |_| current.with(|c| c.as_ref().map(|c| c.id.clone())));
    let here = memo(move |_| {
        terminals.list.data.with(|list| {
            let list = list.as_ref()?;
            Some(session.with_value(|session| {
                terminal::of_session(list, session)
                    .cloned()
                    .collect::<Vec<_>>()
            }))
        })
    });
    let can_open = memo(move |_| {
        terminals
            .list
            .data
            .with(|list| list.as_ref().is_some_and(terminal::can_open))
    });
    let refusal = memo(move |_| {
        terminals
            .list
            .data
            .with(|list| list.as_ref().and_then(terminal::refusal))
    });
    let off = memo(move |_| terminals.settings().is_some_and(|s| !s.enabled));
    let open = move |_| {
        let Some(session) = session.try_get_value() else {
            return;
        };
        terminals.run(
            "開けません",
            client::open_terminal(session),
            move |opened| {
                current.try_set(Some(opened));
            },
        );
    };
    view! {
        <section class="terminal-panel" aria-label="ターミナル" tabindex="-1" node_ref=terminals.place>
            {terminals.errors()}
            <Show when=move || off.get()>
                <Switches terminals=terminals />
            </Show>
            {move || refusal.get().map(|m| view! { <p class="hint">{m}</p> })}
            <Show when=move || can_open.get()>
                <div class="actions">
                    <button
                        type="button"
                        class:primary=move || open_id.get().is_none()
                        disabled=move || terminals.working.get()
                        on:click=click_fn(open)
                    >
                        "新しく開く"
                    </button>
                </div>
            </Show>
            <Show when=move || here.with(|here| here.as_ref().is_some_and(|here| !here.is_empty()))>
                <Rows
                    terminals=terminals
                    rows=Signal::derive(move || here.get().unwrap_or_default())
                    label="この作業で開いているターミナル"
                    lead=Arc::new(connect_row)
                    current=current
                />
            </Show>
            {move || {
                // 同じ端末なら作り直さない（一覧を取り直しても、つないだまま）。
                follow(open_id);
                current.get_untracked().map(|terminal| view! {
                    <TerminalScreen terminal=terminal saver=saver />
                })
            }}
        </section>
    }
}

/// 端末1つ。部品を読み、つなぐ。
#[component]
fn TerminalScreen(terminal: TerminalSummary, saver: Signal<bool>) -> impl IntoView {
    let link = RwSignal::new(Link::Loading);
    let notice = RwSignal::new(None::<String>);
    let host = NodeRef::<leptos::html::Div>::new();
    let mounted = StoredValue::new_local(None::<Mounted>);
    let started = StoredValue::new(false);
    let id = StoredValue::new(terminal.id.clone());
    let shared_with_agents = terminal.owner == TerminalOwner::Token;

    effect(move |_| {
        let Some(node) = host.get() else { return };
        if started.get_value() {
            return;
        }
        started.set_value(true);
        let on_state = Closure::<dyn FnMut(String, String, Option<i32>)>::new(
            move |kind: String, reason: String, code: Option<i32>| {
                let now = Link::read(&kind, &reason, code);
                if matches!(now, Link::Live | Link::Closed(_)) {
                    notice.try_set(None);
                    look_again();
                }
                link.try_set(now);
            },
        );
        let on_notice =
            Closure::<dyn FnMut(String, u32)>::new(move |reason: String, seconds: u32| {
                notice.try_set(Some(terminal::notice_text(&reason, seconds)));
            });
        // JS が持っている間は要るので、JS に渡しきる（画面を離れたあとに呼ばれても、何も起きない）。
        let [state, soon] = [on_state.into_js_value(), on_notice.into_js_value()];
        let max = saver
            .get_untracked()
            .then_some(terminal::SAVER_REPLAY_BYTES);
        let id = id.get_value();
        spawn_local(async move {
            match mount_terminal(&node, &id, "ターミナル", max, &state, &soon).await {
                Ok(made) => {
                    let made: Mounted = made.unchecked_into();
                    // 読んでいる間に画面を離れていたら、すぐ捨てる。
                    match mounted.try_update_value(|slot| slot.is_none()) {
                        Some(true) => mounted.set_value(Some(made)),
                        _ => made.dispose(),
                    }
                }
                Err(error) => {
                    web_sys::console::error_1(&error);
                    link.try_set(Link::Failed(
                        "表示の部品を読み込めません。画面を再読み込みしてください".into(),
                    ));
                }
            }
        });
    });
    on_cleanup(move || {
        mounted.try_update_value(|slot| {
            if let Some(made) = slot.take() {
                made.dispose();
            }
        });
    });
    let with_mounted = move |act: fn(&Mounted)| {
        mounted.try_with_value(|made| {
            if let Some(made) = made {
                act(made);
            }
        });
    };
    let reconnect = move |_| {
        with_mounted(|made| {
            made.connect();
            made.focus();
        });
    };
    view! {
        <div class="terminal-head">
            <p class="terminal-state" role="status">{move || link.with(Link::text)}</p>
            <Show when=move || link.with(Link::can_reconnect)>
                <button type="button" on:click=click_fn(reconnect)>"つなぎ直す"</button>
            </Show>
        </div>
        {move || notice.get().map(|m| view! { <Notice kind=NoticeKind::Warn>{m}</Notice> })}
        {shared_with_agents.then(|| view! {
            <Notice kind=NoticeKind::Warn>"エージェントが開いたターミナルです。ここに打った内容は、エージェントも読めます。"</Notice>
        })}
        <div node_ref=host class="terminal-host" class:closed=move || link.with(|l| !l.is_open())></div>
        <p class="hint">"キーボードでターミナルから出るには、Esc のあとに Tab を押します。"</p>
    }
}
