//! 作っているアプリの枠の中で要素を選び、そのソースを見る（#102）。[`crate::view::preview`] の枠の下に出す。
//!
//! 枠のページには、入口が小さなスクリプトを入れてある（crates/deck-service の `preview_proxy/inspect.js`）。
//! 「要素を選ぶ」のあいだだけ押したことを受け取り、1つ選んだら終わる。知らせの読み方と文は
//! [`crate::preview_inspect`]。

use deck_api::{PreviewSource, ResolvePreviewSourceRequest, SessionId, TrackId};
use leptos::ev;
use leptos::html::{Div, Iframe, Pre};
use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};

use crate::client;
use crate::composer::{InsertAt, InsertShape};
use crate::highlight;
use crate::preview_inspect::{self as inspect, FromApp, Picked, Place, Row};
use crate::view::composer::ComposerSlot;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{click_fn, effect, spawn_local};

/// 「選ぶ」と言ってから、返事がなければ「選べない」と出すまで。
const REPLY_MS: i32 = 3000;

#[component]
pub fn PreviewInspect(
    track: StoredValue<TrackId>,
    /// 開いている会話。
    session: StoredValue<SessionId>,
    frame: NodeRef<Iframe>,
    /// 今見えているか。隠れたら、選ぶのをやめる。
    #[prop(into)]
    shown: Signal<bool>,
    /// 枠の中で、ページを読み込み終えた回数。
    #[prop(into)]
    loads: Signal<u32>,
    /// 枠に出している URL。
    #[prop(into)]
    url: Signal<Option<String>>,
) -> impl IntoView {
    let picking = RwSignal::new(false);
    // 「選ぶ」を頼んだ回と、返事の来た回。
    let asked = StoredValue::new(0_u32);
    let answered = StoredValue::new(0_u32);
    let error = RwSignal::new(None::<String>);
    let picked = RwSignal::new(None::<Picked>);
    // `None` は確かめている途中。
    let rows = RwSignal::new(None::<Vec<Row>>);
    // この会話と別の worktree のアプリか。確かめられていなければ `None`。
    let elsewhere = RwSignal::new(None::<bool>);
    let place = RwSignal::new(None::<Place>);
    let source = RwSignal::new(None::<PreviewSource>);
    // 突き合わせているか、ソースを読んでいる。場所と、どの worktree のものかが決まるまでは引用を入れない。
    let finding = RwSignal::new(false);
    let inserted = RwSignal::new(false);
    // 選び直したあとに届いた、前の答えを捨てる。
    let turn = StoredValue::new(0_u32);
    let card = NodeRef::<Div>::new();

    let origin = move || {
        url.try_get_untracked()
            .flatten()
            .and_then(|url| inspect::origin_of(&url).map(str::to_owned))
    };
    let say = move |word: &str| {
        let window = frame
            .try_get_untracked()
            .flatten()
            .and_then(|frame| frame.content_window());
        if let (Some(window), Some(origin)) = (window, origin()) {
            let _ = window.post_message(&JsValue::from_str(word), &origin);
        }
    };
    let stop = move || {
        picking.try_set(false);
        say(inspect::STOP);
    };
    let start = move || {
        error.try_set(None);
        picking.try_set(true);
        let round = asked.try_update_value(|n| {
            *n += 1;
            *n
        });
        say(inspect::START);
        spawn_local(async move {
            client::sleep(REPLY_MS).await;
            if asked.try_get_value() == round
                && answered.try_get_value() != round
                && picking.try_get_untracked() == Some(true)
            {
                error.try_set(Some(
                    "このページでは要素を選べません（ページの決まりで止まっているか、まだ読み込んでいます）。"
                        .into(),
                ));
            }
        });
    };

    let open = move |to: Place| {
        let now = turn.try_get_value();
        place.try_set(Some(to.clone()));
        finding.try_set(true);
        source.try_set(None);
        inserted.try_set(false);
        error.try_set(None);
        spawn_local(async move {
            let Some(id) = track.try_get_value() else {
                return;
            };
            let found = client::fetch_preview_source(&id, &to.path, to.line).await;
            // 別の場所を開いたか、選び直した。
            if turn.try_get_value() != now
                || place.try_with_untracked(|place| place.as_ref() == Some(&to)) != Some(true)
            {
                return;
            }
            finding.try_set(false);
            match found {
                Ok(found) => {
                    note_place(elsewhere, session, &found.sessions);
                    source.try_set(Some(found));
                    reveal(card);
                }
                Err(failure) => {
                    error.try_set(Some(format!("ソースを取得できません：{failure}")));
                }
            }
        });
    };
    let show = move |chosen: Picked| {
        let now = turn.try_update_value(|n| {
            *n += 1;
            *n
        });
        let files = inspect::files(&chosen);
        picked.try_set(Some(chosen.clone()));
        rows.try_set(None);
        finding.try_set(true);
        place.try_set(None);
        source.try_set(None);
        elsewhere.try_set(None);
        inserted.try_set(false);
        error.try_set(None);
        reveal(card);
        spawn_local(async move {
            let Some(track) = track.try_get_value() else {
                return;
            };
            let found =
                client::resolve_preview_source(&ResolvePreviewSourceRequest { track, files }).await;
            if turn.try_get_value() != now {
                return;
            }
            finding.try_set(false);
            match found {
                Ok(found) => {
                    note_place(elsewhere, session, &found.sessions);
                    let list = inspect::rows(&chosen, &found);
                    let first = inspect::first(&list);
                    rows.try_set(Some(list));
                    reveal(card);
                    if let Some(first) = first {
                        open(first);
                    }
                }
                Err(failure) => {
                    rows.try_set(Some(Vec::new()));
                    error.try_set(Some(format!("ソースを探せません：{failure}")));
                }
            }
        });
    };

    // 枠のページからの知らせ。枠から来たもので、オリジンが開いた URL のものだけを受ける。
    let heard = window_event_listener(ev::message, move |event: web_sys::MessageEvent| {
        let from_frame = frame
            .try_get_untracked()
            .flatten()
            .and_then(|frame| frame.content_window())
            .zip(event.source())
            .is_some_and(|(window, source)| JsValue::from(window) == JsValue::from(source));
        if !from_frame || origin().as_deref() != Some(event.origin().as_str()) {
            return;
        }
        let Some(message) = event
            .data()
            .as_string()
            .and_then(|text| inspect::read(&text))
        else {
            return;
        };
        let on = picking.try_get_untracked() == Some(true);
        match message {
            // 選んでいる途中で読み込み直した（入口のページをはさむときも）。
            FromApp::Ready if on => start(),
            FromApp::Ready => {}
            FromApp::Picking { on: true } => {
                answered.try_set_value(asked.try_get_value().unwrap_or_default());
                if on {
                    error.try_set(None);
                } else {
                    // 速く押し直したときなど。枠だけが選ぶ状態に残ると、次に押したことが飲み込まれる。
                    say(inspect::STOP);
                }
            }
            FromApp::Picking { on: false } => {
                picking.try_set(false);
            }
            // 頼んでいないときに来たものは受けない。
            FromApp::Picked(chosen) if on => {
                picking.try_set(false);
                show(chosen);
            }
            FromApp::Picked(_) => {}
        }
    });
    let keys = window_event_listener(ev::keydown, move |event| {
        if event.key() == "Escape"
            && !event.is_composing()
            && picking.try_get_untracked() == Some(true)
        {
            event.prevent_default();
            stop();
        }
    });
    on_cleanup(move || {
        heard.remove();
        keys.remove();
    });
    // 開き直したら、前の選んだものを片付ける。
    effect(move |before: Option<Option<String>>| {
        let now = url.get();
        if before.is_some_and(|before| before != now) {
            turn.try_update_value(|n| *n += 1);
            picking.try_set(false);
            picked.try_set(None);
            error.try_set(None);
        }
        now
    });

    // 選んでいる途中で読み込み終えたら、もう一度頼む。スクリプトの入らないページへ移っていれば、返事が
    // 来ないので断りが出る。
    effect(move |before: Option<()>| {
        loads.get();
        if before.is_some() && picking.get_untracked() {
            start();
        }
    });
    effect(move |_| {
        if !shown.get() && picking.get_untracked() {
            stop();
        }
    });

    let slot = use_context::<ComposerSlot>();
    let can_insert = move || slot.is_some_and(|slot| slot.attached() && !slot.blocked());
    let insert = move |_| {
        let quote = picked.with_untracked(|picked| {
            let picked = picked.as_ref()?;
            let mut place = place.get_untracked();
            // 行がファイルの長さを超えていたら、引用にも入れない。
            source.with_untracked(|source| {
                if let (Some(place), Some(source)) = (&mut place, source) {
                    place.line = source.line;
                }
            });
            Some(inspect::quote(
                picked,
                place.as_ref(),
                elsewhere.get_untracked(),
            ))
        });
        if let (Some(slot), Some(quote)) = (slot, quote) {
            inserted.set(slot.insert(&quote, InsertAt::End, InsertShape::Block));
        }
    };

    view! {
        <div class="app-pick-start">
            <button
                type="button"
                class:primary=move || picking.get()
                on:click=click_fn(move |_| if picking.get_untracked() { stop() } else { start() })
            >
                {move || if picking.get() { "選ぶのをやめる" } else { "要素を選ぶ" }}
            </button>
            <span class="hint" role="status">
                {move || {
                    if picking.get() {
                        "アプリの中の、調べたい所を1回押してください。"
                    } else if picked.with(Option::is_some) {
                        "選びました。結果はこの下です。"
                    } else {
                        ""
                    }
                }}
            </span>
        </div>
        {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
        <div node_ref=card>
            {move || picked.get().map(|chosen| {
                let Picked { element, .. } = chosen;
                view! {
                    <section class="app-pick" aria-label="選んだ要素">
                        <p class="app-pick-what">
                            <code>{element.tag}</code>
                            {(!element.text.is_empty()).then(|| format!("「{}」", element.text))}
                        </p>
                        {move || (elsewhere.get() == Some(true)).then(|| view! {
                            <p class="hint">"この会話とは別の作業フォルダで動いているアプリです。"</p>
                        })}
                        {move || match rows.get() {
                            None => view! { <p class="weak">"ソースを探しています…"</p> }.into_any(),
                            Some(list) if list.is_empty() => error.with(Option::is_none).then(|| view! {
                                <p class="hint">"ソースの場所は分かりませんでした。アプリを開発用に動かしていると分かることがあります。"</p>
                            }).into_any(),
                            Some(list) => view! {
                                <ul class="app-pick-rows">
                                    {list.into_iter().map(|row| row_view(row, place, open)).collect_view()}
                                </ul>
                            }.into_any(),
                        }}
                        {move || source.get().map(source_view)}
                        <div class="actions">
                            <button type="button" disabled=move || finding.get() || !can_insert() on:click=click_fn(insert)>
                                "入力欄に入れる"
                            </button>
                            <span class="hint" role="status">
                                {move || inserted.get().then_some("下の入力欄に入れました。続けて頼みたいことを書けます。")}
                            </span>
                        </div>
                    </section>
                }
            })}
        </div>
    }
}

/// 結果を見える所へ送る（枠が画面の高さほどあるので、下に隠れる）。画面の下には会話の入力欄が貼り付いて
/// いるので、その上までにする。
fn reveal(card: NodeRef<Div>) {
    request_animation_frame(move || {
        if let Some(card) = card.try_get_untracked().flatten() {
            let foot = document().query_selector(".session-foot").ok().flatten();
            let height = window().inner_height().ok().and_then(|h| h.as_f64());
            if let (Some(foot), Some(height)) = (foot, height) {
                let covered = (height - foot.get_bounding_client_rect().top()).max(0.0);
                let style = web_sys::HtmlElement::style(&card);
                let _ = style.set_property("scroll-margin-bottom", &format!("{covered}px"));
            }
            let nearest = web_sys::ScrollIntoViewOptions::new();
            nearest.set_block(web_sys::ScrollLogicalPosition::Nearest);
            card.scroll_into_view_with_scroll_into_view_options(&nearest);
        }
    });
}

fn note_place(
    elsewhere: RwSignal<Option<bool>>,
    here: StoredValue<SessionId>,
    sessions: &[SessionId],
) {
    if let Some(is) = here.try_with_value(|here| inspect::elsewhere(sessions, here)) {
        elsewhere.try_set(Some(is));
    }
}

/// 候補の1行。開ける場所は押せる。
fn row_view(
    row: Row,
    place: RwSignal<Option<Place>>,
    open: impl Fn(Place) + Copy + 'static,
) -> impl IntoView {
    let places = row.places.into_iter().map(|to| {
        let label = to.label();
        let to = StoredValue::new(to);
        let on = move || to.with_value(|to| place.with(|place| place.as_ref() == Some(to)));
        view! {
            <button
                type="button"
                class="tab"
                class:on=on
                aria-pressed=move || on().to_string()
                on:click=click_fn(move |_| open(to.get_value()))
            >
                {label}
            </button>
        }
    });
    view! {
        <li>
            {row.name.map(|name| view! { <span class="app-pick-name">{name}</span> })}
            {places.collect_view()}
            {row.note.map(|note| view! { <span class="weak">{note}</span> })}
        </li>
    }
}

/// ソースの行の前後。
fn source_view(source: PreviewSource) -> impl IntoView {
    let lang = highlight::lang_for_path(&source.path).map(str::to_owned);
    let label = format!("{} の一部", source.path);
    let lines = source
        .lines
        .into_iter()
        .zip(source.start..)
        .map(|(text, number)| {
            let code = highlight::highlight(lang.as_deref(), &text)
                .into_iter()
                .map(|(tok, text)| view! { <span class=tok.class()>{text}</span> })
                .collect_view();
            view! {
                <span class="app-pick-line" class:here=source.line == Some(number)>
                    <span class="app-pick-number" aria-hidden="true">{number}</span>
                    <code>{code}"\n"</code>
                </span>
            }
        });
    let node = NodeRef::<Pre>::new();
    // 指す行を真ん中に出す。
    request_animation_frame(move || {
        let node = node.try_get_untracked().flatten();
        let here = node.as_ref().and_then(|node| {
            let here = node.query_selector(".here").ok().flatten()?;
            here.dyn_into::<web_sys::HtmlElement>().ok()
        });
        if let (Some(node), Some(here)) = (node, here) {
            node.set_scroll_top(here.offset_top() - node.client_height() / 2);
        }
    });
    view! {
        <pre node_ref=node class="app-pick-source" tabindex="0" aria-label=label>{lines.collect_view()}</pre>
    }
}
