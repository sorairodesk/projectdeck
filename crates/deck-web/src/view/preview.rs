//! 作っているアプリ（Track の dev server、#102）。セッションの画面の「アプリを見る」から開く。
//!
//! 始める・止める・出力の最後を見る・枠の中で見る。枠の URL は1回だけ使える切符の入ったもので、開くたびに
//! 取り直す。枠の中は別のオリジン（別のポート）で、Deck の画面を移したり、Deck の API を呼んだりはできない
//! （docs/security.md）。文と押せるものは [`crate::preview`]。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{PreviewState, SessionId, TrackId, TrackPreview, TrackPreviewLog};
use leptos::prelude::*;

use crate::browser;
use crate::client;
use crate::preview::{
    Device, can_start, is_live, poll_ms, setup_text, state_text, unviewable_text,
};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::preview_inspect::PreviewInspect;
use crate::view::screen_photos::{PhotosIndex, ScreenPhotos};
use crate::view::small::{Show, click_fn, effect, memo, spawn_local};

/// 枠の中のページに許すこと。Deck の画面を移す許し（`allow-top-navigation`）は付けない。
const SANDBOX: &str = "allow-scripts allow-same-origin allow-forms allow-popups allow-modals \
                       allow-downloads";
/// 次に取り直す時かを確かめる間隔（始めたり、また見えたりしたら、長い間隔の途中でも取り直す）。
const TICK_MS: i32 = 500;
/// 出力の一番下からこの距離（px）までなら、新しい出力に合わせて下へ送る。
const FOLLOW_PX: i32 = 24;

#[component]
pub fn PreviewView(
    track: TrackId,
    /// 開いている会話。
    session: SessionId,
    /// 今見えているか。見えているあいだだけ、様子を取り直して「見ている印」を付ける。
    #[prop(into)]
    shown: Signal<bool>,
) -> impl IntoView {
    let track = StoredValue::new(track);
    let session = StoredValue::new(session);
    let preview = RwSignal::new(None::<TrackPreview>);
    // 押した操作の失敗。次に押すまで残す。
    let error = RwSignal::new(None::<String>);
    // 様子を取れなかったわけ（取り直せたら消す）。
    let poll_error = RwSignal::new(None::<String>);
    // 始める・止める・開くの途中（同時に1つだけ）。
    let working = RwSignal::new(false);
    // 枠に出している URL。
    let frame = RwSignal::new(None::<String>);
    let loads = RwSignal::new(0_u32);
    let frame_node = NodeRef::<leptos::html::Iframe>::new();
    let device = RwSignal::new(Device::Fit);
    let log = RwSignal::new(None::<TrackPreviewLog>);
    let log_open = RwSignal::new(false);
    let log_node = NodeRef::<leptos::html::Pre>::new();
    // 始める・止めるの途中に、ボタンに出す文。
    let acting = RwSignal::new(None::<&'static str>);
    // 押した操作の数。操作の前に頼んだ取り直しの遅い応答で、結果を上書きしない。
    let acts = StoredValue::new(0_u32);

    let state = memo(move |_| preview.with(|p| p.as_ref().map(|p| p.state)));
    let live = memo(move |_| state.get().is_some_and(is_live));
    let viewable = memo(move |_| preview.with(|p| p.as_ref().is_some_and(|p| p.viewable)));

    let load_log = move || {
        spawn_local(async move {
            let Some(id) = track.try_get_value() else {
                return;
            };
            match client::fetch_preview_log(&id).await {
                Ok(found) => {
                    // 肝心なのは最後の行なので、下を見ているあいだは下へ送る。
                    let node = move || log_node.try_get_untracked().flatten();
                    let follow = log.try_with_untracked(Option::is_none) == Some(true)
                        || node().is_none_or(|n| {
                            n.scroll_height() - n.scroll_top() - n.client_height() <= FOLLOW_PX
                        });
                    log.try_set(Some(found));
                    if follow {
                        request_animation_frame(move || {
                            if let Some(node) = node() {
                                node.set_scroll_top(node.scroll_height());
                            }
                        });
                    }
                }
                Err(failure) => {
                    error.try_set(Some(format!("出力を取得できません：{failure}")));
                }
            }
        });
    };
    // 取れた様子を映す。止まったら枠を片付け、失敗したら出力を開いて見せる。
    let show = move |now: TrackPreview| {
        let failed = now.state == PreviewState::Failed;
        let was = state.try_get_untracked().flatten();
        if !is_live(now.state) {
            frame.try_set(None);
        }
        let changed = was != Some(now.state);
        preview.try_set(Some(now));
        if failed && changed && log_open.try_get_untracked() == Some(false) {
            log.try_set(None);
            log_open.try_set(true);
        }
        if log_open.try_get_untracked() == Some(true) {
            load_log();
        }
    };

    // bot が残した写真は、見えるたびに読み直す。
    let photos = PhotosIndex::new();
    effect(move |_| {
        if shown.get() {
            photos.read(track.get_value());
        }
    });

    // 見えているあいだ、様子を取り直す。動いていれば、見ている印も付ける（だれも見ないと 30 分で止まる）。
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = Arc::clone(&alive);
        move || alive.store(false, Ordering::Relaxed)
    });
    spawn_local(async move {
        // 前に取ってからのミリ秒。
        let mut waited = i32::MAX;
        while alive.load(Ordering::Relaxed) {
            let seen = shown.try_get_untracked() == Some(true) && browser::is_visible();
            // 押した操作の途中の様子は、その応答で映す。
            let due = waited >= poll_ms(state.try_get_untracked().flatten());
            if !due || !seen || working.try_get_untracked() != Some(false) {
                client::sleep(TICK_MS).await;
                // 隠れていたあとは、見えたらすぐ取る。
                waited = if seen {
                    waited.saturating_add(TICK_MS)
                } else {
                    i32::MAX
                };
                continue;
            }
            let before = acts.try_get_value();
            let Some(id) = track.try_get_value() else {
                break;
            };
            let found = match live.try_get_untracked() {
                Some(true) => client::touch_preview(&id).await,
                _ => client::fetch_preview(&id).await,
            };
            if acts.try_get_value() == before {
                match found {
                    Ok(now) => {
                        show(now);
                        poll_error.try_set(None);
                    }
                    Err(failure) => {
                        poll_error
                            .try_set(Some(format!("アプリの様子を取得できません：{failure}")));
                    }
                }
            }
            waited = 0;
        }
    });

    // 動いていれば止め、止まっていれば始める。
    let act = move |_| {
        if working.try_get_untracked() != Some(false) {
            return;
        }
        let start = live.try_get_untracked() != Some(true);
        let Some(id) = track.try_get_value() else {
            return;
        };
        acts.try_update_value(|count| *count += 1);
        acting.try_set(Some(if start {
            "始めています…"
        } else {
            "止めています…"
        }));
        working.try_set(true);
        error.try_set(None);
        spawn_local(async move {
            let done = match start {
                true => client::start_preview(&id).await,
                false => client::stop_preview(&id).await,
            };
            match done {
                Ok(now) => show(now),
                Err(failure) => {
                    let what = if start {
                        "始められません"
                    } else {
                        "止められません"
                    };
                    error.try_set(Some(format!("{what}：{failure}")));
                }
            }
            acting.try_set(None);
            working.try_set(false);
        });
    };
    let open_here = move |_| {
        if working.try_get_untracked() != Some(false) {
            return;
        }
        let Some(id) = track.try_get_value() else {
            return;
        };
        working.try_set(true);
        error.try_set(None);
        spawn_local(async move {
            match client::open_preview(&id).await {
                Ok(opening) => {
                    frame.try_set(Some(opening.url));
                }
                Err(failure) => {
                    error.try_set(Some(format!("開けません：{failure}")));
                }
            }
            working.try_set(false);
        });
    };
    let open_tab = move |_| {
        let Some(id) = track.try_get_value() else {
            return;
        };
        // 押したその場で開かないと、ブラウザが止める。行き先は切符が取れてから入れる。
        let Some(tab) =
            web_sys::window().and_then(|w| w.open_with_url("about:blank").ok().flatten())
        else {
            error.try_set(Some(
                "新しいタブを開けません（ブラウザが止めました）。".into(),
            ));
            return;
        };
        // アプリのページから、Deck の画面を動かせないようにする。
        let _ = tab.set_opener(&wasm_bindgen::JsValue::NULL);
        error.try_set(None);
        spawn_local(async move {
            match client::open_preview(&id).await {
                Ok(opening) => {
                    let _ = tab.location().replace(&opening.url);
                }
                Err(failure) => {
                    let _ = tab.close();
                    error.try_set(Some(format!("開けません：{failure}")));
                }
            }
        });
    };
    let toggle_log = move |_| {
        let open = !log_open.try_get_untracked().unwrap_or(false);
        log_open.try_set(open);
        if open {
            log.try_set(None);
            load_log();
        }
    };

    view! {
        <section class="app-preview" aria-label="作っているアプリ">
            <div class="app-preview-head">
                <p class="app-preview-state" role="status">
                    {move || state.get().map_or("確かめています…", state_text)}
                </p>
                <div class="actions">
                    // 1つのボタンの文を替える（入れ替えると、キーボードと読み上げの位置がなくなる）。
                    <button
                        type="button"
                        class:primary=move || !live.get()
                        disabled=move || !live.get() && !preview.with(|p| p.as_ref().is_some_and(can_start))
                        aria-busy=move || acting.get().is_some().to_string()
                        on:click=click_fn(act)
                    >
                        {move || acting.get().unwrap_or(if live.get() { "止める" } else { "始める" })}
                    </button>
                    <Show when=move || viewable.get()>
                        <button type="button" class:primary=move || frame.with(Option::is_none) disabled=move || working.get() on:click=click_fn(open_here)>
                            {move || if frame.with(Option::is_some) { "開き直す" } else { "ここで開く" }}
                        </button>
                        <button type="button" on:click=click_fn(open_tab)>"新しいタブで開く"</button>
                    </Show>
                    <button type="button" aria-expanded=move || log_open.get().to_string() on:click=click_fn(toggle_log)>
                        "出力"
                    </button>
                </div>
            </div>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || poll_error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || preview.with(|p| p.as_ref().and_then(|p| p.reason.clone())).map(|m| view! {
                <Notice kind=NoticeKind::Warn>{format!("前の回の終わり：{m}")}</Notice>
            })}
            {move || preview.with(|p| p.as_ref().and_then(setup_text)).map(|m| view! { <p class="hint">{m}</p> })}
            {move || preview.with(|p| p.as_ref().and_then(unviewable_text)).map(|m| view! { <p class="hint">{m}</p> })}
            <Show when=move || log_open.get()>
                <pre node_ref=log_node class="app-preview-log" tabindex="0" aria-label="アプリの出力の最後">
                    {move || log.with(|l| match l {
                        None => "取得中…".to_string(),
                        Some(l) if l.text.is_empty() => "まだ出力がありません。".to_string(),
                        Some(l) if l.truncated => format!("…（前は省いています）\n{}", l.text),
                        Some(l) => l.text.clone(),
                    })}
                </pre>
            </Show>
            {move || frame.get().map(|url| view! {
                <div class="app-preview-devices" role="group" aria-label="枠の大きさ">
                    {Device::ALL.map(|one| view! {
                        <button
                            type="button"
                            class="tab"
                            class:on=move || device.get() == one
                            aria-pressed=move || (device.get() == one).to_string()
                            on:click=click_fn(move |_| { device.try_set(one); })
                        >
                            {one.label()}
                        </button>
                    })}
                </div>
                <div class="app-preview-frame" class:fit=move || device.get() == Device::Fit>
                    <iframe
                        node_ref=frame_node
                        on:load=move |_| { loads.try_update(|count| *count += 1); }
                        title="作っているアプリ"
                        src=url
                        sandbox=SANDBOX
                        referrerpolicy="no-referrer"
                        style=move || device.get().style()
                    ></iframe>
                </div>
                <PreviewInspect track session shown frame=frame_node loads url=frame />
                <p class="hint">"同じブラウザで見られるのは、あとから開いた作業のアプリだけです。前に開いた作業のアプリのタブは閉じてください。"</p>
            })}
            <ScreenPhotos index=photos track=track.get_value() />
        </section>
    }
}
