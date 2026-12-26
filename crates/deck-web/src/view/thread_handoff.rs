//! スレッドの結論を企画の bot に渡すボタン（#42）。押すと、題・スレッドの場所・Claude の最後の返事を
//! bot の入力欄の下書きに足し、bot の画面を開く。送りはしない（直してから、自分で送るボタンを押す）。

use deck_api::{CoordinatorList, ThreadPage};
use leptos::prelude::*;

use crate::base::Connection;
use crate::browser;
use crate::client;
use crate::composer::DraftKey;
use crate::draft_store;
use crate::route;
use crate::sync::Shared;
use crate::threads::{self, Handoff};
use crate::view::load::{Loaded, load};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::root::embedded_frame;
use crate::view::small::{click_fn, effect, memo};

/// 出来事のストリームがつながり直した回数。取り直すきっかけに使う。切れたときには進めない（切れている
/// ときに取りに行くと、失敗の知らせが出るだけになる）。
pub fn reconnects(shared: Shared) -> RwSignal<u32> {
    let count = RwSignal::new(0);
    let online = memo(move |_| shared.connection.with(|c| matches!(c, Connection::Online)));
    effect(move |seen: Option<()>| {
        if online.get() && seen.is_some() {
            count.update(|count: &mut u32| *count = count.wrapping_add(1));
        }
    });
    count
}

/// ボタンの説明（渡せない理由）の ID。スレッドの画面に1つだけ置く。
const HINT_ID: &str = "thread-handoff-hint";

#[component]
pub fn ThreadHandoff(
    shared: Shared,
    data: RwSignal<Option<ThreadPage>>,
    /// Claude の最後の返事（[`threads::last_reply`]）。
    #[prop(into)]
    reply: Signal<Option<String>>,
    /// Claude の最後の返事がまだそろっていないか（返事の途中か、発言を取り直している）。
    #[prop(into)]
    waiting: Signal<bool>,
    /// 発言を取れなかった理由。
    chat_error: RwSignal<Option<String>>,
    /// つながり直した回数（[`reconnects`]）。
    reconnected: RwSignal<u32>,
) -> impl IntoView {
    // つながり直したら取り直す（切れている間に開いても、押せないままにしない）。
    let coordinators: Loaded<CoordinatorList> = load(move || {
        reconnected.track();
        client::fetch_coordinators()
    });
    let has_bot = memo(move |_| {
        let project = data.with(|page| page.as_ref().map(|page| page.project.clone()))?;
        coordinators.data.with(|list| {
            let list = list.as_ref()?;
            Some(list.coordinators.iter().any(|c| c.scope.contains(&project)))
        })
    });
    // bot の画面の右の欄（iframe）の中では渡さない。左に開いている bot の入力欄には、ここで足した下書きが
    // 入らず、左で書いた文に上書きされるため。
    let framed = embedded_frame();
    let blocked = memo(move |_| {
        if framed {
            return Some(
                "bot の画面の右の欄からは渡せません。スレッドの画面を直接開くと渡せます。",
            );
        }
        reply.with(|reply| threads::handoff_blocked(has_bot.get(), waiting.get(), reply.as_deref()))
    });
    let error = RwSignal::new(None::<&'static str>);
    let hint = move || {
        let Some(reason) = blocked.get() else {
            return "Claude の最後の返事を bot の入力欄に入れて開きます。まだ送りません。"
                .to_owned();
        };
        // 取れなかったものを待っているときは、その理由を出す。
        if framed {
            reason.to_owned()
        } else if let Some(error) = chat_error.get().filter(|_| waiting.get()) {
            format!("スレッドの会話を取れません：{error}")
        } else if let Some(error) = coordinators.error.get().filter(|_| has_bot.get().is_none()) {
            format!("bot の一覧を取れません：{error}")
        } else {
            reason.to_owned()
        }
    };

    let hand_off = move |_| {
        if blocked.get_untracked().is_some() {
            return;
        }
        let Some((bot, piece)) = data.with_untracked(|page| {
            let page = page.as_ref()?;
            let track = shared.snapshot.with_untracked(|snapshot| {
                let tracks = snapshot.as_ref().map(|s| s.tracks.as_slice());
                threads::channel_label(&page.anchor.channel, tracks.unwrap_or_default())
            });
            let piece = reply.with_untracked(|reply| {
                threads::handoff_text(
                    &page.title,
                    track.as_deref(),
                    &route::thread_href(&page.id),
                    reply.as_deref()?,
                )
            })?;
            Some((page.project.clone(), piece))
        }) else {
            return;
        };
        // bot の欄はこの画面にないので、欄が開いたときに読む下書きへ足す。
        let name = draft_store::storage_key(&DraftKey::Dot(&bot).key());
        let done = match add_to_draft(&name, &piece) {
            Ok(()) => {
                let href = route::dot_href(&bot);
                web_sys::window()
                    .is_some_and(|window| window.location().set_hash(&href).is_ok())
                    .then_some(())
                    .ok_or("入力欄に入れましたが、bot の画面を開けませんでした。")
            }
            Err(reason) => Err(reason),
        };
        error.set(done.err());
    };

    view! {
        <div class="thread-handoff">
            <button
                type="button"
                aria-describedby=HINT_ID
                disabled=move || blocked.with(Option::is_some)
                data-ui="thread-handoff"
                on:click=click_fn(hand_off)
            >
                "結論を bot に渡す"
            </button>
            <p class="hint" id=HINT_ID>{hint}</p>
            {move || error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
        </div>
    }
}

/// `name` の下書きの後ろに `piece` を足して、すぐ書く。書けなければ、前の書きかけに戻して理由を返す。
fn add_to_draft(name: &str, piece: &str) -> Result<(), &'static str> {
    let read = || browser::stored_draft(name).map(|draft| draft.text);
    // 書きかけに、先に届いているかもしれない文が入っていれば、その印を残す（#1639）。
    let maybe_sent = browser::stored_draft(name).is_some_and(|draft| draft.maybe_sent);
    let write = |text: &str| {
        browser::save_draft(name.to_owned(), text.to_owned(), maybe_sent);
        browser::flush_drafts();
    };
    let current = read().unwrap_or_default();
    match threads::put_handoff(&current, piece) {
        Handoff::Already => Ok(()),
        Handoff::TooLong => Err(
            "bot の入力欄の書きかけが長すぎて、足せませんでした。bot の画面で送るか短くしてから、もう一度押してください。",
        ),
        Handoff::Added(text) => {
            write(&text);
            if read().as_deref() == Some(text.as_str()) {
                return Ok(());
            }
            write(&current);
            Err("このブラウザに下書きを残せないため、bot の入力欄に入れられませんでした。")
        }
    }
}
