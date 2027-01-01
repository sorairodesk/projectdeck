//! 作業のチェックポイント（#100）。セッションの画面の「チェックポイント」から開く。
//!
//! 「いまを残す」で今の worktree のファイルを残し（名前は付けなくてよい）、一覧の「ここへ戻す」で
//! ファイルをその時点へ戻す。戻す前に確かめる窓を出し、戻す前の状態はサービスが「戻す前」として残す。
//! 戻すのはファイルだけで、会話とコミットは戻らない（文は [`crate::checkpoint`]）。
//!
//! 「差分を見る」で、一覧の代わりにそのチェックポイントからの差分を出す（[`LazyCheckpointDiff`]）。
//!
//! チェックポイントから会話ごと分けて別の案を試す「ここから分ける」は、まだない（サービスの
//! `service/checkpoints.rs` の先頭の説明）。

use deck_api::{Checkpoint, CheckpointList, SessionId, SessionState};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::cards;
use crate::checkpoint::{
    CheckpointOp, changes_text, conversation_text, count_text, key_for, label_to_send,
    restore_blocked, restore_question, restored_text, title,
};
use crate::client;
use crate::view::diff::LazyCheckpointDiff;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, change_fn, click_fn, effect, memo, spawn_local};
use crate::view::time::{now, utc_offset_secs};

/// 失敗した書き込みを同じ鍵でやり直せる間（失敗してからのミリ秒）。
const RETRY_WINDOW_MS: f64 = 120_000.0;

/// 「チェックポイント」の中身。`state` はセッションの今の状態（作業中は戻せない）。
#[component]
pub fn SessionCheckpointsView(
    session: StoredValue<SessionId>,
    #[prop(into)] state: Signal<Option<SessionState>>,
    /// 今見えているか。隠れていたあと見えたときに取り直す（隠れている間に増えたものを映すため）。
    #[prop(into)]
    shown: Signal<bool>,
    /// 会話の相手の名前。
    agent: Signal<&'static str>,
    /// 戻したあとに呼ぶ（変更の画面などを取り直させる）。
    on_restored: Callback<()>,
) -> impl IntoView {
    let list = RwSignal::new(None::<CheckpointList>);
    let error = RwSignal::new(None::<String>);
    // 一覧を取れなかったわけ（取り直せたら消す）。
    let list_error = RwSignal::new(None::<String>);
    let done = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    // 残している、または戻している途中（同時に1つだけ）。
    let working = RwSignal::new(false);
    let label = RwSignal::new(String::new());
    // 失敗した（時間切れなどで、サービスでは済んでいるかもしれない）書き込みとその鍵。同じ操作を
    // やり直すときは同じ鍵で送り、二重に残したり戻したりしない（[`key_for`]）。
    // 鍵を使い回すのは、失敗してから [`RETRY_WINDOW_MS`] の間だけ。時間がたってから同じ操作を押したときに、
    // サービスが前の結果を返して何もしないまま「済みました」と出ないようにする。
    let pending = RwSignal::new(None::<(CheckpointOp, deck_api::IdempotencyKey)>);
    let pending_at = RwSignal::new(0.0_f64);
    // 取り直しを頼まれた（取得中に頼まれたら、終わったあとにもう1度取る。残した・戻した直後の取り直しが、
    // その前に始まった取得に飲まれて古い一覧のままにならないように）。
    let again = RwSignal::new(false);
    let load = move || {
        again.try_set(true);
        if loading.try_get_untracked() != Some(false) {
            return;
        }
        let Some(id) = session.try_get_value() else {
            return;
        };
        loading.try_set(true);
        spawn_local(async move {
            while again.try_get_untracked() == Some(true) {
                again.try_set(false);
                match client::fetch_checkpoints(&id).await {
                    Ok(found) => {
                        list.try_set(Some(found));
                        list_error.try_set(None);
                    }
                    Err(failure) => {
                        list_error.try_set(Some(format!("一覧を取得できません：{failure}")));
                    }
                }
            }
            loading.try_set(false);
        });
    };
    load();
    effect(move |before: Option<bool>| {
        let now = shown.try_get().unwrap_or(false);
        if now && before == Some(false) {
            load();
        }
        now
    });

    let keep_now = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if working.try_get_untracked() != Some(false) {
            return;
        }
        let Some(id) = session.try_get_value() else {
            return;
        };
        let name = label_to_send(&label.try_get_untracked().unwrap_or_default());
        let op = CheckpointOp::Create(name.clone());
        let fresh = crate::browser::now_ms() - pending_at.try_get_untracked().unwrap_or(0.0)
            <= RETRY_WINDOW_MS;
        let key = pending
            .try_with_untracked(|held| {
                key_for(held.as_ref().filter(|_| fresh), &op, client::new_key)
            })
            .unwrap_or_else(client::new_key);
        working.try_set(true);
        error.try_set(None);
        done.try_set(None);
        spawn_local(async move {
            let sent = client::create_checkpoint(&id, name, key.clone()).await;
            pending.try_set(sent.is_err().then_some((op, key)));
            pending_at.try_set(crate::browser::now_ms());
            match sent {
                Ok(made) => {
                    label.try_set(String::new());
                    done.try_set(Some(format!("「{}」を残しました。", title(&made))));
                    working.try_set(false);
                    load();
                }
                Err(failure) => {
                    error.try_set(Some(format!("残せません：{failure}")));
                    working.try_set(false);
                    // 時間切れなどでも、サービスでは残せていることがある。
                    load();
                }
            }
        });
    };

    let restore = move |checkpoint: Checkpoint| {
        if working.try_get_untracked() != Some(false) {
            return;
        }
        if let Some(reason) = state.try_get_untracked().and_then(restore_blocked) {
            error.try_set(Some(reason.to_string()));
            return;
        }
        let sure = web_sys::window()
            .and_then(|w| w.confirm_with_message(&restore_question(&checkpoint)).ok())
            .unwrap_or(false);
        if !sure {
            return;
        }
        let Some(id) = session.try_get_value() else {
            return;
        };
        let op = CheckpointOp::Restore(checkpoint.number);
        let fresh = crate::browser::now_ms() - pending_at.try_get_untracked().unwrap_or(0.0)
            <= RETRY_WINDOW_MS;
        let key = pending
            .try_with_untracked(|held| {
                key_for(held.as_ref().filter(|_| fresh), &op, client::new_key)
            })
            .unwrap_or_else(client::new_key);
        working.try_set(true);
        error.try_set(None);
        done.try_set(None);
        spawn_local(async move {
            let sent = client::restore_checkpoint(&id, checkpoint.number, key.clone()).await;
            pending.try_set(sent.is_err().then_some((op, key)));
            pending_at.try_set(crate::browser::now_ms());
            match sent {
                Ok(outcome) => {
                    let agent = agent.try_get_untracked().unwrap_or_default();
                    done.try_set(Some(restored_text(&outcome.restored, &outcome.kept, agent)));
                    working.try_set(false);
                    on_restored.run(());
                    load();
                }
                Err(failure) => {
                    error.try_set(Some(format!("戻せません：{failure}")));
                    working.try_set(false);
                    // 書き換えの前に「戻す前」を残していることがあり、時間切れでもサービスでは
                    // 戻せていることがある。
                    on_restored.run(());
                    load();
                }
            }
        });
    };

    let blocked = memo(move |_| restore_blocked(state.get()));

    // 差分を出しているチェックポイントの番号。出している間、一覧は隠すだけにする。
    let comparing = RwSignal::new(None::<u32>);
    let close_diff = move |_| {
        let from = comparing.try_get_untracked().flatten();
        comparing.try_set(None);
        // 開いたボタンへ焦点を戻す（一覧が見えるようになってから）。
        if let Some(from) = from {
            request_animation_frame(move || focus_diff_button(from));
        }
    };

    view! {
        <section class="checkpoint-view" aria-label="チェックポイント">
            {move || comparing.get().map(|from| {
                // 参照は開くたびに作る。`on_load` は1回しか呼べず、1つを使い回すと2回目に落ちる。
                let back = NodeRef::<leptos::html::Button>::new();
                back.on_load(move |button| {
                    let _ = button.focus();
                });
                view! {
                    <button type="button" class="checkpoint-back" node_ref=back on:click=click_fn(close_diff)>"一覧へ戻る"</button>
                    <LazyCheckpointDiff session=session from=from list=list shown=shown />
                }
            })}
            <div class="checkpoint-view checkpoint-main-view" hidden=move || comparing.get().is_some()>
            <p class="hint">"今の worktree のファイル（コミットしていない変更と、追跡していないファイル）を残しておき、あとでその時点へ戻せます。戻すのはファイルだけで、会話とコミットは戻りません。"</p>
            <form class="checkpoint-new" on:submit=keep_now>
                <label class="checkpoint-label">
                    <span class="weak">"名前（なくてもよい）"</span>
                    <input
                        type="text"
                        maxlength=deck_api::MAX_CHECKPOINT_LABEL_CHARS.to_string()
                        placeholder="例：テストが通った"
                        prop:value=move || label.get()
                        on:input=change_fn(move |ev| { label.try_set(event_target_value(&ev)); })
                    />
                </label>
                <button type="submit" class="primary" disabled=move || working.get()>
                    {move || if working.get() { "処理中…" } else { "いまを残す" }}
                </button>
            </form>
            {move || done.get().map(|m| view! { <Notice kind=NoticeKind::Info>{m}</Notice> })}
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || list_error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {move || blocked.get().map(|m| view! { <p class="hint">{m}</p> })}
            <div class="checkpoint-head">
                <p class="weak">{move || list.with(|l| l.as_ref().map(|l| count_text(l.checkpoints.len(), l.max_checkpoints)))}</p>
                <button type="button" disabled=move || loading.get() on:click=click_fn(move |_| load())>
                    {move || if loading.get() { "取得中…" } else { "取り直す" }}
                </button>
            </div>
            {move || {
                (list.with(Option::is_none) && loading.get()).then(|| view! {
                    <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p>
                })
            }}
            {move || list.with(|l| l.as_ref().is_some_and(|l| l.checkpoints.is_empty())).then(|| view! {
                <p class="weak">"まだチェックポイントはありません。"</p>
            })}
            <ol class="checkpoint-list">
                <For
                    each=move || list.with(|l| l.as_ref().map(|l| l.checkpoints.clone()).unwrap_or_default())
                    key=|c| (c.number, c.commit.clone(), c.changes.map(|d| (d.files, d.additions, d.deletions)))
                    children=move |checkpoint| {
                        let heading = title(&checkpoint);
                        let when = cards::clock(checkpoint.created_at, now(), utc_offset_secs());
                        let mut meta = vec![when];
                        meta.extend(conversation_text(&checkpoint));
                        meta.push(format!("コミット {}", checkpoint.head.chars().take(7).collect::<String>()));
                        let changes = changes_text(checkpoint.changes);
                        let label = format!("「{heading}」へ戻す");
                        let diff_label = format!("「{heading}」からの差分を見る");
                        let number = checkpoint.number;
                        let target = checkpoint.clone();
                        view! {
                            <li class="checkpoint-item">
                                <div class="checkpoint-main">
                                    <p class="checkpoint-title">{heading}</p>
                                    <p class="checkpoint-meta">{meta.join("・")}</p>
                                    {changes.map(|text| view! { <p class="checkpoint-meta">{text}</p> })}
                                </div>
                                <button
                                    type="button"
                                    data-diff-from=number.to_string()
                                    aria-label=diff_label
                                    on:click=click_fn(move |_| { comparing.try_set(Some(number)); })
                                >
                                    "差分を見る"
                                </button>
                                <button
                                    type="button"
                                    aria-label=label
                                    disabled=move || working.get() || blocked.get().is_some()
                                    on:click=click_fn(move |_| restore(target.clone()))
                                >
                                    "ここへ戻す"
                                </button>
                            </li>
                        }
                    }
                />
            </ol>
            </div>
        </section>
    }
}

/// チェックポイント `number` の「差分を見る」へ焦点を移す。
fn focus_diff_button(number: u32) {
    let selector = format!("[data-diff-from=\"{number}\"]");
    if let Some(button) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(&selector).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = button.focus();
    }
}
