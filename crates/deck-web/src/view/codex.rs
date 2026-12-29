//! Codex の会話（#90）だけに出す部品。文と決まりは [`crate::codex`]。

use deck_api::{AgentSession, BindingTarget, SessionId, SessionState};
use leptos::html::{Button, Div, P};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::chat;
use crate::client;
use crate::codex;
use crate::route;
use crate::sync::Shared;
use crate::view::composer::is_touch;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::send_queue::reveal;
use crate::view::session::scroll_to_bottom;
use crate::view::small::{Memo, Show, click_fn, effect, memo, spawn_local};

/// 焦点のあった所が消えたか押せなくなって、焦点がどこにもないか。
fn focus_lost() -> bool {
    let document = document();
    let active = document.active_element();
    active.is_none_or(|active| document.body().is_some_and(|body| *body == active))
}

/// ボタンが押せるように戻ってから、焦点を戻す。待つ間にほかへ移していれば動かさない。
fn focus_back(button: NodeRef<Button>) {
    request_animation_frame(move || {
        if let Some(button) = button.try_get_untracked().flatten()
            && focus_lost()
        {
            let _ = button.focus();
        }
    });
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
            this.focus_note();
        });
        // 指で触る端末では、下のタブに確かめのボタンが隠れるので、下まで送る。
        effect(move |_| {
            if this.asking.get() && is_touch() {
                scroll_to_bottom();
            }
        });
        this
    }

    /// 開いていた欄が消えて焦点がなくなったら、終わったわけの行へ移す。
    pub fn focus_note(self) {
        request_animation_frame(move || {
            if let Some(note) = self.note.try_get_untracked().flatten()
                && focus_lost()
            {
                let _ = note.focus();
            }
        });
    }
}

#[component]
pub fn CloseButton(
    closing: Closing,
    /// 会話の状態。手が空いていれば、「終わらせて差分を見る」も出す。
    state: Memo<Option<SessionState>>,
) -> impl IntoView {
    // どちらのボタンも、同じ確かめを開く。
    let ask = move |ev: web_sys::MouseEvent| {
        // 続けて押した2つ目（ダブルクリック）は、確かめの文を読んでいないので数えない。
        if ev.detail() <= 1 {
            closing.asking.update(|asking| *asking = !*asking);
        }
    };
    view! {
        <Show when=move || closing.open.get()>
            <button
                type="button"
                node_ref=closing.button
                data-ui="codex-close"
                aria-expanded=move || closing.asking.get().to_string()
                disabled=move || closing.busy.get()
                on:click=click_fn(ask)
            >
                "この会話を終わらせる"
            </button>
            <Show when=move || state.get() == Some(SessionState::Idle)>
                <button
                    type="button"
                    data-ui="codex-close-diff"
                    aria-expanded=move || closing.asking.get().to_string()
                    disabled=move || closing.busy.get()
                    on:click=click_fn(ask)
                >
                    "終わらせて差分を見る"
                </button>
            </Show>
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
            let now = look_again(&id).await;
            let lost = matches!(failure, ClientError::Offline(_) | ClientError::Decode(_));
            let Some(failure) = codex::close_failure(&failure, lost, now.as_ref()) else {
                return;
            };
            error.try_set(Some(failure));
            busy.try_set(false);
            focus_back(go);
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

/// Codex で始める前の説明と、「始める」「やめる」。始められないと分かっていれば、押せなくして、わけと行き先を出す。
#[component]
pub fn StartGuide(
    shared: Shared,
    /// 始める先。
    target: Memo<Option<BindingTarget>>,
    /// 始めている途中。
    starting: RwSignal<bool>,
    /// 画面の下に貼り付いた欄に置くか。長い説明を中で送るので、キーボードで送れるようにする。
    #[prop(optional)]
    pinned: bool,
    on_start: Callback<()>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let blocked = memo(move |_| {
        // 始めた会話は、応答より先に一覧に出る。それを「開いている」とは言わない。
        if starting.get() {
            return None;
        }
        shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            codex::blocked(s.codex.as_ref(), &s.sessions)
        })
    });
    let go = NodeRef::<Button>::new();
    // ここから始めて断られたら、焦点を戻す。
    let pressed = StoredValue::new(false);
    effect(move |_| {
        if !starting.get() && pressed.get_value() {
            pressed.set_value(false);
            focus_back(go);
        }
    });
    let panel = NodeRef::<Div>::new();
    reveal(panel);
    let counted = RwSignal::new(None::<String>);
    effect(move |_| {
        let Some(target) = target.get() else {
            return;
        };
        counted.set(None);
        spawn_local(async move {
            let answer = client::fetch_codex_uncommitted(target).await;
            let note = codex::uncommitted_note(answer.map_err(|why| why.to_string()));
            counted.try_set(Some(note));
        });
    });
    view! {
        <div class="tell-now" node_ref=panel role="group" aria-label="Codex で始める前の説明" data-ui="codex-start-guide">
            <div class="codex-notes" role="status" tabindex=pinned.then_some("0")>
                <p>"Codex で始める前に"</p>
                <ul>{codex::START_NOTES.map(|note| view! { <li>{note}</li> }).collect_view()}</ul>
                <p data-ui="codex-uncommitted">{move || counted.get().unwrap_or_else(|| "commit していない変更を数えています…".into())}</p>
            </div>
            {move || blocked.get().map(|why| view! {
                <p role="status" data-ui="codex-start-blocked">
                    {why.before}
                    {why.to.map(|(id, name)| view! { <a href=route::session_href(&id)>{name}</a> })}
                    {why.after}
                </p>
            })}
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    node_ref=go
                    disabled=move || starting.get() || blocked.with(Option::is_some)
                    // 続けて押した2つ目（ダブルクリック）は、説明を読んでいないので数えない。
                    on:click=click_fn(move |ev| {
                        if ev.detail() <= 1 {
                            on_start.run(());
                            pressed.set_value(true);
                        }
                    })
                >
                    "始める"
                </button>
                <button type="button" disabled=move || starting.get() on:click=click_fn(move |_| on_cancel.run(()))>
                    "やめる"
                </button>
            </div>
        </div>
    }
}
