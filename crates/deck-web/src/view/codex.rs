//! Codex の会話（#90）だけに出す部品。文と決まりは [`crate::codex`]。

use deck_api::{AgentSession, SessionId};
use leptos::html::{Button, P};
use leptos::prelude::*;

use crate::chat;
use crate::client;
use crate::codex;
use crate::view::composer::is_touch;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::session::scroll_to_bottom;
use crate::view::small::{Show, click_fn, effect, spawn_local};

/// 焦点のあった所が消えたか押せなくなって、焦点がどこにもないか。
fn focus_lost() -> bool {
    let document = document();
    let active = document.active_element();
    active.is_none_or(|active| document.body().is_some_and(|body| *body == active))
}

/// 断られた後に、会話を取り直す回数と間。終わる途中に入ったことは、断りより少し遅れて見えることがある。
const LOOKS: usize = 3;
const LOOK_MS: i32 = 500;

/// 会話を取り直す。終わる途中か終わりなら、すぐ返す。
async fn look_again(id: &SessionId) -> Option<AgentSession> {
    let mut now = None;
    for _ in 0..LOOKS {
        client::sleep(LOOK_MS).await;
        now = client::fetch_session(id).await.ok().map(|r| r.session);
        if now.as_ref().is_none_or(chat::codex_over) {
            break;
        }
    }
    now
}

/// 「この会話を終わらせる」のボタンと確かめで分け合う状態。
#[derive(Clone, Copy)]
pub struct Closing {
    /// 終わらせられる会話か。
    open: Memo<bool>,
    asking: RwSignal<bool>,
    /// 頼んでいる。頼めたら、会話の状態が変わってボタンごと消えるまで、このままにする。
    busy: RwSignal<bool>,
    button: NodeRef<Button>,
    /// 終わったわけの行。確かめが消えた後の、焦点の行き先。
    pub note: NodeRef<P>,
}

impl Closing {
    pub fn new(open: Memo<bool>) -> Self {
        let this = Self {
            open,
            asking: RwSignal::new(false),
            busy: RwSignal::new(false),
            button: NodeRef::new(),
            note: NodeRef::new(),
        };
        effect(move |_| {
            if open.get() || !this.asking.get_untracked() {
                return;
            }
            this.asking.set(false);
            request_animation_frame(move || {
                if let Some(note) = this.note.try_get_untracked().flatten()
                    && focus_lost()
                {
                    let _ = note.focus();
                }
            });
        });
        // 指で触る端末では、下のタブに確かめのボタンが隠れるので、下まで送る。
        effect(move |_| {
            if this.asking.get() && is_touch() {
                scroll_to_bottom();
            }
        });
        this
    }
}

#[component]
pub fn CloseButton(closing: Closing) -> impl IntoView {
    view! {
        <Show when=move || closing.open.get()>
            <button
                type="button"
                node_ref=closing.button
                data-ui="codex-close"
                aria-expanded=move || closing.asking.get().to_string()
                disabled=move || closing.busy.get()
                // 続けて押した2つ目（ダブルクリック）は、確かめの文を読んでいないので数えない。
                on:click=click_fn(move |ev| {
                    if ev.detail() <= 1 {
                        closing.asking.update(|asking| *asking = !*asking);
                    }
                })
            >
                "この会話を終わらせる"
            </button>
        </Show>
    }
}

#[component]
pub fn CloseConfirm(
    closing: Closing,
    id: StoredValue<SessionId>,
    session: Memo<Option<AgentSession>>,
) -> impl IntoView {
    let Closing {
        open, asking, busy, ..
    } = closing;
    let error = RwSignal::new(None::<String>);
    let go = NodeRef::<Button>::new();
    effect(move |_| {
        if !asking.get() {
            error.set(None);
        }
    });
    let notes = move || {
        let state = session.with(|s| s.as_ref().map(|s| s.state));
        state.map(codex::close_notes).unwrap_or_default()
    };
    let close = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let id = id.get_value();
            let Err(failure) = client::close_session(&id).await else {
                return;
            };
            let Some(failure) = codex::close_failure(&failure, look_again(&id).await.as_ref())
            else {
                return;
            };
            error.try_set(Some(failure));
            busy.try_set(false);
            // ボタンが押せるように戻ってから、焦点を戻す。待つ間にほかへ移していれば動かさない。
            request_animation_frame(move || {
                if let Some(go) = go.try_get_untracked().flatten()
                    && focus_lost()
                {
                    let _ = go.focus();
                }
            });
        });
    };
    view! {
        <Show when=move || asking.get() && open.get()>
            <div class="tell-now" role="group" aria-label="この会話を終わらせるの確かめ" data-ui="codex-close-confirm">
                <div role="status">
                    <ul>{move || notes().into_iter().map(|note| view! { <li>{note}</li> }).collect_view()}</ul>
                </div>
                {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
                <div class="actions">
                    <button type="button" class="primary" node_ref=go disabled=move || busy.get() on:click=click_fn(move |ev| {
                        if ev.detail() <= 1 {
                            close();
                        }
                    })>
                        "終わらせる"
                    </button>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| {
                        asking.set(false);
                        if let Some(button) = closing.button.get_untracked() {
                            let _ = button.focus();
                        }
                    })>"やめる"</button>
                </div>
            </div>
        </Show>
    }
}
