//! 「変更」の頭：作業の要約と、PR と CI の結果（#483）。下の変更（[`super::diff`]）と合わせて1つの画面で見て、
//! 行へのコメントか入力欄で直しを頼む。中身の決め方は [`crate::review_head`]。

use deck_api::SessionId;
use leptos::prelude::*;

use crate::markdown::safe_external;
use crate::review_head::{Ci, Match, PrResult, Summary, Turn, last_reply, pr_result, same_branch};
use crate::sync::Shared;
use crate::view::diff::{ReviewDraft, SessionDiffView};
use crate::view::markdown::markdown_view;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{click_fn, memo};

/// 「変更」の中身（頭と変更）を、WASM を分けるビルドでは別の WASM から読んで出す（#520）。会話だけを見る間は読まない。
#[component]
pub fn LazyReviewPane(
    shared: Shared,
    session: StoredValue<SessionId>,
    review: ReviewDraft,
    /// 相手の今の様子と、手元の状態を今の事実として出してよいか。
    now: Memo<(Turn, bool)>,
    /// 作業がどこまで進んだか（[`crate::review_head::progress`]）。
    progress: Memo<Option<u32>>,
    /// 会話を取得できなかったか。
    failed: Signal<bool>,
    /// 「会話」へ切り替える。
    on_chat: Callback<()>,
) -> impl IntoView {
    view! {
        <Suspense fallback=|| view! { <p class="weak">"読み込み中…"</p> }>
            {Suspend::new(review_pane(shared, session, review, now, progress, failed, on_chat))}
        </Suspense>
    }
}

#[cfg_attr(feature = "split", lazy)]
async fn review_pane(
    shared: Shared,
    session: StoredValue<SessionId>,
    review: ReviewDraft,
    now: Memo<(Turn, bool)>,
    progress: Memo<Option<u32>>,
    failed: Signal<bool>,
    on_chat: Callback<()>,
) -> AnyView {
    // 下に出している変更のブランチ。
    let branch = RwSignal::new(None::<String>);
    view! {
        <ReviewHead shared=shared session=session now=now branch=branch failed=failed on_chat=on_chat />
        <SessionDiffView session=session review=review progress=progress branch=branch />
    }
    .into_any()
}

#[component]
fn ReviewHead(
    shared: Shared,
    session: StoredValue<SessionId>,
    /// 相手の今の様子と、手元の状態を今の事実として出してよいか。
    now: Memo<(Turn, bool)>,
    /// 下に出している変更のブランチ。
    branch: RwSignal<Option<String>>,
    /// 会話を取得できなかったか。
    failed: Signal<bool>,
    /// 「会話」へ切り替える。
    on_chat: Callback<()>,
) -> impl IntoView {
    // 返答が替わったときだけ読み直す（途中経過は1文字ずつ届く）。
    let reply = memo(move |_| {
        shared.chat.with(|c| {
            if !c.loaded() || !session.with_value(|id| c.is(id)) {
                return None;
            }
            Some((last_reply(c.messages()), c.has_older()))
        })
    });
    let pr = memo(move |_| {
        let (_, current) = now.get();
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| session.with_value(|id| pr_result(s, id, current)))
        })
    });
    let summary = move || {
        let weak = |text: &'static str| view! { <p class="weak">{text}</p> }.into_any();
        let found = match reply.get() {
            None if failed.get() => return weak("会話を取得できないので、要約を出せません。"),
            None => return weak("取得中…"),
            Some((Some(found), _)) => found,
            Some((None, true)) => {
                return weak(
                    "読み込んだ範囲に返答がありません。「会話」で前の発言を読み込むと出ます。",
                );
            }
            Some((None, false)) => return weak("まだ返答はありません。"),
        };
        let note = found.note(now.get().0);
        let (result, body) = match found.summary() {
            Summary::Report { result: (label, tone), rows } => (
                Some(view! { <span class=format!("badge {tone}")>{label}</span> }),
                view! {
                    <dl class="review-head-rows">
                        {rows.into_iter().map(|(name, text)| view! {
                            <dt>{name}</dt>
                            <dd>{text}</dd>
                        }).collect_view()}
                    </dl>
                }
                .into_any(),
            ),
            Summary::Text { text, broken } => (
                None,
                view! {
                    {broken.then(|| view! {
                        <p class="hint">"作業の報告の形が崩れていて読めないので、返答の先頭を出しています。"</p>
                    })}
                    <div class="review-head-text">{markdown_view(&text)}</div>
                }
                .into_any(),
            ),
        };
        view! {
            {result}
            {note.map(|text| view! { <p class="hint" data-ui="review-head-note">{text}</p> })}
            {body}
            <button type="button" on:click=click_fn(move |_| on_chat.run(()))>"会話で全文を読む"</button>
        }
        .into_any()
    };
    let result = move || {
        match pr.get() {
        None => ().into_any(),
        Some(PrResult::NoTrack) => {
            view! { <p class="weak">"この会話は Track に結び付いていないので、PR の結果は出せません。"</p> }.into_any()
        }
        Some(PrResult::NoPr) => {
            view! { <p class="weak">"この作業の PR はまだありません。"</p> }.into_any()
        }
        Some(PrResult::Pr { label, url, ci, head, branch: of }) => {
            let (badge, text) = match ci {
                Ci::Known(label, tone) => (
                    Some(view! { <span class=format!("badge {tone}")>{label}</span> }),
                    match head {
                        Some(head) => format!("CI は PR の先頭（{head}）の結果です。"),
                        None => "CI は PR に push した分の結果です。".into(),
                    },
                ),
                Ci::Nothing => (
                    None,
                    "CI の結果は出せません（検査がないか、閉じた PR か、まだ取れていません）。".into(),
                ),
                Ci::Stale => (
                    None,
                    "Deck とつながっていないので、今の CI の結果は分かりません。".into(),
                ),
            };
            let hint = |text: &'static str| view! { <p class="hint">{text}</p> }.into_any();
            let range = match same_branch(of.as_deref(), branch.get().as_deref()) {
                Match::Same => hint("下の変更には、まだ commit や push をしていない分も入ります。"),
                Match::Other => view! {
                    <Notice kind=NoticeKind::Warn>"この PR は、下の変更とは別のブランチのものです。"</Notice>
                }
                .into_any(),
                Match::Unknown => hint(
                    "Track につないだ PR です。下の変更と同じブランチかは、確かめられていません。",
                ),
            };
            view! {
                <p class="review-head-pr">
                    <a href=safe_external(url) target="_blank" rel="noopener">{label}</a>
                    {badge}
                </p>
                <p class="hint">{text}</p>
                {range}
            }
            .into_any()
        }
    }
    };
    view! {
        <div class="review-head" data-ui="review-head">
            <section aria-label="作業の要約" data-ui="review-head-summary">
                <h3>"作業の要約"</h3>
                {summary}
            </section>
            <section aria-label="PR の結果" data-ui="review-head-pr">
                <h3>"PR の結果"</h3>
                {result}
            </section>
        </div>
    }
}
