//! おやすみモード（#412）の画面：上のバーの月のボタンと、その欄（ON・OFF と終わる時刻）、ON の間に
//! 本文の上に出す帯。欄の中には、最後に終わった夜のまとめ（朝のまとめ）も開ける。時刻の計算と、まとめの
//! 並べ方は `crate::overnight`。
//!
//! 状態は全体の状態（`StateSnapshot`）に入らないので、開いたときと [`REFETCH_MS`] ごとにサービスへ
//! 聞く。終わる時刻を過ぎたら、聞き直す前でも1分ごとの「今」で帯を消す。

use deck_api::{OvernightMode, OvernightSpan, Timestamp};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast as _;

use crate::client;
use crate::overnight::{self, DEFAULT_CLOCK, SummaryRow, SummarySection, SummaryView};
use crate::view::load::load;
use crate::view::minute;
use crate::view::small::{Memo, Show, change_fn, click_fn, effect, follow, memo};
use crate::view::time::{self, local_time, utc_offset_secs};

/// サービスに聞き直す間隔。ほかの端末で切り替えたときにも追いつく。
const REFETCH_MS: i32 = 5 * 60_000;

/// 端末では終わった夜のまとめを、サービスがまだ持っていなかったときに、聞き直すまでの間。端末の時計が少し
/// 進んでいると起きる。
const CATCH_UP_MS: i32 = 30_000;

/// おやすみモードの状態。`Root` で一度だけ作る。
#[derive(Clone, Copy)]
struct Overnight {
    /// サービスから聞いた状態。まだ聞けていなければ `None`。
    mode: RwSignal<Option<OvernightMode>>,
    /// 切り替えを送っている間。
    sending: RwSignal<bool>,
    /// 切り替えに失敗した理由。
    error: RwSignal<Option<String>>,
}

impl Overnight {
    /// 1分ごとの「今」で見た、ON の間の終わる時刻。
    fn until(self, now: Timestamp) -> Option<Timestamp> {
        self.mode
            .with(|m| m.as_ref().and_then(|m| overnight::active_until(m, now)))
    }

    /// 1分ごとの「今」で見た、最後に終わった夜。
    fn last_night(self, now: Timestamp) -> Option<OvernightSpan> {
        self.mode
            .with(|m| m.as_ref().and_then(|m| overnight::last_night(m, now)))
    }

    /// ON にする・時刻を変える（`until`）、OFF にする（`None`）。
    fn set(self, until: Option<Timestamp>) {
        self.sending.set(true);
        self.error.set(None);
        spawn_local(async move {
            match client::set_overnight(until).await {
                Ok(mode) => {
                    self.mode.try_set(Some(mode));
                }
                Err(e) => {
                    self.error.try_set(Some(e.to_string()));
                }
            }
            self.sending.try_set(false);
        });
    }
}

/// 状態を作り、聞き始める。画面ごとの Owner の外（`Root`）で一度だけ呼ぶ。
pub fn install() {
    let state = Overnight {
        mode: RwSignal::new(None),
        sending: RwSignal::new(false),
        error: RwSignal::new(None),
    };
    provide_context(state);
    spawn_local(async move {
        loop {
            // 聞けなかったら前の状態のまま（オフラインの知らせは別に出る）。
            if let Ok(mode) = client::fetch_overnight().await
                && state.mode.try_set(Some(mode)).is_some()
            {
                break;
            }
            client::sleep(REFETCH_MS).await;
            if state.mode.try_get_untracked().is_none() {
                break;
            }
        }
    });
}

fn state() -> Option<Overnight> {
    use_context::<Overnight>()
}

/// 1分ごとに進む今（サービスの時計への寄せはしない。終わる時刻は端末で決めた時刻のため）。
fn minute_now() -> Signal<Timestamp> {
    minute::current(RwSignal::new(0))
}

/// 月のボタンか欄の中で押したキーか、焦点がどこにもないときに押したキーか。ほかの部品（パレットや書きかけの
/// 欄）で押した Esc は、その部品のもの。その部品が閉じて焦点が動いたあとに届くので、今の焦点ではなく、
/// 押した要素で見る。
fn is_ours(event: &web_sys::KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        .is_none_or(|element| {
            matches!(
                element.tag_name().to_ascii_lowercase().as_str(),
                "body" | "html"
            ) || matches!(element.closest(".overnight-host"), Ok(Some(_)))
        })
}

/// 上のバーの月のボタンと、押すと開く欄。
#[component]
pub fn OvernightButton() -> impl IntoView {
    let Some(state) = state() else {
        return ().into_any();
    };
    let now = minute_now();
    let open = RwSignal::new(false);
    let on = move || state.until(now.get()).is_some();
    let title = move || match state.until(now.get()) {
        Some(until) => format!(
            "おやすみモード中（{} まで）",
            overnight::until_label(until, now.get(), utc_offset_secs())
        ),
        None => "おやすみモード".to_owned(),
    };
    // 閉じたら月のボタンへ焦点を戻す（欄の中の焦点が消えて、文書の頭に戻らないように）。
    let button = NodeRef::<html::Button>::new();
    let close = Callback::new(move |()| {
        open.set(false);
        if let Some(button) = button.get_untracked() {
            let _ = button.focus();
        }
    });
    // Esc で閉じる。欄の中の描き直しで焦点が消えたあとも閉じられるように、window で受ける。
    let esc = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if open.get_untracked() && ev.key() == "Escape" && !ev.is_composing() && is_ours(&ev) {
            ev.prevent_default();
            close.run(());
        }
    });
    on_cleanup(move || esc.remove());
    view! {
        <div class="overnight-host">
            <button
                node_ref=button
                type="button"
                class="icon-button overnight-button"
                class:on=on
                title=title
                aria-label=title
                aria-expanded=move || open.get().to_string()
                aria-controls="overnight-panel"
                on:click=click_fn(move |_| open.update(|o| *o = !*o))
                data-ui="overnight-button"
            >
                {moon_icon()}
            </button>
            <Show when=move || open.get()>
                <OvernightPanel state=state now=now open=open close=close />
            </Show>
        </div>
    }
    .into_any()
}

/// ON・OFF と終わる時刻の欄。
#[component]
fn OvernightPanel(
    state: Overnight,
    now: Signal<Timestamp>,
    open: RwSignal<bool>,
    /// 欄を閉じて、月のボタンへ焦点を戻す。
    close: Callback<()>,
) -> impl IntoView {
    let offset = utc_offset_secs();
    // 時刻の入力の値。ON なら今の終わる時刻、OFF なら既定。
    let clock = RwSignal::new(state.until(now.get_untracked()).map_or_else(
        || DEFAULT_CLOCK.to_owned(),
        |u| overnight::clock_value(u, offset),
    ));
    let picked = move || overnight::until_from_clock(&clock.get(), now.get(), offset);
    let send = move || {
        // 押した時の「今」で決め直す（欄を開いたまま時間が経っても、24時間を越えないように）。
        let at = time::now();
        match overnight::until_from_clock(&clock.get_untracked(), at, offset) {
            Some(until) if overnight::accepts(until, at) => state.set(Some(until)),
            _ => state
                .error
                .set(Some("終わる時刻を選んでください。".to_owned())),
        }
    };
    let on = move || state.until(now.get()).is_some();
    view! {
        <section
            id="overnight-panel"
            class="overnight-panel"
            role="dialog"
            aria-label="おやすみモード"
            data-ui="overnight-panel"
        >
            <h2 class="overnight-title">"おやすみモード"</h2>
            <p class="weak overnight-about">
                "寝ている間、やり直せる判断は Deck が推す案で決めて進め、やり直せない判断は朝まで待たせます。"
            </p>
            {move || {
                state.until(now.get()).map(|until| {
                    view! {
                        <p class="overnight-state" role="status">
                            {format!("{} まで ON です。", overnight::until_label(until, now.get(), offset))}
                        </p>
                    }
                })
            }}
            <label class="overnight-clock">
                <span>"終わる時刻"</span>
                <input
                    type="time"
                    prop:value=move || clock.get()
                    on:input=change_fn(move |ev| clock.set(event_target_value(&ev)))
                    data-ui="overnight-clock"
                />
            </label>
            <p class="weak overnight-when">
                {move || match picked() {
                    Some(until) => format!(
                        "{} に終わります（今から24時間まで）。",
                        overnight::until_label(until, now.get(), offset)
                    ),
                    None => "時刻を選んでください。".to_owned(),
                }}
            </p>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || state.sending.get() || picked().is_none()
                    on:click=click_fn(move |_| send())
                    data-ui="overnight-on"
                >
                    {move || if on() { "時刻を変える" } else { "ON にする" }}
                </button>
                <Show when=on>
                    <button
                        type="button"
                        disabled=move || state.sending.get()
                        on:click=click_fn(move |_| state.set(None))
                        data-ui="overnight-off"
                    >
                        "いま終える"
                    </button>
                </Show>
                <button type="button" on:click=click_fn(move |_| close.run(()))>
                    "閉じる"
                </button>
            </div>
            {move || {
                state.error.get().map(|e| {
                    view! { <p class="notice notice-error" role="alert">{format!("切り替えられません：{e}")}</p> }
                })
            }}
            <MorningSummary state=state now=now open=open />
        </section>
    }
}

/// 朝のまとめの入口と中身。開いたときだけ取り、おやすみモードの状態を聞き直すたびに取り直す（朝に答えた
/// 判断が、待っている判断に残り続けないように）。
#[component]
fn MorningSummary(
    state: Overnight,
    now: Signal<Timestamp>,
    /// 月のボタンの欄。判断待ちへ飛んだら閉じる（欄が行き先の画面を隠さないように）。
    open: RwSignal<bool>,
) -> impl IntoView {
    let shown = RwSignal::new(false);
    let night = memo(move |_| state.last_night(now.get()));
    // 状態をまだ聞けていない間は、夜がなかったとは言わない。
    let known = move || state.mode.with(Option::is_some);
    view! {
        <Show when=known>
            <div class="overnight-morning">
                <Show
                    when=move || night.get().is_some()
                    fallback=|| view! {
                        <p class="weak overnight-when">
                            "朝のまとめは、おやすみモードの夜が一度終わると、ここに出ます。"
                        </p>
                    }
                >
                    <button
                        type="button"
                        class="overnight-morning-toggle"
                        aria-expanded=move || shown.get().to_string()
                        aria-controls="overnight-summary"
                        on:click=click_fn(move |_| shown.update(|s| *s = !*s))
                        data-ui="overnight-summary-toggle"
                    >
                        "朝のまとめ"
                    </button>
                    <Show when=move || shown.get()>
                        <SummaryBody state=state night=night now=now open=open />
                    </Show>
                </Show>
            </div>
        </Show>
    }
}

#[component]
fn SummaryBody(
    state: Overnight,
    night: Memo<Option<OvernightSpan>>,
    now: Signal<Timestamp>,
    open: RwSignal<bool>,
) -> impl IntoView {
    let loaded = load(move || {
        state.mode.track();
        follow(night);
        client::fetch_overnight_summary()
    });
    // 取れたまとめが画面の思う夜と違えば、状態から聞き直す（聞き直すと、まとめも取り直す）。待つのは1本だけ。
    let waiting = StoredValue::new(false);
    effect(move |_| {
        let behind = loaded.data.with(|d| {
            d.as_ref()
                .is_some_and(|d| d.as_ref().map(|d| d.night) != night.get_untracked())
        });
        if !behind || waiting.get_value() {
            return;
        }
        waiting.set_value(true);
        spawn_local(async move {
            client::sleep(CATCH_UP_MS).await;
            // 待つ間にまとめを畳んだら（値がもうなければ）、聞き直さない。
            if waiting.try_set_value(false).is_none()
                && let Ok(mode) = client::fetch_overnight().await
            {
                state.mode.try_set(Some(mode));
            }
        });
    });
    // 中身が変わったときだけ描き直す（取り直しのたびに、中の焦点が消えないように）。
    let view = memo(move |_| {
        loaded.data.with(|d| {
            d.as_ref()
                .map(|d| overnight::summary_view(d.as_ref(), now.get()))
        })
    });
    view! {
        <div id="overnight-summary" class="overnight-summary" data-ui="overnight-summary">
            {move || loaded.error.get().map(|e| view! {
                <p class="notice notice-error" role="alert">{format!("朝のまとめを取得できません：{e}")}</p>
            })}
            {move || match view.get() {
                None => loaded.error.with(Option::is_none).then(|| view! {
                    <p class="weak overnight-when" role="status">"読み込み中…"</p>
                }).into_any(),
                // 入口は終わった夜があるときだけ出すので、ここに来るのはサービスがまだ夜を終えていない間。
                Some(SummaryView::NoNight) => view! {
                    <p class="weak overnight-when">"まとめを用意しています。少し待つと出ます。"</p>
                }.into_any(),
                Some(SummaryView::Night { night, sections }) => view! {
                    <p class="weak overnight-when">
                        {format!("{} から {} まで", local_time(night.since), local_time(night.until))}
                    </p>
                    {sections.into_iter().map(|s| section_view(s, open)).collect_view()}
                }.into_any(),
            }}
        </div>
    }
}

fn section_view(section: SummarySection, open: RwSignal<bool>) -> impl IntoView {
    let SummarySection {
        key,
        title,
        empty,
        rows,
    } = section;
    let count = rows.len();
    let body = if rows.is_empty() {
        view! { <p class="weak overnight-when">{empty}</p> }.into_any()
    } else {
        let rows = rows.into_iter().map(|r| row_view(r, open)).collect_view();
        view! { <ul class="overnight-rows">{rows}</ul> }.into_any()
    };
    view! {
        <section class="overnight-section" data-ui="overnight-section" data-ui-key=key>
            <h3 class="overnight-section-title">
                {title}
                {(count > 0).then(|| format!("（{count} 件）"))}
            </h3>
            {body}
        </section>
    }
}

fn row_view(row: SummaryRow, open: RwSignal<bool>) -> impl IntoView {
    let SummaryRow {
        kind,
        at,
        ask,
        href,
        notes,
    } = row;
    let time = local_time(at);
    let meta = if kind.is_empty() {
        time
    } else {
        format!("{kind}・{time}")
    };
    let ask = match href {
        Some(href) => view! {
            <a class="overnight-ask" href=href on:click=click_fn(move |_| open.set(false))>{ask}</a>
        }
        .into_any(),
        None => view! { <span class="overnight-ask">{ask}</span> }.into_any(),
    };
    let notes = notes
        .into_iter()
        .map(|(name, text)| {
            view! {
                <p class="overnight-note">
                    <span class="overnight-note-name">{name}</span>
                    <span>{text}</span>
                </p>
            }
        })
        .collect_view();
    view! {
        <li class="overnight-row">
            {ask}
            <span class="weak overnight-meta">{meta}</span>
            {notes}
        </li>
    }
}

/// ON の間、どの画面でも本文の上に出す帯。
#[component]
pub fn OvernightBand() -> impl IntoView {
    let Some(state) = state() else {
        return ().into_any();
    };
    let now = minute_now();
    view! {
        {move || {
            state.until(now.get()).map(|until| {
                let label = overnight::until_label(until, now.get(), utc_offset_secs());
                view! {
                    <div class="notice overnight-band" role="status" data-ui="overnight-band">
                        <span class="overnight-band-icon" aria-hidden="true">{moon_icon()}</span>
                        <span>
                            {format!(
                                "おやすみモード中（{label} まで）。やり直せる判断は Deck が推す案で進め、やり直せない判断は朝まで待たせます。"
                            )}
                        </span>
                        <button
                            type="button"
                            class="notice-action"
                            disabled=move || state.sending.get()
                            on:click=click_fn(move |_| state.set(None))
                            data-ui="overnight-band-off"
                        >
                            "いま終える"
                        </button>
                    </div>
                }
            })
        }}
    }
    .into_any()
}

/// 月の記号。
fn moon_icon() -> impl IntoView {
    view! {
        <svg class="glyph" viewBox="0 0 24 24" aria-hidden="true">
            <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
        </svg>
    }
}
